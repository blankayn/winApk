//! Test-only builders for synthetic APKs (Rust counterpart of the upstream
//! `test/lib/make-apk.js`, extended with resources.arsc, signatures and
//! deflated entries). Not compiled into the library or binary.

#![allow(dead_code)]

use crate::axml::ANDROID_NS;
use crate::icon::draw_app_icon;

pub fn u16le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}
pub fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// Deterministic pseudo-random numbers for fuzz-style tests.
pub struct Lcg(pub u64);
impl Lcg {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
}

// ------------------------------------------------------------ string pool

pub fn string_pool(strings: &[&str], utf8: bool) -> Vec<u8> {
    let mut data = Vec::new();
    let mut offsets = Vec::new();
    for s in strings {
        offsets.push(data.len() as u32);
        if utf8 {
            let u16len = s.encode_utf16().count();
            let bytes = s.as_bytes();
            for len in [u16len, bytes.len()] {
                if len > 0x7f {
                    data.push(0x80 | (len >> 8) as u8);
                    data.push(len as u8);
                } else {
                    data.push(len as u8);
                }
            }
            data.extend_from_slice(bytes);
            data.push(0);
        } else {
            let units: Vec<u16> = s.encode_utf16().collect();
            data.extend_from_slice(&u16le(units.len() as u16));
            for u in units {
                data.extend_from_slice(&u16le(u));
            }
            data.extend_from_slice(&[0, 0]);
        }
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let strings_start = 28 + offsets.len() * 4;
    let mut out = Vec::new();
    out.extend_from_slice(&u16le(0x0001));
    out.extend_from_slice(&u16le(28));
    out.extend_from_slice(&u32le((strings_start + data.len()) as u32));
    out.extend_from_slice(&u32le(strings.len() as u32));
    out.extend_from_slice(&u32le(0)); // style count
    out.extend_from_slice(&u32le(if utf8 { 0x100 } else { 0 }));
    out.extend_from_slice(&u32le(strings_start as u32));
    out.extend_from_slice(&u32le(0)); // styles start
    for o in offsets {
        out.extend_from_slice(&u32le(o));
    }
    out.extend_from_slice(&data);
    out
}

// ------------------------------------------------------------ AXML

#[derive(Clone)]
pub enum A {
    Str(String),
    Int(i32),
    Bool(bool),
    Ref(u32),
}

#[derive(Clone)]
pub struct El {
    pub name: String,
    /// (in android namespace?, name, value)
    pub attrs: Vec<(bool, String, A)>,
    pub children: Vec<El>,
}

pub fn el(name: &str) -> El {
    El { name: name.into(), attrs: Vec::new(), children: Vec::new() }
}

impl El {
    pub fn a(mut self, name: &str, v: A) -> Self {
        self.attrs.push((true, name.into(), v));
        self
    }
    pub fn plain(mut self, name: &str, v: A) -> Self {
        self.attrs.push((false, name.into(), v));
        self
    }
    pub fn s(self, name: &str, v: &str) -> Self {
        self.a(name, A::Str(v.into()))
    }
    pub fn child(mut self, c: El) -> Self {
        self.children.push(c);
        self
    }
}

struct Interner(Vec<String>);
impl Interner {
    fn idx(&mut self, s: &str) -> u32 {
        if let Some(i) = self.0.iter().position(|x| x == s) {
            return i as u32;
        }
        self.0.push(s.into());
        (self.0.len() - 1) as u32
    }
}

fn chunk(ty: u16, header: u16, body: &[u8]) -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&u16le(ty));
    c.extend_from_slice(&u16le(header));
    c.extend_from_slice(&u32le((8 + body.len()) as u32));
    c.extend_from_slice(body);
    c
}

fn intern_all(e: &El, s: &mut Interner) {
    s.idx(&e.name);
    for (_, n, v) in &e.attrs {
        s.idx(n);
        if let A::Str(x) = v {
            s.idx(x);
        }
    }
    for c in &e.children {
        intern_all(c, s);
    }
}

fn emit(e: &El, s: &mut Interner, ns: u32, out: &mut Vec<u8>) {
    let mut attrs = Vec::new();
    for (in_ns, n, v) in &e.attrs {
        attrs.extend_from_slice(&u32le(if *in_ns { ns } else { u32::MAX }));
        attrs.extend_from_slice(&u32le(s.idx(n)));
        let (raw, ty, data) = match v {
            A::Str(x) => {
                let i = s.idx(x);
                (i, 0x03u8, i)
            }
            A::Int(i) => (u32::MAX, 0x10, *i as u32),
            A::Bool(b) => (u32::MAX, 0x12, if *b { u32::MAX } else { 0 }),
            A::Ref(r) => (u32::MAX, 0x01, *r),
        };
        attrs.extend_from_slice(&u32le(raw));
        attrs.extend_from_slice(&u16le(8));
        attrs.push(0);
        attrs.push(ty);
        attrs.extend_from_slice(&u32le(data));
    }
    let mut body = Vec::new();
    body.extend_from_slice(&u32le(0)); // line
    body.extend_from_slice(&u32le(u32::MAX)); // comment
    body.extend_from_slice(&u32le(u32::MAX)); // ns
    body.extend_from_slice(&u32le(s.idx(&e.name)));
    body.extend_from_slice(&u16le(20)); // attributeStart
    body.extend_from_slice(&u16le(20)); // attributeSize
    body.extend_from_slice(&u16le(e.attrs.len() as u16));
    body.extend_from_slice(&[0; 6]); // id/class/style index
    body.extend_from_slice(&attrs);
    out.extend(chunk(0x0102, 16, &body));
    for c in &e.children {
        emit(c, s, ns, out);
    }
    let mut end = Vec::new();
    end.extend_from_slice(&u32le(0));
    end.extend_from_slice(&u32le(u32::MAX));
    end.extend_from_slice(&u32le(u32::MAX));
    end.extend_from_slice(&u32le(s.idx(&e.name)));
    out.extend(chunk(0x0103, 16, &end));
}

pub fn build_axml(root: &El) -> Vec<u8> {
    let mut s = Interner(Vec::new());
    let prefix = s.idx("android");
    let ns = s.idx(ANDROID_NS);
    intern_all(root, &mut s);
    let mut body = Vec::new();
    let mut ns_body = Vec::new();
    ns_body.extend_from_slice(&u32le(0));
    ns_body.extend_from_slice(&u32le(u32::MAX));
    ns_body.extend_from_slice(&u32le(prefix));
    ns_body.extend_from_slice(&u32le(ns));
    let mut elements = Vec::new();
    emit(root, &mut s, ns, &mut elements);
    let refs: Vec<&str> = s.0.iter().map(String::as_str).collect();
    body.extend(string_pool(&refs, false));
    body.extend(chunk(0x0100, 16, &ns_body));
    body.extend(elements);
    body.extend(chunk(0x0101, 16, &ns_body));
    chunk(0x0003, 8, &body)
}

// ------------------------------------------------------------ manifest spec

#[derive(Clone)]
pub struct ManifestSpec {
    pub package: String,
    pub label: Option<String>,
    pub version_code: i32,
    pub min_sdk: i32,
    pub target_sdk: i32,
    pub launcher_orientation: Option<i32>,
    pub extra_activity_orientations: Vec<i32>,
    pub extra_permissions: Vec<String>,
    pub exported_service: Option<String>,
    pub abis: Vec<String>,
    pub debuggable: bool,
    /// DER certificate; when set the APK gets v1 + v2 signatures.
    pub cert: Option<Vec<u8>>,
}

impl Default for ManifestSpec {
    fn default() -> Self {
        ManifestSpec {
            package: "com.example.test".into(),
            label: Some("TestApp".into()),
            version_code: 7,
            min_sdk: 21,
            target_sdk: 34,
            launcher_orientation: None,
            extra_activity_orientations: Vec::new(),
            extra_permissions: Vec::new(),
            exported_service: None,
            abis: vec!["arm64-v8a".into()],
            debuggable: false,
            cert: None,
        }
    }
}

pub fn manifest_for(spec: &ManifestSpec) -> Vec<u8> {
    let mut main = el("activity").s("name", ".Main");
    if let Some(o) = spec.launcher_orientation {
        main = main.a("screenOrientation", A::Int(o));
    }
    main = main.child(
        el("intent-filter")
            .child(el("action").s("name", "android.intent.action.MAIN"))
            .child(el("category").s("name", "android.intent.category.LAUNCHER")),
    );
    let mut app = el("application").s("icon", "res/mipmap-hdpi/ic_launcher.png");
    if let Some(l) = &spec.label {
        app = app.s("label", l);
    }
    if spec.debuggable {
        app = app.a("debuggable", A::Bool(true));
    }
    app = app.child(main);
    for (i, o) in spec.extra_activity_orientations.iter().enumerate() {
        app = app.child(el("activity").s("name", &format!(".A{i}")).a("screenOrientation", A::Int(*o)));
    }
    if let Some(s) = &spec.exported_service {
        app = app.child(el("service").s("name", s).a("exported", A::Bool(true)));
    }
    let mut m = el("manifest")
        .plain("package", A::Str(spec.package.clone()))
        .a("versionCode", A::Int(spec.version_code))
        .s("versionName", "1.2.3")
        .child(el("uses-sdk").a("minSdkVersion", A::Int(spec.min_sdk)).a("targetSdkVersion", A::Int(spec.target_sdk)))
        .child(el("uses-permission").s("name", "android.permission.INTERNET"));
    for p in &spec.extra_permissions {
        m = m.child(el("uses-permission").s("name", p));
    }
    build_axml(&m.child(app))
}

pub fn sample_manifest() -> Vec<u8> {
    manifest_for(&ManifestSpec::default())
}

pub fn sample_apk(spec: &ManifestSpec) -> Vec<u8> {
    let mut z = ZipBuilder::new()
        .deflated("AndroidManifest.xml", &manifest_for(spec))
        .stored("res/mipmap-hdpi/ic_launcher.png", &draw_app_icon(96))
        .stored("classes.dex", b"dex\n035\0");
    for abi in &spec.abis {
        z = z.stored(&format!("lib/{abi}/libtest.so"), b"\x7fELF-fake");
    }
    if let Some(cert) = &spec.cert {
        z = z.stored("META-INF/CERT.RSA", &pkcs7_with(cert)).signing_block(v2_signing_block(&[cert]));
    }
    z.build()
}

// ------------------------------------------------------------ ZIP

struct ZEntry {
    name: String,
    method: u16,
    data: Vec<u8>,
    uncomp: u32,
}

pub struct ZipBuilder {
    entries: Vec<ZEntry>,
    comment: Vec<u8>,
    sig_block: Vec<u8>,
}

impl ZipBuilder {
    pub fn new() -> Self {
        ZipBuilder { entries: Vec::new(), comment: Vec::new(), sig_block: Vec::new() }
    }
    pub fn stored(mut self, name: &str, data: &[u8]) -> Self {
        self.entries.push(ZEntry { name: name.into(), method: 0, data: data.to_vec(), uncomp: data.len() as u32 });
        self
    }
    pub fn deflated(mut self, name: &str, data: &[u8]) -> Self {
        let c = miniz_oxide::deflate::compress_to_vec(data, 6);
        self.entries.push(ZEntry { name: name.into(), method: 8, data: c, uncomp: data.len() as u32 });
        self
    }
    pub fn deflated_lying(mut self, name: &str, data: &[u8], claimed: u32) -> Self {
        let c = miniz_oxide::deflate::compress_to_vec(data, 6);
        self.entries.push(ZEntry { name: name.into(), method: 8, data: c, uncomp: claimed });
        self
    }
    pub fn comment(mut self, c: &[u8]) -> Self {
        self.comment = c.to_vec();
        self
    }
    pub fn signing_block(mut self, b: Vec<u8>) -> Self {
        self.sig_block = b;
        self
    }
    pub fn build(self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for e in &self.entries {
            let off = out.len() as u32;
            let name = e.name.as_bytes();
            out.extend_from_slice(&u32le(0x0403_4b50));
            out.extend_from_slice(&u16le(20));
            out.extend_from_slice(&u16le(0));
            out.extend_from_slice(&u16le(e.method));
            out.extend_from_slice(&[0; 8]); // time, date, crc
            out.extend_from_slice(&u32le(e.data.len() as u32));
            out.extend_from_slice(&u32le(e.uncomp));
            out.extend_from_slice(&u16le(name.len() as u16));
            out.extend_from_slice(&u16le(0));
            out.extend_from_slice(name);
            out.extend_from_slice(&e.data);

            cd.extend_from_slice(&u32le(0x0201_4b50));
            cd.extend_from_slice(&u16le(20));
            cd.extend_from_slice(&u16le(20));
            cd.extend_from_slice(&u16le(0));
            cd.extend_from_slice(&u16le(e.method));
            cd.extend_from_slice(&[0; 8]);
            cd.extend_from_slice(&u32le(e.data.len() as u32));
            cd.extend_from_slice(&u32le(e.uncomp));
            cd.extend_from_slice(&u16le(name.len() as u16));
            cd.extend_from_slice(&[0; 12]); // extra len, comment len, disk, int attr, ext attr
            cd.extend_from_slice(&u32le(off));
            cd.extend_from_slice(name);
        }
        out.extend_from_slice(&self.sig_block);
        let cd_off = out.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&u32le(0x0605_4b50));
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&u16le(self.entries.len() as u16));
        out.extend_from_slice(&u16le(self.entries.len() as u16));
        out.extend_from_slice(&u32le(cd.len() as u32));
        out.extend_from_slice(&u32le(cd_off));
        out.extend_from_slice(&u16le(self.comment.len() as u16));
        out.extend_from_slice(&self.comment);
        out
    }
}

// ------------------------------------------------------------ DER / signatures

pub fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut o = vec![tag];
    let n = content.len();
    if n < 0x80 {
        o.push(n as u8);
    } else if n < 0x100 {
        o.extend_from_slice(&[0x81, n as u8]);
    } else {
        o.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
    o.extend_from_slice(content);
    o
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn name(cn: &str) -> Vec<u8> {
    let rdn = |oid: &[u8], v: &str| der(0x31, &der(0x30, &cat(&[der(0x06, oid), der(0x0c, v.as_bytes())])));
    der(0x30, &cat(&[rdn(&[0x55, 0x04, 0x03], cn), rdn(&[0x55, 0x04, 0x0a], "Android")]))
}

/// A structurally valid (not cryptographically valid) X.509 certificate.
pub fn fake_cert(cn: &str, not_before: &str, not_after: &str) -> Vec<u8> {
    let alg = der(0x30, &cat(&[der(0x06, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]), der(0x05, &[])]));
    let tbs = der(0x30, &cat(&[
        der(0xa0, &der(0x02, &[2])),
        der(0x02, &[0x01, 0x23]),
        alg.clone(),
        name(cn),
        der(0x30, &cat(&[der(0x17, not_before.as_bytes()), der(0x17, not_after.as_bytes())])),
        name(cn),
        der(0x30, &cat(&[alg.clone(), der(0x03, &[0, 1, 2, 3])])),
    ]));
    der(0x30, &cat(&[tbs, alg, der(0x03, &[0, 9, 9, 9])]))
}

pub fn pkcs7_with(cert: &[u8]) -> Vec<u8> {
    let signed_data = der(0x30, &cat(&[
        der(0x02, &[1]),
        der(0x31, &[]),
        der(0x30, &der(0x06, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01])),
        der(0xa0, cert),
        der(0x31, &[]),
    ]));
    der(0x30, &cat(&[der(0x06, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02]), der(0xa0, &signed_data)]))
}

fn lp(b: &[u8]) -> Vec<u8> {
    let mut o = u32le(b.len() as u32).to_vec();
    o.extend_from_slice(b);
    o
}

pub fn v2_signing_block(certs: &[&[u8]]) -> Vec<u8> {
    let cert_seq: Vec<u8> = certs.iter().flat_map(|c| lp(c)).collect();
    let signed_data = cat(&[lp(&[]), lp(&cert_seq), lp(&[])]);
    let signer = cat(&[lp(&signed_data), lp(&[]), lp(&[])]);
    let value = lp(&lp(&signer));
    let mut pairs = Vec::new();
    pairs.extend_from_slice(&((4 + value.len()) as u64).to_le_bytes());
    pairs.extend_from_slice(&u32le(0x7109_871a));
    pairs.extend_from_slice(&value);
    let size = (pairs.len() + 8 + 16) as u64;
    let mut b = size.to_le_bytes().to_vec();
    b.extend_from_slice(&pairs);
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(b"APK Sig Block 42");
    b
}

// ------------------------------------------------------------ resources.arsc

struct ResEntry {
    type_id: u8,
    idx: u16,
    key: String,
    /// (language, density) config
    lang: String,
    density: u16,
    data_type: u8,
    value: Result<String, u32>, // string or raw data
}

pub struct ArscBuilder {
    entries: Vec<ResEntry>,
    compact: bool,
}

impl ArscBuilder {
    pub fn new() -> Self {
        ArscBuilder { entries: Vec::new(), compact: false }
    }
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
    /// type 1 = string
    pub fn string_entry(mut self, idx: u16, key: &str, variants: &[(&str, &str)]) -> Self {
        for (lang, v) in variants {
            self.entries.push(ResEntry { type_id: 1, idx, key: key.into(), lang: (*lang).into(), density: 0, data_type: 0x03, value: Ok((*v).into()) });
        }
        self
    }
    /// type 2 = mipmap
    pub fn file_entry(mut self, idx: u16, key: &str, variants: &[(u16, &str)]) -> Self {
        for (d, v) in variants {
            self.entries.push(ResEntry { type_id: 2, idx, key: key.into(), lang: String::new(), density: *d, data_type: 0x03, value: Ok((*v).into()) });
        }
        self
    }
    pub fn reference_entry(mut self, idx: u16, key: &str, target: u32) -> Self {
        self.entries.push(ResEntry { type_id: 1, idx, key: key.into(), lang: String::new(), density: 0, data_type: 0x01, value: Err(target) });
        self
    }

    pub fn build(self) -> Vec<u8> {
        let mut strings = Interner(Vec::new());
        let mut keys = Interner(Vec::new());
        for e in &self.entries {
            if let Ok(s) = &e.value {
                strings.idx(s);
            }
            keys.idx(&e.key);
        }
        // group by (type, lang, density)
        let mut groups: Vec<(u8, String, u16)> = Vec::new();
        for e in &self.entries {
            let g = (e.type_id, e.lang.clone(), e.density);
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
        let mut type_chunks = Vec::new();
        for (tid, lang, density) in &groups {
            let count = self.entries.iter().filter(|e| e.type_id == *tid).map(|e| e.idx as u32 + 1).max().unwrap_or(0);
            let mut offsets = vec![u32::MAX; count as usize];
            let mut data = Vec::new();
            for e in self.entries.iter().filter(|e| e.type_id == *tid && &e.lang == lang && e.density == *density) {
                offsets[e.idx as usize] = data.len() as u32;
                let v = match &e.value {
                    Ok(s) => strings.idx(s),
                    Err(r) => *r,
                };
                let k = keys.idx(&e.key);
                if self.compact {
                    data.extend_from_slice(&u16le(k as u16));
                    data.extend_from_slice(&u16le(0x0008 | ((e.data_type as u16) << 8)));
                    data.extend_from_slice(&u32le(v));
                } else {
                    data.extend_from_slice(&u16le(8));
                    data.extend_from_slice(&u16le(0));
                    data.extend_from_slice(&u32le(k));
                    data.extend_from_slice(&u16le(8));
                    data.push(0);
                    data.push(e.data_type);
                    data.extend_from_slice(&u32le(v));
                }
            }
            let mut config = vec![0u8; 64];
            config[0..4].copy_from_slice(&u32le(64));
            let lb = lang.as_bytes();
            config[8..8 + lb.len().min(2)].copy_from_slice(&lb[..lb.len().min(2)]);
            config[14..16].copy_from_slice(&u16le(*density));
            let header = 20 + 64;
            let mut body = Vec::new();
            body.push(*tid);
            body.push(0); // flags
            body.extend_from_slice(&u16le(0));
            body.extend_from_slice(&u32le(count));
            body.extend_from_slice(&u32le((header + count as usize * 4) as u32));
            body.extend_from_slice(&config);
            for o in offsets {
                body.extend_from_slice(&u32le(o));
            }
            body.extend_from_slice(&data);
            type_chunks.extend(chunk(0x0201, header as u16, &body));
        }
        let type_pool = string_pool(&["string", "mipmap"], false);
        let key_refs: Vec<&str> = keys.0.iter().map(String::as_str).collect();
        let key_pool = string_pool(&key_refs, false);

        let pkg_header = 288usize;
        let mut pkg_body = Vec::new();
        pkg_body.extend_from_slice(&u32le(0x7f));
        pkg_body.extend_from_slice(&[0u8; 256]);
        pkg_body.extend_from_slice(&u32le(pkg_header as u32)); // typeStrings
        pkg_body.extend_from_slice(&u32le(2));
        pkg_body.extend_from_slice(&u32le((pkg_header + type_pool.len()) as u32)); // keyStrings
        pkg_body.extend_from_slice(&u32le(key_refs.len() as u32));
        pkg_body.extend_from_slice(&u32le(0));
        pkg_body.extend_from_slice(&type_pool);
        pkg_body.extend_from_slice(&key_pool);
        pkg_body.extend_from_slice(&type_chunks);
        let pkg = chunk(0x0200, pkg_header as u16, &pkg_body);

        let str_refs: Vec<&str> = strings.0.iter().map(String::as_str).collect();
        let mut table_body = u32le(1).to_vec();
        table_body.extend(string_pool(&str_refs, true));
        table_body.extend(pkg);
        chunk(0x0002, 12, &table_body)
    }
}
