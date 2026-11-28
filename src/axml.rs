//! Android binary XML (AXML) parser (port of `src/core/axml.js`).
//!
//! `AndroidManifest.xml` and `res/*.xml` inside an APK are compiled to a
//! chunked binary format: a string pool, an optional resource-id map, then a
//! flat stream of START/END namespace and element chunks. We rebuild the tree.
//!
//! Additions over the JS version:
//! * the resource map (0x0180) is used to restore attribute names that
//!   obfuscators blank out (they rely on resource IDs, so Android still works);
//! * typed values the JS drops (colors, dimensions, floats) are kept as
//!   [`Value::Raw`], so the manifest dump can show them;
//! * [`Node::to_xml`] renders the tree back to text.

use std::collections::HashMap;

use crate::bytes::{u16_at, u32_at, u8_at};
use crate::error::{fmt_err, Result};
use crate::strpool::{read_string_pool, RES_STRING_POOL_TYPE};

pub const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

const RES_XML_TYPE: u16 = 0x0003;
const RES_XML_START_NAMESPACE: u16 = 0x0100;
const RES_XML_END_NAMESPACE: u16 = 0x0101;
const RES_XML_START_ELEMENT: u16 = 0x0102;
const RES_XML_END_ELEMENT: u16 = 0x0103;
const RES_XML_RESOURCE_MAP: u16 = 0x0180;

pub const TYPE_NULL: u8 = 0x00;
pub const TYPE_REFERENCE: u8 = 0x01;
pub const TYPE_ATTRIBUTE: u8 = 0x02;
pub const TYPE_STRING: u8 = 0x03;
pub const TYPE_FLOAT: u8 = 0x04;
pub const TYPE_DIMENSION: u8 = 0x05;
pub const TYPE_FRACTION: u8 = 0x06;
pub const TYPE_INT_DEC: u8 = 0x10;
pub const TYPE_INT_HEX: u8 = 0x11;
pub const TYPE_INT_BOOLEAN: u8 = 0x12;
pub const TYPE_INT_COLOR_FIRST: u8 = 0x1c;
pub const TYPE_INT_COLOR_LAST: u8 = 0x1f;

const NO_INDEX: u32 = 0xffff_ffff;

/// A decoded attribute value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Str(String),
    Int(i32),
    Bool(bool),
    /// `@0xPPTTEEEE` resource reference; resolve it with [`crate::arsc::ResTable`].
    Ref(u32),
    /// Any other typed value (color, dimension, float, `?attr`...).
    Raw { data_type: u8, data: u32 },
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i32> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn ref_id(&self) -> Option<u32> {
        match self {
            Value::Ref(r) if *r != 0 => Some(*r),
            _ => None,
        }
    }

    /// JavaScript `Number(v)` semantics, which the JS parser relies on for
    /// `screenOrientation` and the SDK levels: strings are parsed, booleans
    /// become 0/1, anything unparseable becomes 0.
    pub fn coerce_int(&self) -> i32 {
        match self {
            Value::Int(i) => *i,
            Value::Bool(b) => *b as i32,
            Value::Str(s) => {
                let t = s.trim();
                t.parse::<i32>()
                    .ok()
                    .or_else(|| t.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f.trunc() as i32))
                    .unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// Boolean, accepting `"true"`/`"false"` strings as well.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Int(i) => Some(*i != 0),
            Value::Str(s) if s.eq_ignore_ascii_case("true") => Some(true),
            Value::Str(s) if s.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub ns: String,
    pub prefix: String,
    pub name: String,
    pub value: Value,
    pub data_type: u8,
    pub data: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Node>,
}

impl Node {
    /// Find an attribute. `ns = Some(uri)` requires that namespace,
    /// `ns = None` matches any namespace (needed for `package`, which has none).
    pub fn attr_ns(&self, name: &str, ns: Option<&str>) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name && ns.map_or(true, |n| a.ns == n))
    }

    /// Attribute in the `android:` namespace.
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attr_ns(name, Some(ANDROID_NS))
    }

    /// `android:` attribute value, or `None` when absent.
    pub fn value(&self, name: &str) -> Option<&Value> {
        self.attr(name).map(|a| &a.value)
    }

    pub fn str_value(&self, name: &str) -> Option<&str> {
        self.value(name).and_then(Value::as_str)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    pub fn first_child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Render as indented XML text. `fmt_ref` turns a resource reference into
    /// display text (e.g. `@string/app_name`); pass `None` for `@0x7f...`.
    pub fn to_xml(&self, fmt_ref: Option<&dyn Fn(u32) -> String>) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        let mut namespaces: Vec<(String, String)> = Vec::new();
        collect_ns(self, &mut namespaces);
        self.write_xml(&mut out, 0, &namespaces, fmt_ref);
        out
    }

    fn write_xml(&self, out: &mut String, depth: usize, root_ns: &[(String, String)], fmt_ref: Option<&dyn Fn(u32) -> String>) {
        let pad = "  ".repeat(depth);
        out.push_str(&pad);
        out.push('<');
        out.push_str(&self.name);
        if depth == 0 {
            for (prefix, uri) in root_ns {
                out.push_str(&format!("\n{pad}    xmlns:{prefix}=\"{}\"", escape(uri)));
            }
        }
        for a in &self.attrs {
            let qname = if a.prefix.is_empty() { a.name.clone() } else { format!("{}:{}", a.prefix, a.name) };
            let shown = format_value(a, fmt_ref);
            out.push_str(&format!("\n{pad}    {qname}=\"{}\"", escape(&shown)));
        }
        if self.children.is_empty() {
            out.push_str(" />\n");
        } else {
            out.push_str(">\n");
            for c in &self.children {
                c.write_xml(out, depth + 1, root_ns, fmt_ref);
            }
            out.push_str(&format!("{pad}</{}>\n", self.name));
        }
    }
}

fn collect_ns(n: &Node, acc: &mut Vec<(String, String)>) {
    for a in &n.attrs {
        if !a.ns.is_empty() && !a.prefix.is_empty() && !acc.iter().any(|(_, u)| *u == a.ns) {
            acc.push((a.prefix.clone(), a.ns.clone()));
        }
    }
    for c in &n.children {
        collect_ns(c, acc);
    }
}

fn format_value(a: &Attr, fmt_ref: Option<&dyn Fn(u32) -> String>) -> String {
    match &a.value {
        Value::Null => String::new(),
        Value::Str(s) => s.clone(),
        Value::Int(i) if a.data_type == TYPE_INT_HEX => format!("0x{:08x}", *i as u32),
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Ref(r) => match fmt_ref {
            Some(f) => f(*r),
            None => format!("@0x{r:08x}"),
        },
        Value::Raw { data_type, data } => match *data_type {
            TYPE_ATTRIBUTE => format!("?0x{data:08x}"),
            TYPE_FLOAT => f32::from_bits(*data).to_string(),
            TYPE_DIMENSION => format_complex(*data, &["px", "dp", "sp", "pt", "in", "mm"]),
            TYPE_FRACTION => format_complex(*data, &["%", "%p"]),
            t if (TYPE_INT_COLOR_FIRST..=TYPE_INT_COLOR_LAST).contains(&t) => format!("#{data:08x}"),
            t => format!("(type 0x{t:02x})0x{data:08x}"),
        },
    }
}

/// Decode a `Res_value` complex number (dimension / fraction).
fn format_complex(data: u32, units: &[&str]) -> String {
    const RADIX_MULT: [f64; 4] = [1.0 / 256.0, 1.0 / 32768.0, 1.0 / 8388608.0, 1.0 / 2147483648.0];
    let mantissa = (data & 0xffff_ff00) as i32 as f64;
    let radix = ((data >> 4) & 3) as usize;
    let unit = units.get((data & 0xf) as usize).copied().unwrap_or("?");
    let v = mantissa * RADIX_MULT[radix];
    let v = if units[0] == "%" { v * 100.0 } else { v };
    format!("{}{unit}", (v * 1000.0).round() / 1000.0)
}

fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#10;"),
            c if (c as u32) < 0x20 && c != '\t' => o.push_str(&format!("&#{};", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// Well-known `android:` attribute resource IDs (from the platform's
/// `public.xml`), used only to restore names that an obfuscator blanked out.
fn framework_attr_name(id: u32) -> Option<&'static str> {
    Some(match id {
        0x0101_0001 => "label",
        0x0101_0002 => "icon",
        0x0101_0003 => "name",
        0x0101_0006 => "permission",
        0x0101_000f => "debuggable",
        0x0101_0010 => "exported",
        0x0101_0018 => "authorities",
        0x0101_001e => "screenOrientation",
        0x0101_0119 => "src",
        0x0101_0199 => "drawable",
        0x0101_0202 => "targetActivity",
        0x0101_020c => "minSdkVersion",
        0x0101_021b => "versionCode",
        0x0101_021c => "versionName",
        0x0101_0270 => "targetSdkVersion",
        0x0101_0271 => "maxSdkVersion",
        0x0101_0272 => "testOnly",
        0x0101_0280 => "allowBackup",
        0x0101_0281 => "glEsVersion",
        0x0101_028e => "required",
        0x0101_04ec => "usesCleartextTraffic",
        0x0101_052c => "roundIcon",
        _ => return None,
    })
}

/// Parse an AXML document and return its root element (`<manifest>` when
/// present, otherwise the first top-level element).
pub fn parse_axml(buf: &[u8]) -> Result<Node> {
    if u16_at(buf, 0)? != RES_XML_TYPE {
        return fmt_err("not an Android binary XML file (obfuscated or invalid APK?)");
    }
    let mut pos = u16_at(buf, 2)? as usize;
    let total = (u32_at(buf, 4)? as usize).min(buf.len());

    let mut pool: Vec<String> = Vec::new();
    let mut res_ids: Vec<u32> = Vec::new();
    let mut prefix_by_uri: HashMap<String, String> = HashMap::new();
    let get = |pool: &Vec<String>, i: u32| -> String { pool.get(i as usize).cloned().unwrap_or_default() };

    // stack[0] is the synthetic #document; each START pushes, END pops into parent.
    let mut stack: Vec<Node> = vec![Node { name: "#document".into(), ..Default::default() }];

    while pos + 8 <= total {
        let ctype = u16_at(buf, pos)?;
        let chunk_size = u32_at(buf, pos + 4)? as usize;
        if chunk_size < 8 {
            break;
        }
        match ctype {
            RES_STRING_POOL_TYPE => pool = read_string_pool(buf, pos)?,
            RES_XML_RESOURCE_MAP => {
                let hs = u16_at(buf, pos + 2)? as usize;
                let n = chunk_size.saturating_sub(hs) / 4;
                res_ids = (0..n).filter_map(|i| u32_at(buf, pos + hs + i * 4).ok()).collect();
            }
            RES_XML_START_NAMESPACE => {
                let prefix = get(&pool, u32_at(buf, pos + 16)?);
                let uri = get(&pool, u32_at(buf, pos + 20)?);
                prefix_by_uri.insert(uri, prefix);
            }
            RES_XML_END_NAMESPACE => {}
            RES_XML_START_ELEMENT => {
                let name_idx = u32_at(buf, pos + 20)?;
                let attr_start = u16_at(buf, pos + 24)? as usize;
                let attr_size = (u16_at(buf, pos + 26)? as usize).max(20);
                let attr_count = u16_at(buf, pos + 28)? as usize;
                let mut node = Node { name: get(&pool, name_idx), ..Default::default() };
                // attributeStart is relative to ResXMLTree_attrExt (chunk + 16).
                let attr_base = pos + 16 + attr_start;
                for i in 0..attr_count {
                    let a = attr_base + i * attr_size;
                    if a + 20 > pos + chunk_size {
                        break;
                    }
                    let ns_idx = u32_at(buf, a)?;
                    let name_idx = u32_at(buf, a + 4)?;
                    let raw_idx = u32_at(buf, a + 8)?;
                    let data_type = u8_at(buf, a + 15)?;
                    let data = u32_at(buf, a + 16)?;

                    let ns = if ns_idx == NO_INDEX { String::new() } else { get(&pool, ns_idx) };
                    let mut name = get(&pool, name_idx);
                    if name.is_empty() {
                        if let Some(n) = res_ids.get(name_idx as usize).and_then(|&id| framework_attr_name(id)) {
                            name = n.to_string();
                        }
                    }
                    // Same precedence as the JS: a raw string wins over the typed value.
                    let value = if raw_idx != NO_INDEX {
                        Value::Str(get(&pool, raw_idx))
                    } else {
                        match data_type {
                            TYPE_NULL => Value::Null,
                            TYPE_STRING => Value::Str(get(&pool, data)),
                            TYPE_REFERENCE => Value::Ref(data),
                            TYPE_INT_BOOLEAN => Value::Bool(data != 0),
                            TYPE_INT_DEC | TYPE_INT_HEX => Value::Int(data as i32),
                            t => Value::Raw { data_type: t, data },
                        }
                    };
                    let prefix = if ns.is_empty() {
                        String::new()
                    } else {
                        prefix_by_uri
                            .get(&ns)
                            .cloned()
                            .filter(|p| !p.is_empty())
                            .unwrap_or_else(|| if ns == ANDROID_NS { "android".into() } else { String::new() })
                    };
                    node.attrs.push(Attr { ns, prefix, name, value, data_type, data });
                }
                stack.push(node);
            }
            RES_XML_END_ELEMENT if stack.len() > 1 => {
                let done = stack.pop().expect("len > 1");
                stack.last_mut().expect("document root").children.push(done);
            }
            _ => {}
        }
        pos = match pos.checked_add(chunk_size) {
            Some(p) => p,
            None => break,
        };
    }
    // Close anything left open by a truncated file.
    while stack.len() > 1 {
        let done = stack.pop().expect("len > 1");
        stack.last_mut().expect("document root").children.push(done);
    }
    let mut doc = stack.pop().expect("document root");
    let idx = doc.children.iter().position(|c| c.name == "manifest").unwrap_or(0);
    if doc.children.is_empty() {
        return fmt_err("empty manifest / XML document");
    }
    Ok(doc.children.swap_remove(idx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{sample_manifest, Lcg};

    #[test]
    fn parses_sample_manifest() {
        let m = parse_axml(&sample_manifest()).unwrap();
        assert_eq!(m.name, "manifest");
        assert_eq!(m.attr_ns("package", None).unwrap().value, Value::Str("com.example.test".into()));
        assert_eq!(m.attr("package").map(|a| a.name.clone()), None, "package has no namespace");
        assert_eq!(m.value("versionCode"), Some(&Value::Int(7)));
        let app = m.first_child("application").unwrap();
        assert_eq!(app.str_value("label"), Some("TestApp"));
        let act = app.first_child("activity").unwrap();
        assert_eq!(act.str_value("name"), Some(".Main"));
        let xml = m.to_xml(None);
        assert!(xml.contains("xmlns:android=\"http://schemas.android.com/apk/res/android\""));
        assert!(xml.contains("android:name=\"android.intent.action.MAIN\""));
    }

    #[test]
    fn rejects_non_axml() {
        assert!(parse_axml(b"<?xml version").is_err());
        assert!(parse_axml(&[]).is_err());
    }

    #[test]
    fn truncation_and_bitflips_never_panic() {
        let good = sample_manifest();
        for cut in 0..good.len() {
            let _ = parse_axml(&good[..cut]);
        }
        let mut rng = Lcg(0x5eed);
        for _ in 0..3000 {
            let mut b = good.clone();
            for _ in 0..(1 + rng.next() % 6) {
                let i = (rng.next() as usize) % b.len();
                b[i] = rng.next() as u8;
            }
            let _ = parse_axml(&b);
        }
    }

    #[test]
    fn coerce_like_javascript() {
        assert_eq!(Value::Str("21".into()).coerce_int(), 21);
        assert_eq!(Value::Str("21.9".into()).coerce_int(), 21);
        assert_eq!(Value::Str("P".into()).coerce_int(), 0);
        assert_eq!(Value::Bool(true).coerce_int(), 1);
        assert_eq!(Value::Null.coerce_int(), 0);
        assert_eq!(Value::Ref(0x7f01_0000).coerce_int(), 0);
    }

    #[test]
    fn complex_dimension() {
        // 16dp: mantissa 16 << 8, radix 0 (23p0), unit 1 (dp)
        assert_eq!(format_complex((16 << 8) | 1, &["px", "dp", "sp", "pt", "in", "mm"]), "16dp");
    }
}
