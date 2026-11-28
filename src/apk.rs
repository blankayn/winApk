//! Offline APK metadata (port of `src/core/apk.js` `parseApk`).
//!
//! Package, version, label, launcher activity, orientation, ABIs and icon,
//! with no aapt, adb or network. On top of the JS fields it also collects
//! permissions, features, components, security flags, native libraries and
//! signing certificates, which `apkstart diff` needs.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use crate::arsc::ResTable;
use crate::axml::{parse_axml, Node, Value};
use crate::error::{fmt_err, Error, Result};
use crate::icon::ImageKind;
use crate::pkgname::valid_package_name;
use crate::sign::{read_signing, Signing};
use crate::zip::ZipFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    Landscape,
}

impl Orientation {
    pub fn as_str(self) -> &'static str {
        match self {
            Orientation::Portrait => "portrait",
            Orientation::Landscape => "landscape",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Icon {
    /// Path inside the APK, e.g. `res/mipmap-xxhdpi-v4/ic_launcher.png`.
    pub file: String,
    pub data: Vec<u8>,
    pub kind: ImageKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub name: String,
    pub max_sdk: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feature {
    pub name: String,
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ComponentKind {
    Activity,
    ActivityAlias,
    Service,
    Receiver,
    Provider,
}

impl ComponentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ComponentKind::Activity => "activity",
            ComponentKind::ActivityAlias => "activity-alias",
            ComponentKind::Service => "service",
            ComponentKind::Receiver => "receiver",
            ComponentKind::Provider => "provider",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub kind: ComponentKind,
    pub name: String,
    pub exported: bool,
    /// Permission a caller needs, if the component declares one.
    pub permission: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApkInfo {
    pub file_path: String,
    pub size_bytes: u64,
    pub package: String,
    pub label: String,
    pub version_name: String,
    pub version_code: i64,
    pub min_sdk: i32,
    pub target_sdk: i32,
    pub launch_activity: Option<String>,
    pub abis: Vec<String>,
    pub orientation: Option<Orientation>,
    pub icon: Option<Icon>,
    // ---- additions over the JS version ----
    pub permissions: Vec<Permission>,
    pub features: Vec<Feature>,
    pub components: Vec<Component>,
    pub debuggable: bool,
    pub allow_backup: bool,
    pub uses_cleartext_traffic: Option<bool>,
    pub test_only: bool,
    /// ABI -> sorted native library file names.
    pub native_libs: BTreeMap<String, Vec<String>>,
    pub dex_count: usize,
    pub signing: Signing,
}

/// Parse an APK file. Only the central directory and the entries needed are
/// read, never the whole file.
pub fn parse_apk(path: impl AsRef<Path>) -> Result<ApkInfo> {
    let path = path.as_ref();
    let size = std::fs::metadata(path)?.len();
    if size < 1024 {
        return fmt_err("file too small to be an APK");
    }
    let zip = ZipFile::<File>::open(path)?;
    parse_apk_zip(&zip, &path.display().to_string(), size)
}

/// Parse an APK held in memory (tests, or callers that already have the bytes).
pub fn parse_apk_bytes(bytes: Vec<u8>, name: &str) -> Result<ApkInfo> {
    let size = bytes.len() as u64;
    let zip = ZipFile::from_bytes(bytes)?;
    parse_apk_zip(&zip, name, size)
}

/// Is the ZIP magic `PK` at the start of the file?
pub fn quick_check(path: impl AsRef<Path>) -> bool {
    let mut b = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b[0] == 0x50 && b[1] == 0x4b
}

/// Make a component class name fully qualified, Android-style.
pub fn qualify(pkg: &str, name: &str) -> String {
    if name.starts_with('.') {
        format!("{pkg}{name}")
    } else if !name.contains('.') {
        format!("{pkg}.{name}")
    } else {
        name.to_string()
    }
}

fn is_launcher(node: &Node) -> bool {
    node.children_named("intent-filter").any(|f| {
        let main = f.children_named("action").any(|a| a.str_value("name") == Some("android.intent.action.MAIN"));
        let launcher = f.children_named("category").any(|c| c.str_value("name") == Some("android.intent.category.LAUNCHER"));
        main && launcher
    })
}

/// `android:screenOrientation` values that pin one orientation. Sensor-driven
/// values (unspecified, sensor, user, fullSensor...) are deliberately ignored.
const ORI_PORTRAIT: [i32; 4] = [1, 5, 7, 13];
const ORI_LANDSCAPE: [i32; 4] = [2, 4, 6, 12];

/// Natural orientation from declared activities; the launcher counts 4x.
/// ApkStart picks the emulator panel from this so the app isn't letterboxed.
pub fn detect_orientation(acts: &[&Node], launcher: Option<&Node>) -> Option<Orientation> {
    let (mut portrait, mut landscape) = (0, 0);
    for a in acts {
        let v = a.value("screenOrientation").map_or(0, Value::coerce_int);
        let w = if launcher.is_some_and(|l| std::ptr::eq(l, *a)) { 4 } else { 1 };
        if ORI_PORTRAIT.contains(&v) {
            portrait += w;
        } else if ORI_LANDSCAPE.contains(&v) {
            landscape += w;
        }
    }
    match portrait.cmp(&landscape) {
        _ if portrait == 0 && landscape == 0 => None,
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(Orientation::Portrait),
        std::cmp::Ordering::Less => Some(Orientation::Landscape),
    }
}

fn is_image(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".png") || l.ends_with(".webp") || l.ends_with(".jpg") || l.ends_with(".jpeg")
}

fn is_xml(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".xml")
}

struct IconCtx<'a, R: Read + Seek> {
    zip: &'a ZipFile<R>,
    res: Option<&'a ResTable>,
}

impl<R: Read + Seek> IconCtx<'_, R> {
    fn bitmap(&self, file: &str) -> Option<Icon> {
        if !is_image(file) || !self.zip.has(file) {
            return None;
        }
        let data = self.zip.read(file).ok()?;
        (data.len() > 100).then(|| Icon { file: file.to_string(), kind: ImageKind::sniff(&data), data })
    }

    /// `android:drawable` / `android:src` on a node, resolved to an APK path.
    fn drawable_file(&self, node: &Node) -> Option<String> {
        for name in ["drawable", "src"] {
            let Some(a) = node.attr(name) else { continue };
            match (&a.value, self.res) {
                (Value::Ref(r), Some(res)) => {
                    if let Some(f) = res.resolve_file(*r) {
                        return Some(f);
                    }
                }
                (Value::Str(s), _) => return Some(s.clone()),
                _ => {}
            }
        }
        None
    }

    /// Depth-first search for a bitmap, following nested XML drawables up to 3 levels
    /// (`<adaptive-icon><foreground><inset android:drawable=...>`, `<layer-list>`...).
    fn search_node(&self, node: &Node, depth: u32) -> Option<Icon> {
        if let Some(file) = self.drawable_file(node) {
            if let Some(i) = self.bitmap(&file) {
                return Some(i);
            }
            if is_xml(&file) && depth < 3 && self.zip.has(&file) {
                if let Some(i) = self.zip.read(&file).ok().and_then(|b| self.search_xml(&b, depth + 1)) {
                    return Some(i);
                }
            }
        }
        node.children.iter().find_map(|c| self.search_node(c, depth))
    }

    fn search_xml(&self, xml: &[u8], depth: u32) -> Option<Icon> {
        let root = parse_axml(xml).ok()?;
        for key in ["foreground", "background", "monochrome"] {
            let node = root.first_child(key).or_else(|| (root.name == key).then_some(&root));
            if let Some(i) = node.and_then(|n| self.search_node(n, depth)) {
                return Some(i);
            }
        }
        self.search_node(&root, depth)
    }

    /// Last resort: the biggest icon-looking bitmap under `res/`.
    fn guess(&self) -> Option<Icon> {
        let mut scored: Vec<(f64, &str)> = self
            .zip
            .entries()
            .iter()
            .filter(|e| e.name.starts_with("res/") && is_image(&e.name))
            .map(|e| {
                let n = e.name.to_ascii_lowercase();
                let mut s = e.uncomp_size as f64;
                if n.contains("ic_launcher") || n.contains("app_icon") || n.contains("ic_app") {
                    s *= 6.0;
                }
                if n.contains("_round") || n.contains("_foreground") || n.contains("_background") {
                    s *= 0.4;
                }
                if n.contains("xxxhdpi") {
                    s *= 1.6;
                } else if n.contains("xxhdpi") {
                    s *= 1.4;
                } else if n.contains("xhdpi") {
                    s *= 1.2;
                }
                (s, e.name.as_str())
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.iter().take(30).find_map(|(_, n)| self.bitmap(n))
    }
}

fn label_of(app: &Node, res: Option<&ResTable>) -> Option<String> {
    let a = app.attr("label")?;
    match (&a.value, res) {
        (Value::Ref(r), Some(res)) => res.resolve_string(*r),
        (Value::Str(s), _) => Some(s.clone()),
        _ => None,
    }
}

fn normalize_label(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect()
}

pub fn parse_apk_zip<R: Read + Seek>(zip: &ZipFile<R>, file_path: &str, size_bytes: u64) -> Result<ApkInfo> {
    if !zip.has("AndroidManifest.xml") {
        return fmt_err("no AndroidManifest.xml: not a single APK (maybe a split .apks/.xapk bundle)");
    }
    let manifest = parse_axml(&zip.read("AndroidManifest.xml")?)?;

    // `package` has no namespace, so look it up in any namespace.
    let package = manifest
        .attr_ns("package", None)
        .and_then(|a| a.value.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Format("no package name in manifest".into()))?
        .to_string();
    if !valid_package_name(&package) {
        let shown: String = package.chars().take(80).collect();
        return fmt_err(format!("invalid package name in manifest: {shown:?}"));
    }

    let version_name = match manifest.value("versionName") {
        Some(Value::Str(s)) if !s.is_empty() => s.clone(),
        Some(Value::Int(i)) if *i != 0 => i.to_string(),
        _ => "1.0".to_string(),
    };
    let version_code = manifest.value("versionCode").and_then(Value::as_int).map_or(0, |v| v as u32 as i64);

    let uses_sdk = manifest.first_child("uses-sdk");
    let sdk = |k: &str| uses_sdk.and_then(|u| u.value(k)).map_or(0, Value::coerce_int);
    let (min_sdk, target_sdk) = (sdk("minSdkVersion"), sdk("targetSdkVersion"));

    let empty = Node::default();
    let app = manifest.first_child("application").unwrap_or(&empty);

    let res = if zip.has("resources.arsc") { zip.read("resources.arsc").ok().and_then(|b| ResTable::parse(&b).ok()) } else { None };

    // ---- label ----
    let label = label_of(app, res.as_ref()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        let last = package.rsplit('.').next().unwrap_or(&package);
        let mut c = last.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
    });

    // ---- launcher activity ----
    let acts: Vec<&Node> = app.children_named("activity").chain(app.children_named("activity-alias")).collect();
    let launcher = acts.iter().copied().find(|a| is_launcher(a));
    let launch_activity = launcher.and_then(|l| {
        let n = l.str_value("name")?;
        let target = l.str_value("targetActivity");
        Some(match (l.name.as_str(), target) {
            ("activity-alias", Some(t)) => qualify(&package, t),
            _ => qualify(&package, n),
        })
    });

    let orientation = detect_orientation(&acts, launcher);

    // ---- icon ----
    let ctx = IconCtx { zip, res: res.as_ref() };
    let icon_attr = app.attr("icon").or_else(|| app.attr("roundIcon"));
    let icon_file = icon_attr.and_then(|a| match (&a.value, res.as_ref()) {
        (Value::Ref(r), Some(res)) => res.resolve_file(*r),
        (Value::Str(s), _) => Some(s.clone()),
        _ => None,
    });
    let icon = icon_file
        .filter(|f| zip.has(f))
        .and_then(|f| {
            if is_xml(&f) {
                zip.read(&f).ok().and_then(|b| ctx.search_xml(&b, 0))
            } else {
                zip.read(&f).ok().map(|data| Icon { kind: ImageKind::sniff(&data), file: f, data })
            }
        })
        .or_else(|| ctx.guess());

    // ---- ABIs / native libs ----
    let mut abis: Vec<String> = Vec::new();
    let mut native_libs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in zip.names() {
        let Some(rest) = n.strip_prefix("lib/") else { continue };
        let mut it = rest.splitn(2, '/');
        let abi = it.next().unwrap_or("");
        if abi.is_empty() {
            continue;
        }
        if !abis.iter().any(|a| a == abi) {
            abis.push(abi.to_string());
        }
        if let Some(file) = it.next().filter(|f| f.ends_with(".so")) {
            native_libs.entry(abi.to_string()).or_default().push(file.to_string());
        }
    }
    for v in native_libs.values_mut() {
        v.sort();
        v.dedup();
    }
    let dex_count = zip.names().filter(|n| !n.contains('/') && n.starts_with("classes") && n.ends_with(".dex")).count();

    // ---- permissions / features ----
    let mut permissions: Vec<Permission> = Vec::new();
    for tag in ["uses-permission", "uses-permission-sdk-23", "uses-permission-sdk-m"] {
        for p in manifest.children_named(tag) {
            if let Some(name) = p.str_value("name") {
                if !permissions.iter().any(|x| x.name == name) {
                    let max_sdk = p.value("maxSdkVersion").map(Value::coerce_int).filter(|v| *v > 0);
                    permissions.push(Permission { name: name.to_string(), max_sdk });
                }
            }
        }
    }
    permissions.sort_by(|a, b| a.name.cmp(&b.name));
    let mut features: Vec<Feature> = manifest
        .children_named("uses-feature")
        .filter_map(|f| {
            let name = f.str_value("name")?.to_string();
            Some(Feature { name, required: f.value("required").and_then(Value::as_bool).unwrap_or(true) })
        })
        .collect();
    features.sort_by(|a, b| a.name.cmp(&b.name));
    features.dedup_by(|a, b| a.name == b.name);

    // ---- components ----
    let mut components = Vec::new();
    for (tag, kind) in [
        ("activity", ComponentKind::Activity),
        ("activity-alias", ComponentKind::ActivityAlias),
        ("service", ComponentKind::Service),
        ("receiver", ComponentKind::Receiver),
        ("provider", ComponentKind::Provider),
    ] {
        for c in app.children_named(tag) {
            let Some(name) = c.str_value("name") else { continue };
            let has_filter = c.first_child("intent-filter").is_some();
            // Android's default: exported iff it has an intent filter. Providers
            // default to unexported from targetSdk 17. (targetSdk 31+ requires an
            // explicit value whenever there is an intent filter.)
            let default = match kind {
                ComponentKind::Provider => target_sdk > 0 && target_sdk < 17,
                _ => has_filter,
            };
            components.push(Component {
                kind,
                name: qualify(&package, name),
                exported: c.value("exported").and_then(Value::as_bool).unwrap_or(default),
                permission: c.str_value("permission").map(str::to_string),
            });
        }
    }

    let flag = |k: &str| app.value(k).and_then(Value::as_bool);

    Ok(ApkInfo {
        file_path: file_path.to_string(),
        size_bytes,
        label: normalize_label(&label),
        package,
        version_name,
        version_code,
        min_sdk,
        target_sdk,
        launch_activity,
        abis,
        orientation,
        icon,
        permissions,
        features,
        components,
        debuggable: flag("debuggable").unwrap_or(false),
        allow_backup: flag("allowBackup").unwrap_or(true),
        uses_cleartext_traffic: flag("usesCleartextTraffic"),
        test_only: flag("testOnly").unwrap_or(false),
        native_libs,
        dex_count,
        signing: read_signing(zip),
    })
}

/// Decode the manifest back to XML text, rendering references as
/// `@string/app_name` (or `@0x...` when the resource table doesn't know them).
pub fn manifest_xml<R: Read + Seek>(zip: &ZipFile<R>) -> Result<String> {
    let manifest = parse_axml(&zip.read("AndroidManifest.xml")?)?;
    let res = zip.read("resources.arsc").ok().and_then(|b| ResTable::parse(&b).ok());
    let fmt = |r: u32| -> String {
        if r >> 24 == 0x01 {
            return format!("@android:0x{r:08x}");
        }
        res.as_ref().and_then(|t| t.name_of(r)).unwrap_or_else(|| format!("@0x{r:08x}"))
    };
    Ok(manifest.to_xml(Some(&fmt)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{sample_apk, ManifestSpec};

    #[test]
    fn parses_sample_apk_like_the_js_selftest() {
        let info = parse_apk_bytes(sample_apk(&ManifestSpec::default()), "t.apk").unwrap();
        assert_eq!(info.package, "com.example.test");
        assert_eq!(info.version_name, "1.2.3");
        assert_eq!(info.version_code, 7);
        assert_eq!((info.min_sdk, info.target_sdk), (21, 34));
        assert_eq!(info.label, "TestApp");
        assert_eq!(info.launch_activity.as_deref(), Some("com.example.test.Main"));
        assert_eq!(info.abis, ["arm64-v8a"]);
        assert_eq!(info.native_libs["arm64-v8a"], ["libtest.so"]);
        assert_eq!(info.dex_count, 1);
        let icon = info.icon.unwrap();
        assert_eq!(icon.file, "res/mipmap-hdpi/ic_launcher.png");
        assert_eq!(icon.kind, ImageKind::Png);
        assert_eq!(info.permissions.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["android.permission.INTERNET"]);
        let main = &info.components[0];
        assert!(main.exported, "launcher activity with intent-filter is exported by default");
        assert!(!info.signing.is_signed());
    }

    #[test]
    fn rejects_malicious_package_name() {
        let spec = ManifestSpec { package: "../../evil;rm".into(), ..Default::default() };
        let err = parse_apk_bytes(sample_apk(&spec), "t.apk").unwrap_err().to_string();
        assert!(err.contains("invalid package name"), "{err}");
    }

    #[test]
    fn label_fallback_and_normalisation() {
        let spec = ManifestSpec { label: None, ..Default::default() };
        assert_eq!(parse_apk_bytes(sample_apk(&spec), "t").unwrap().label, "Test");
        let spec = ManifestSpec { label: Some("  My \n  App\t ".into()), ..Default::default() };
        assert_eq!(parse_apk_bytes(sample_apk(&spec), "t").unwrap().label, "My App");
    }

    #[test]
    fn orientation_weighting() {
        let spec = ManifestSpec { launcher_orientation: Some(2), extra_activity_orientations: vec![1, 1, 1], ..Default::default() };
        let info = parse_apk_bytes(sample_apk(&spec), "t").unwrap();
        assert_eq!(info.orientation, Some(Orientation::Landscape), "launcher counts 4x: 4 vs 3");
        let spec = ManifestSpec { launcher_orientation: Some(4), extra_activity_orientations: vec![1, 1, 1, 7, 10], ..Default::default() };
        assert_eq!(parse_apk_bytes(sample_apk(&spec), "t").unwrap().orientation, None, "4 vs 4 is a tie");
        let spec = ManifestSpec { extra_activity_orientations: vec![3, 10, 11], ..Default::default() };
        assert_eq!(parse_apk_bytes(sample_apk(&spec), "t").unwrap().orientation, None, "sensor values ignored");
    }

    #[test]
    fn split_bundle_is_reported() {
        let zip = crate::testutil::ZipBuilder::new().stored("base.apk", &[0u8; 2048]).build();
        let err = parse_apk_bytes(zip, "x.apks").unwrap_err().to_string();
        assert!(err.contains("split"), "{err}");
    }

    #[test]
    fn qualify_names() {
        assert_eq!(qualify("a.b", ".Main"), "a.b.Main");
        assert_eq!(qualify("a.b", "Main"), "a.b.Main");
        assert_eq!(qualify("a.b", "x.y.Main"), "x.y.Main");
    }

    #[test]
    fn manifest_dump() {
        let zip = ZipFile::from_bytes(sample_apk(&ManifestSpec::default())).unwrap();
        let xml = manifest_xml(&zip).unwrap();
        assert!(xml.starts_with("<?xml"));
        assert!(xml.contains("package=\"com.example.test\""));
        assert!(xml.contains("android:versionCode=\"7\""));
        assert!(xml.contains("</manifest>"));
    }
}
