//! Minimal read-only ZIP reader (port of `src/core/zip.js` `ZipFile`).
//!
//! Only the tail window (EOCD + central directory) is loaded into memory;
//! entries are read on demand, so multi-GB APKs never get slurped whole.
//! Supports Zip64 (EOCD64 record + extra field 0x0001), stored and deflate.
//!
//! Differences from the JS original, all defensive:
//! * every offset is bounds checked (no RangeError mid-parse);
//! * inflate output is capped at the declared uncompressed size, which stops
//!   zip bombs whose central directory lies about the size;
//! * the zip-slip guard also rejects `:` (NTFS alternate data streams).

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::bytes::{u16_at, u32_at, u64_at, usize_of};
use crate::error::{fmt_err, Error, Result};

const EOCD_SIG: u32 = 0x0605_4b50;
const CEN_SIG: u32 = 0x0201_4b50;
const LOC_SIG: u32 = 0x0403_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOC_SIG: u32 = 0x0706_4b50;
const MAX32: u64 = 0xffff_ffff;
const MAX16: u64 = 0xffff;
/// `read()` refuses entries whose compressed size exceeds this (same as JS).
pub const MAX_READ: u64 = 256 * 1024 * 1024;
/// Hard ceiling on inflated output for a single `read()`.
pub const MAX_INFLATE: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub flags: u16,
    pub method: u16,
    pub comp_size: u64,
    pub uncomp_size: u64,
    pub local_offset: u64,
}

#[derive(Debug, Clone, Copy)]
struct Eocd {
    total: u64,
    cd_size: u64,
    cd_offset: u64,
    eocd_abs: u64,
}

/// Patch fields that were saturated to 0xffffffff from the Zip64 extra field.
fn apply_zip64_extra(extra: &[u8], uncomp: &mut u64, comp: &mut u64, local: &mut u64) {
    let mut off = 0usize;
    while off + 4 <= extra.len() {
        let (Ok(id), Ok(len)) = (u16_at(extra, off), u16_at(extra, off + 2)) else { return };
        let data_start = off + 4;
        let data_end = data_start + len as usize;
        if data_end > extra.len() {
            return;
        }
        if id == 0x0001 {
            let mut p = data_start;
            let mut take = |field: &mut u64| {
                if *field == MAX32 && p + 8 <= data_end {
                    if let Ok(v) = u64_at(extra, p) {
                        *field = v;
                    }
                    p += 8;
                }
            };
            take(uncomp);
            take(comp);
            take(local);
            return;
        }
        off = data_end;
    }
}

fn read_eocd(buf: &[u8], eocd: usize, base: u64) -> Result<Eocd> {
    let mut total = u16_at(buf, eocd + 10)? as u64;
    let mut cd_size = u32_at(buf, eocd + 12)? as u64;
    let mut cd_offset = u32_at(buf, eocd + 16)? as u64;
    let eocd_abs = base + eocd as u64;
    let plain = Eocd { total, cd_size, cd_offset, eocd_abs };

    if !(total == MAX16 || cd_size == MAX32 || cd_offset == MAX32) {
        return Ok(plain);
    }
    // The Zip64 locator sits immediately before the EOCD (20 bytes).
    let Some(loc) = eocd.checked_sub(20) else { return Ok(plain) };
    if u32_at(buf, loc)? != ZIP64_LOC_SIG {
        return Ok(plain);
    }
    let z64_abs = u64_at(buf, loc + 8)?;
    let Some(z64) = z64_abs.checked_sub(base) else { return Ok(plain) };
    let z64 = usize_of(z64)?;
    if z64 + 56 > buf.len() || u32_at(buf, z64)? != ZIP64_EOCD_SIG {
        return Ok(plain);
    }
    total = u64_at(buf, z64 + 32)?;
    cd_size = u64_at(buf, z64 + 40)?;
    cd_offset = u64_at(buf, z64 + 48)?;
    Ok(Eocd { total, cd_size, cd_offset, eocd_abs })
}

/// A ZIP archive backed by any seekable reader (a `File`, or bytes in memory).
pub struct ZipFile<R: Read + Seek = File> {
    src: RefCell<R>,
    size: u64,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    /// Absolute offset of the central directory. The APK Signing Block
    /// (v2/v3 signatures) ends exactly here.
    pub cd_offset: u64,
}

impl ZipFile<File> {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let f = File::open(path)?;
        Self::new(f)
    }
}

impl ZipFile<Cursor<Vec<u8>>> {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::new(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> ZipFile<R> {
    pub fn new(mut src: R) -> Result<Self> {
        let size = src.seek(SeekFrom::End(0))?;
        let mut z = ZipFile {
            src: RefCell::new(src),
            size,
            entries: Vec::new(),
            index: HashMap::new(),
            cd_offset: 0,
        };
        z.parse()?;
        Ok(z)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Read up to `len` bytes at `pos` (short only at end of file).
    pub fn read_at(&self, pos: u64, len: u64) -> Result<Vec<u8>> {
        let n = len.min(self.size.saturating_sub(pos));
        let mut buf = vec![0u8; usize_of(n)?];
        let mut src = self.src.borrow_mut();
        src.seek(SeekFrom::Start(pos))?;
        let mut got = 0;
        while got < buf.len() {
            let r = src.read(&mut buf[got..])?;
            if r == 0 {
                break;
            }
            got += r;
        }
        buf.truncate(got);
        Ok(buf)
    }

    fn parse(&mut self) -> Result<()> {
        if self.size < 22 {
            return fmt_err("not a ZIP/APK file (too small)");
        }
        let tail_len = self.size.min(22 + 65557 + 4096);
        let tail_base = self.size - tail_len;
        let tail = self.read_at(tail_base, tail_len)?;
        let eocd = (0..=tail.len().saturating_sub(22))
            .rev()
            .find(|&i| u32_at(&tail, i).ok() == Some(EOCD_SIG))
            .ok_or_else(|| Error::Format("not a ZIP/APK file (no end-of-central-directory)".into()))?;

        let e = read_eocd(&tail, eocd, tail_base)?;
        if e.cd_offset.checked_add(e.cd_size).map_or(true, |end| end > self.size) {
            return fmt_err("central directory offset out of range");
        }
        self.cd_offset = e.cd_offset;

        let (cd, cd_base) = if e.cd_offset < tail_base || e.cd_offset + e.cd_size > e.eocd_abs {
            let len = e.cd_size.min(256 * 1024 * 1024);
            if len == 0 {
                return fmt_err("central directory offset out of range");
            }
            (self.read_at(e.cd_offset, len)?, e.cd_offset)
        } else {
            (tail, tail_base)
        };

        let mut off = usize_of(e.cd_offset - cd_base)?;
        for _ in 0..e.total {
            if off + 46 > cd.len() || u32_at(&cd, off)? != CEN_SIG {
                break;
            }
            let flags = u16_at(&cd, off + 8)?;
            let method = u16_at(&cd, off + 10)?;
            let name_len = u16_at(&cd, off + 28)? as usize;
            let extra_len = u16_at(&cd, off + 30)? as usize;
            let comment_len = u16_at(&cd, off + 32)? as usize;
            let name_end = off + 46 + name_len;
            if name_end > cd.len() {
                break;
            }
            let mut comp = u32_at(&cd, off + 20)? as u64;
            let mut uncomp = u32_at(&cd, off + 24)? as u64;
            let mut local = u32_at(&cd, off + 42)? as u64;
            let extra_end = (name_end + extra_len).min(cd.len());
            apply_zip64_extra(&cd[name_end..extra_end], &mut uncomp, &mut comp, &mut local);
            let name = String::from_utf8_lossy(&cd[off + 46..name_end]).into_owned();
            let entry = Entry { name: name.clone(), flags, method, comp_size: comp, uncomp_size: uncomp, local_offset: local };
            // Like a JS Map: a duplicate name replaces the value but keeps its position.
            match self.index.get(&name) {
                Some(&i) => self.entries[i] = entry,
                None => {
                    self.index.insert(name, self.entries.len());
                    self.entries.push(entry);
                }
            }
            off = name_end + extra_len + comment_len;
        }
        Ok(())
    }

    pub fn has(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.index.get(name).map(|&i| &self.entries[i])
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    /// Absolute start of an entry's compressed data.
    fn data_start(&self, e: &Entry) -> Result<u64> {
        let head = self.read_at(e.local_offset, 30)?;
        if head.len() < 30 || u32_at(&head, 0)? != LOC_SIG {
            return fmt_err(format!("corrupt local file header: {}", e.name));
        }
        let name_len = u16_at(&head, 26)? as u64;
        let extra_len = u16_at(&head, 28)? as u64;
        Ok(e.local_offset + 30 + name_len + extra_len)
    }

    /// Read and decompress one entry fully into memory.
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = self
            .entry(name)
            .ok_or_else(|| Error::Format(format!("entry not found: {name}")))?;
        if e.comp_size > MAX_READ {
            return Err(Error::Unsupported(format!(
                "entry too large to read into memory ({} MB): {name}",
                e.comp_size / 1_048_576
            )));
        }
        let start = self.data_start(e)?;
        let raw = self.read_at(start, e.comp_size)?;
        if (raw.len() as u64) < e.comp_size {
            return fmt_err(format!("entry data truncated: {name}"));
        }
        match e.method {
            0 => Ok(raw),
            8 => {
                let limit = usize_of(e.uncomp_size.min(MAX_INFLATE))?;
                miniz_oxide::inflate::decompress_to_vec_with_limit(&raw, limit).map_err(|err| {
                    Error::Format(format!("inflate failed for {name}: {:?}", err.status))
                })
            }
            m => Err(Error::Unsupported(format!("compression method {m}: {name}"))),
        }
    }
}

/// Resolve a ZIP entry name under `dest_dir`, rejecting zip-slip attempts:
/// `..` segments, absolute paths, drive letters, UNC paths, NUL and `:`.
/// Returns `None` for an untrusted name; the caller should skip that entry.
pub fn resolve_zip_entry(dest_dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let normalized = name.replace('\\', "/");
    let b = normalized.as_bytes();
    if normalized.starts_with('/')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || normalized.contains('\0')
        || normalized.contains(':')
    {
        return None;
    }
    let mut out = dest_dir.to_path_buf();
    let mut any = false;
    for seg in normalized.split('/') {
        match seg {
            ".." => return None,
            "" | "." => {}
            s => {
                out.push(s);
                any = true;
            }
        }
    }
    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::ZipBuilder;

    #[test]
    fn reads_stored_and_deflated() {
        let bytes = ZipBuilder::new()
            .stored("a.txt", b"hello")
            .deflated("b/c.bin", &[7u8; 5000])
            .comment(b"trailing comment")
            .build();
        let z = ZipFile::from_bytes(bytes).unwrap();
        assert_eq!(z.names().collect::<Vec<_>>(), ["a.txt", "b/c.bin"]);
        assert_eq!(z.read("a.txt").unwrap(), b"hello");
        assert_eq!(z.read("b/c.bin").unwrap(), vec![7u8; 5000]);
        assert!(z.entry("b/c.bin").unwrap().comp_size < 5000);
        assert!(z.read("missing").is_err());
    }

    #[test]
    fn rejects_non_zip() {
        assert!(ZipFile::from_bytes(vec![0u8; 10]).is_err());
        assert!(ZipFile::from_bytes(vec![0u8; 4096]).is_err());
    }

    #[test]
    fn zip64_extra_field() {
        let mut uncomp = MAX32;
        let mut comp = 10;
        let mut local = MAX32;
        let mut extra = vec![0x01, 0x00, 16, 0x00];
        extra.extend_from_slice(&5_000_000_000u64.to_le_bytes());
        extra.extend_from_slice(&6_000_000_000u64.to_le_bytes());
        apply_zip64_extra(&extra, &mut uncomp, &mut comp, &mut local);
        assert_eq!((uncomp, comp, local), (5_000_000_000, 10, 6_000_000_000));
    }

    #[test]
    fn inflate_is_capped_at_declared_size() {
        // Central directory claims 10 bytes but the stream inflates to 5000.
        let bytes = ZipBuilder::new().deflated_lying("bomb", &[0u8; 5000], 10).build();
        let z = ZipFile::from_bytes(bytes).unwrap();
        assert!(z.read("bomb").is_err());
    }

    #[test]
    fn truncations_never_panic() {
        let bytes = ZipBuilder::new().stored("a", b"xyz").deflated("b", b"abcabcabc").build();
        for cut in 0..bytes.len() {
            if let Ok(z) = ZipFile::from_bytes(bytes[..cut].to_vec()) {
                let _ = z.read("a");
                let _ = z.read("b");
            }
        }
    }

    #[test]
    fn zip_slip_guard() {
        let root = Path::new("out");
        assert_eq!(resolve_zip_entry(root, "res/a.png"), Some(root.join("res").join("a.png")));
        assert_eq!(resolve_zip_entry(root, "./x//y"), Some(root.join("x").join("y")));
        for bad in ["", "../evil", "a/../../b", "/etc/passwd", "C:/x", "c:x", "a\\..\\b", "\\\\server\\s", "a\0b", "f.txt:ads", "./", "."] {
            assert_eq!(resolve_zip_entry(root, bad), None, "{bad:?}");
        }
    }
}
