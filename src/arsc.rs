//! `resources.arsc` resolver (port of `src/core/arsc.js`).
//!
//! Turns manifest references like `@0x7f0b0001` into the app label (a string)
//! or the icon path (`res/mipmap-xxhdpi/ic_launcher.png`). Only the
//! ResTable -> package -> type layers are parsed; complex (bag) entries are skipped.
//!
//! Fixes relative to the JS version:
//! * **anydpi / nodpi scoring.** The JS adds `density` to the score and then
//!   subtracts 500 for anydpi (0xfffe), so anydpi still scored 65034 and always
//!   beat xxxhdpi (640). Every adaptive-icon app resolved to the XML and fell
//!   back to the foreground layer alone. Here anydpi ranks below real bitmaps,
//!   so the full legacy launcher PNG wins when there is one.
//! * **compact entries** (`FLAG_COMPACT`, produced by aapt2 for Android 14+
//!   resource tables) are decoded instead of being read as garbage.
//! * a reference to the framework package (0x01) no longer silently resolves
//!   against the app's own package.
//! * entry key names are kept, so references render as `@string/app_name`.

use crate::bytes::{u16_at, u32_at, u8_at};
use crate::error::{fmt_err, Result};
use crate::strpool::{read_string_pool, RES_STRING_POOL_TYPE};

const RES_TABLE_TYPE: u16 = 0x0002;
const RES_TABLE_PACKAGE_TYPE: u16 = 0x0200;
const RES_TABLE_TYPE_TYPE: u16 = 0x0201;

const TYPE_REFERENCE: u8 = 0x01;
const TYPE_STRING: u8 = 0x03;
const TYPE_INT_DEC: u8 = 0x10;
const TYPE_INT_HEX: u8 = 0x11;
const TYPE_INT_BOOLEAN: u8 = 0x12;

const FLAG_COMPLEX: u16 = 0x0001;
const FLAG_COMPACT: u16 = 0x0008;
const TYPE_FLAG_SPARSE: u8 = 0x01;
const TYPE_FLAG_OFFSET16: u8 = 0x02;

const DENSITY_ANY: u16 = 0xfffe;
const DENSITY_NONE: u16 = 0xffff;

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub density: u16,
    pub language: String,
    pub country: String,
    pub sdk_version: u16,
    pub ui_mode: u8,
}

impl Config {
    pub fn is_default(&self) -> bool {
        self.language.is_empty() && self.country.is_empty() && self.density == 0 && self.sdk_version == 0
    }

    /// Short qualifier string, e.g. `xxhdpi`, `zh-CN`, `v26`.
    pub fn describe(&self) -> String {
        let mut q: Vec<String> = Vec::new();
        if !self.language.is_empty() {
            q.push(if self.country.is_empty() { self.language.clone() } else { format!("{}-{}", self.language, self.country) });
        }
        if self.density != 0 {
            q.push(match self.density {
                120 => "ldpi".into(),
                160 => "mdpi".into(),
                213 => "tvdpi".into(),
                240 => "hdpi".into(),
                320 => "xhdpi".into(),
                480 => "xxhdpi".into(),
                640 => "xxxhdpi".into(),
                DENSITY_ANY => "anydpi".into(),
                DENSITY_NONE => "nodpi".into(),
                d => format!("{d}dpi"),
            });
        }
        if self.sdk_version != 0 {
            q.push(format!("v{}", self.sdk_version));
        }
        if q.is_empty() { "default".into() } else { q.join("-") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    /// Label-like lookups: prefer the default configuration.
    String,
    /// File lookups (icons): prefer the highest real density.
    File,
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResValue {
    Str(String),
    Int(i32),
    Bool(bool),
}

impl ResValue {
    pub fn into_string(self) -> Option<String> {
        match self {
            ResValue::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct RawEntry {
    key: u32,
    data_type: u8,
    data: u32,
}

#[derive(Debug)]
struct TypeChunk {
    id: u8,
    config: Config,
    entries: Vec<(u16, RawEntry)>,
}

impl TypeChunk {
    fn get(&self, idx: u16) -> Option<&RawEntry> {
        // Entries are pushed in ascending index order.
        self.entries.binary_search_by_key(&idx, |e| e.0).ok().map(|i| &self.entries[i].1)
    }
}

#[derive(Debug)]
struct Package {
    id: u32,
    type_strings: Vec<String>,
    key_strings: Vec<String>,
    types: Vec<TypeChunk>,
}

pub struct ResTable {
    global_strings: Vec<String>,
    packages: Vec<Package>,
}

fn latin_pair(b: &[u8], off: usize) -> String {
    let (Ok(a), Ok(c)) = (u8_at(b, off), u8_at(b, off + 1)) else { return String::new() };
    if a & 0x80 != 0 {
        // Packed 3-letter ISO-639-2 code.
        let packed = ((a as u16) << 8) | c as u16;
        let ch = |v: u16| (b'a' + (v & 0x1f) as u8) as char;
        return [ch(packed), ch(packed >> 5), ch(packed >> 10)].iter().collect();
    }
    [a, c].iter().filter(|&&x| x != 0).map(|&x| x as char).collect::<String>().trim().to_string()
}

fn parse_config(b: &[u8], off: usize) -> Config {
    let size = u32_at(b, off).unwrap_or(0) as usize;
    let mut c = Config::default();
    if size >= 16 {
        c.language = latin_pair(b, off + 8);
        c.country = latin_pair(b, off + 10);
        c.density = u16_at(b, off + 14).unwrap_or(0);
    }
    if size >= 28 {
        c.sdk_version = u16_at(b, off + 24).unwrap_or(0);
    }
    if size >= 30 {
        c.ui_mode = u8_at(b, off + 29).unwrap_or(0);
    }
    c
}

fn score(cfg: &Config, prefer: Prefer) -> f64 {
    match prefer {
        Prefer::File => match cfg.density {
            DENSITY_ANY => -500.0, // usually an <adaptive-icon> XML: last resort
            DENSITY_NONE => 160.0, // a bitmap, but with unknown real density
            d => d as f64,
        },
        Prefer::String | Prefer::Any => {
            let mut s = 0.0;
            if cfg.density != 0 {
                s -= 10.0;
            }
            if !cfg.language.is_empty() {
                s -= 40.0;
            }
            if cfg.sdk_version != 0 {
                s -= cfg.sdk_version as f64 / 1000.0;
            }
            if cfg.ui_mode != 0 {
                s -= 20.0;
            }
            s
        }
    }
}

impl ResTable {
    pub fn parse(buf: &[u8]) -> Result<Self> {
        if u16_at(buf, 0)? != RES_TABLE_TYPE {
            return fmt_err("resources.arsc: wrong table type");
        }
        let header_size = u16_at(buf, 2)? as usize;
        let total = (u32_at(buf, 4)? as usize).min(buf.len());
        let mut t = ResTable { global_strings: Vec::new(), packages: Vec::new() };
        let mut pos = header_size;
        while pos + 8 <= total {
            let ctype = u16_at(buf, pos)?;
            let size = u32_at(buf, pos + 4)? as usize;
            if size < 8 {
                break;
            }
            if ctype == RES_STRING_POOL_TYPE && t.global_strings.is_empty() {
                t.global_strings = read_string_pool(buf, pos)?;
            } else if ctype == RES_TABLE_PACKAGE_TYPE {
                t.packages.push(parse_package(buf, pos, size)?);
            }
            pos = match pos.checked_add(size) {
                Some(p) => p,
                None => break,
            };
        }
        Ok(t)
    }

    fn package(&self, pkg_id: u32) -> Option<&Package> {
        self.packages.iter().find(|p| p.id == pkg_id).or_else(|| {
            // Package id 0 is a shared-library/dynamic reference: fall back to the
            // first package like the JS does. Framework (0x01) refs never live here.
            if pkg_id == 0 { self.packages.first() } else { None }
        })
    }

    fn best(&self, r: u32, prefer: Prefer) -> Option<(&Package, &TypeChunk, &RawEntry)> {
        let pkg = self.package((r >> 24) & 0xff)?;
        let type_id = ((r >> 16) & 0xff) as u8;
        let idx = (r & 0xffff) as u16;
        let mut best: Option<(&TypeChunk, &RawEntry)> = None;
        let mut best_score = f64::NEG_INFINITY;
        for c in pkg.types.iter().filter(|c| c.id == type_id) {
            if let Some(e) = c.get(idx) {
                let s = score(&c.config, prefer);
                if s > best_score {
                    best_score = s;
                    best = Some((c, e));
                }
            }
        }
        best.map(|(c, e)| (pkg, c, e))
    }

    /// Resolve a reference, following reference chains up to 6 levels.
    pub fn resolve(&self, r: u32, prefer: Prefer) -> Option<ResValue> {
        self.resolve_depth(r, prefer, 0)
    }

    fn resolve_depth(&self, r: u32, prefer: Prefer, depth: u32) -> Option<ResValue> {
        if depth > 6 || r == 0 {
            return None;
        }
        let (_, _, e) = self.best(r, prefer)?;
        match e.data_type {
            TYPE_STRING => self.global_strings.get(e.data as usize).cloned().map(ResValue::Str),
            TYPE_REFERENCE => self.resolve_depth(e.data, prefer, depth + 1),
            TYPE_INT_BOOLEAN => Some(ResValue::Bool(e.data != 0)),
            TYPE_INT_DEC | TYPE_INT_HEX => Some(ResValue::Int(e.data as i32)),
            _ => None,
        }
    }

    pub fn resolve_string(&self, r: u32) -> Option<String> {
        self.resolve(r, Prefer::String).and_then(ResValue::into_string)
    }

    pub fn resolve_file(&self, r: u32) -> Option<String> {
        self.resolve(r, Prefer::File).and_then(ResValue::into_string)
    }

    /// Symbolic name such as `@string/app_name`, if the reference is known.
    pub fn name_of(&self, r: u32) -> Option<String> {
        let pkg = self.package((r >> 24) & 0xff)?;
        let type_id = ((r >> 16) & 0xff) as u8;
        let idx = (r & 0xffff) as u16;
        let chunk = pkg.types.iter().find(|c| c.id == type_id && c.get(idx).is_some())?;
        let e = chunk.get(idx)?;
        let ty = pkg.type_strings.get((type_id as usize).checked_sub(1)?)?;
        let key = pkg.key_strings.get(e.key as usize)?;
        Some(format!("@{ty}/{key}"))
    }

    /// Every configuration that defines `r`, with its raw string value if any.
    pub fn variants(&self, r: u32) -> Vec<(String, Option<String>)> {
        let Some(pkg) = self.package((r >> 24) & 0xff) else { return Vec::new() };
        let type_id = ((r >> 16) & 0xff) as u8;
        let idx = (r & 0xffff) as u16;
        pkg.types
            .iter()
            .filter(|c| c.id == type_id)
            .filter_map(|c| {
                let e = c.get(idx)?;
                let v = (e.data_type == TYPE_STRING).then(|| self.global_strings.get(e.data as usize).cloned()).flatten();
                Some((c.config.describe(), v))
            })
            .collect()
    }
}

fn parse_package(buf: &[u8], start: usize, size: usize) -> Result<Package> {
    let id = u32_at(buf, start + 8)?;
    let header_size = u16_at(buf, start + 2)? as usize;
    let type_strings_off = u32_at(buf, start + 268).unwrap_or(0) as usize;
    let key_strings_off = u32_at(buf, start + 276).unwrap_or(0) as usize;
    // Missing/damaged name pools don't stop label and icon resolution.
    let type_strings = if type_strings_off != 0 { read_string_pool(buf, start + type_strings_off).unwrap_or_default() } else { Vec::new() };
    let key_strings = if key_strings_off != 0 { read_string_pool(buf, start + key_strings_off).unwrap_or_default() } else { Vec::new() };

    let mut types = Vec::new();
    let end = start.saturating_add(size).min(buf.len());
    let mut pos = start + header_size;
    while pos + 8 <= end {
        let ctype = u16_at(buf, pos)?;
        let csize = u32_at(buf, pos + 4)? as usize;
        if csize < 8 {
            break;
        }
        if ctype == RES_TABLE_TYPE_TYPE {
            if let Ok(t) = parse_type(buf, pos, csize) {
                types.push(t);
            }
        }
        pos = match pos.checked_add(csize) {
            Some(p) => p,
            None => break,
        };
    }
    Ok(Package { id, type_strings, key_strings, types })
}

fn parse_type(buf: &[u8], start: usize, csize: usize) -> Result<TypeChunk> {
    let header_size = u16_at(buf, start + 2)? as usize;
    let id = u8_at(buf, start + 8)?;
    let flags = u8_at(buf, start + 9)?;
    let entry_count = u32_at(buf, start + 12)? as usize;
    let entries_start = u32_at(buf, start + 16)? as usize;
    let config = parse_config(buf, start + 20);
    let offsets_base = start + header_size;
    let entries_base = start + entries_start;
    let chunk_end = start.saturating_add(csize).min(buf.len());
    // Never trust entry_count beyond what fits in the chunk.
    let entry_count = entry_count.min(csize / 2);

    let mut entries = Vec::new();
    let mut push = |idx: u16, off: usize| {
        if let Some(e) = read_entry(buf, entries_base.saturating_add(off), chunk_end) {
            entries.push((idx, e));
        }
    };
    if flags & TYPE_FLAG_SPARSE != 0 {
        for i in 0..entry_count {
            let (Ok(idx), Ok(off)) = (u16_at(buf, offsets_base + i * 4), u16_at(buf, offsets_base + i * 4 + 2)) else { break };
            push(idx, off as usize * 4);
        }
    } else if flags & TYPE_FLAG_OFFSET16 != 0 {
        for i in 0..entry_count {
            let Ok(off) = u16_at(buf, offsets_base + i * 2) else { break };
            if off != 0xffff {
                push(i as u16, off as usize * 4);
            }
        }
    } else {
        for i in 0..entry_count.min(0x1_0000) {
            let Ok(off) = u32_at(buf, offsets_base + i * 4) else { break };
            if off != u32::MAX {
                push(i as u16, off as usize);
            }
        }
    }
    entries.sort_by_key(|e| e.0);
    entries.dedup_by_key(|e| e.0);
    Ok(TypeChunk { id, config, entries })
}

fn read_entry(buf: &[u8], at: usize, end: usize) -> Option<RawEntry> {
    if at + 8 > end {
        return None;
    }
    let size_or_key = u16_at(buf, at).ok()?;
    let flags = u16_at(buf, at + 2).ok()?;
    if flags & FLAG_COMPACT != 0 {
        // Compact entry: key index in the first u16, dataType in the flags' high byte.
        return Some(RawEntry { key: size_or_key as u32, data_type: (flags >> 8) as u8, data: u32_at(buf, at + 4).ok()? });
    }
    if flags & FLAG_COMPLEX != 0 {
        return None;
    }
    let key = u32_at(buf, at + 4).ok()?;
    let value_at = at + size_or_key as usize;
    if value_at + 8 > end {
        return None;
    }
    Some(RawEntry { key, data_type: u8_at(buf, value_at + 3).ok()?, data: u32_at(buf, value_at + 4).ok()? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ArscBuilder, Lcg};

    fn table() -> Vec<u8> {
        ArscBuilder::new()
            .string_entry(0, "app_name", &[("", "Default Name"), ("zh", "\u{4e2d}\u{6587}")])
            .file_entry(0, "ic_launcher", &[(240, "res/mipmap-hdpi/ic.png"), (480, "res/mipmap-xxhdpi/ic.png"), (0xfffe, "res/mipmap-anydpi-v26/ic.xml")])
            .reference_entry(1, "alias", 0x7f01_0000)
            .build()
    }

    #[test]
    fn resolves_label_default_config() {
        let t = ResTable::parse(&table()).unwrap();
        assert_eq!(t.resolve_string(0x7f01_0000).as_deref(), Some("Default Name"));
        assert_eq!(t.name_of(0x7f01_0000).as_deref(), Some("@string/app_name"));
    }

    #[test]
    fn icon_prefers_highest_bitmap_density_over_anydpi() {
        let t = ResTable::parse(&table()).unwrap();
        assert_eq!(t.resolve_file(0x7f02_0000).as_deref(), Some("res/mipmap-xxhdpi/ic.png"));
        assert_eq!(t.name_of(0x7f02_0000).as_deref(), Some("@mipmap/ic_launcher"));
        assert_eq!(t.variants(0x7f02_0000).len(), 3);
    }

    #[test]
    fn follows_reference_chain_and_rejects_framework() {
        let t = ResTable::parse(&table()).unwrap();
        assert_eq!(t.resolve_string(0x7f01_0001).as_deref(), Some("Default Name"));
        assert_eq!(t.resolve_string(0x0101_0000), None);
        assert_eq!(t.resolve_string(0x7f09_0000), None);
    }

    #[test]
    fn compact_entries() {
        let t = ResTable::parse(&ArscBuilder::new().compact().string_entry(0, "app_name", &[("", "Compact")]).build()).unwrap();
        assert_eq!(t.resolve_string(0x7f01_0000).as_deref(), Some("Compact"));
    }

    #[test]
    fn garbage_never_panics() {
        let good = table();
        for cut in 0..good.len() {
            if let Ok(t) = ResTable::parse(&good[..cut]) {
                let _ = t.resolve_string(0x7f01_0000);
            }
        }
        let mut rng = Lcg(42);
        for _ in 0..3000 {
            let mut b = good.clone();
            for _ in 0..4 {
                let i = rng.next() as usize % b.len();
                b[i] = rng.next() as u8;
            }
            if let Ok(t) = ResTable::parse(&b) {
                let _ = t.resolve_file(0x7f02_0000);
                let _ = t.name_of(0x7f02_0000);
            }
        }
    }
}
