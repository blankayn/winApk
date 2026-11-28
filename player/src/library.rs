//! The app library: imported apps live under `%LOCALAPPDATA%\ApkStartPlayer`.
//!
//! ```text
//! ApkStartPlayer\
//!   library.json, settings.json, emulator.log
//!   apps\<package>\base.apk [split APKs] [obb files] icon.png
//!   staging\<n>\            (imports in progress / awaiting confirmation)
//! ```
//!
//! Imports copy the file, so the original can be moved or deleted.
//! `.apk` is copied as is. `.xapk` / `.apks` bundles are unpacked: split
//! APKs are installed with `install-multiple`, and OBB data is pushed to
//! `/sdcard/Android/obb/<package>/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use apkstart::apk::{parse_apk, ApkInfo};
use apkstart::axml::parse_axml;
use apkstart::diff::{diff, DiffOptions, DiffReport};
use apkstart::zip::{resolve_zip_entry, ZipFile};
use serde::{Deserialize, Serialize};

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir());
    base.join("ApkStartPlayer")
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Obb {
    /// File name inside the app folder.
    pub file: String,
    /// Absolute path on the device.
    pub device_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibApp {
    pub package: String,
    pub label: String,
    pub version_name: String,
    pub version_code: i64,
    pub min_sdk: i32,
    pub target_sdk: i32,
    pub abis: Vec<String>,
    pub permissions: Vec<String>,
    pub launch_activity: Option<String>,
    pub signer: Option<String>,
    pub debug_signed: bool,
    /// APK file names in the app folder; the base APK comes first.
    pub apks: Vec<String>,
    #[serde(default)]
    pub obbs: Vec<Obb>,
    pub has_icon: bool,
    pub size_bytes: u64,
    pub source_name: String,
    pub imported_at: u64,
    #[serde(default)]
    pub last_played: Option<u64>,
    /// versionCode we last installed on the emulator.
    #[serde(default)]
    pub installed_version: Option<i64>,
}

impl LibApp {
    pub fn dir(&self) -> PathBuf {
        app_dir(&self.package)
    }
    pub fn apk_paths(&self) -> Vec<PathBuf> {
        self.apks.iter().map(|f| self.dir().join(f)).collect()
    }
    pub fn base_apk(&self) -> PathBuf {
        self.dir().join(&self.apks[0])
    }
    pub fn icon_path(&self) -> PathBuf {
        self.dir().join("icon.png")
    }
}

pub fn app_dir(pkg: &str) -> PathBuf {
    data_dir().join("apps").join(pkg)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub sdk_path: Option<PathBuf>,
    pub avd: Option<String>,
    /// Set after a snapshot save hung on this PC: the fast device then always
    /// cold-boots (`-no-snapshot`) so nothing can hang or roll back data.
    #[serde(default)]
    pub quickboot_disabled: bool,
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Atomic write: tmp + rename.
fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<(), String> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn load_library() -> Vec<LibApp> {
    let mut v: Vec<LibApp> = read_json(&data_dir().join("library.json"));
    v.retain(|a| !a.apks.is_empty() && a.base_apk().is_file());
    v
}

pub fn save_library(apps: &[LibApp]) -> Result<(), String> {
    write_json(&data_dir().join("library.json"), &apps.to_vec())
}

pub fn load_settings() -> Settings {
    read_json(&data_dir().join("settings.json"))
}

pub fn save_settings(s: &Settings) -> Result<(), String> {
    write_json(&data_dir().join("settings.json"), s)
}

/// Outcome of an import, sent back to the UI.
pub enum Imported {
    /// New app, already moved into the library.
    Added(LibApp),
    /// The package is already in the library: the UI decides, using the diff.
    Update { staging: PathBuf, app: LibApp, report: DiffReport, old_version: String },
}

fn staging_dir() -> Result<PathBuf, String> {
    let root = data_dir().join("staging");
    for n in 0..10_000u32 {
        let d = root.join(format!("{}-{n}", now()));
        if fs::create_dir_all(root.as_path()).is_ok() && fs::create_dir(&d).is_ok() {
            return Ok(d);
        }
    }
    Err("could not create a staging folder".into())
}

/// Does a split APK's manifest carry `split="..."`? (Base APKs don't.)
fn is_split(path: &Path) -> bool {
    let Ok(z) = ZipFile::open(path) else { return false };
    let Ok(m) = z.read("AndroidManifest.xml").and_then(|b| parse_axml(&b)) else { return false };
    m.attr_ns("split", None).is_some()
}

/// Config split ABI, e.g. `config.arm64_v8a.apk` -> `arm64-v8a`.
fn split_abi(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    for (k, abi) in [("x86_64", "x86_64"), ("arm64_v8a", "arm64-v8a"), ("armeabi_v7a", "armeabi-v7a"), ("x86", "x86"), ("armeabi", "armeabi")] {
        if n.contains(&format!("config.{k}.")) || n.ends_with(&format!("{k}.apk")) && n.contains("config") {
            return Some(abi);
        }
    }
    None
}

/// Copy or unpack `src` into a staging folder and parse it.
fn stage(src: &Path) -> Result<(PathBuf, ApkInfo, Vec<String>, Vec<Obb>), String> {
    let zip = ZipFile::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let staging = staging_dir()?;
    let fail = |e: String| {
        let _ = fs::remove_dir_all(&staging);
        e
    };

    if zip.has("AndroidManifest.xml") {
        let dest = staging.join("base.apk");
        fs::copy(src, &dest).map_err(|e| fail(format!("copy failed: {e}")))?;
        let info = parse_apk(&dest).map_err(|e| fail(e.to_string()))?;
        return Ok((staging, info, vec!["base.apk".into()], Vec::new()));
    }

    // Bundle (.xapk / .apks): unpack APKs and OBB files.
    let mut apks: Vec<String> = Vec::new();
    let mut obbs: Vec<Obb> = Vec::new();
    let names: Vec<String> = zip.names().map(str::to_string).collect();
    for (i, name) in names.iter().enumerate() {
        let lower = name.to_ascii_lowercase();
        let is_apk = lower.ends_with(".apk");
        let obb_rel = lower.starts_with("android/obb/") && lower.ends_with(".obb");
        if !is_apk && !obb_rel {
            continue;
        }
        if resolve_zip_entry(&staging, name).is_none() {
            continue; // zip-slip attempt
        }
        let flat = format!("{i:03}_{}", name.rsplit('/').next().unwrap_or("part").replace(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_' && c != '-', "_"));
        let data = zip.read(name).map_err(|e| fail(format!("{name}: {e}")))?;
        fs::write(staging.join(&flat), data).map_err(|e| fail(e.to_string()))?;
        if is_apk {
            apks.push(flat);
        } else {
            obbs.push(Obb { file: flat, device_path: format!("/sdcard/{name}") });
        }
    }
    if apks.is_empty() {
        return Err(fail(format!("{} is neither an APK nor an APK bundle (no AndroidManifest.xml or .apk inside)", src.display())));
    }
    let base_idx = apks
        .iter()
        .position(|f| !is_split(&staging.join(f)))
        .ok_or_else(|| fail("bundle has no base APK".into()))?;
    let base = apks.remove(base_idx);

    // Keep one ABI split (prefer what the x86_64 emulator runs natively).
    let abi_splits: Vec<(String, &str)> = apks.iter().filter_map(|f| split_abi(f).map(|a| (f.clone(), a))).collect();
    if !abi_splits.is_empty() {
        let keep = ["x86_64", "x86", "arm64-v8a", "armeabi-v7a", "armeabi"]
            .iter()
            .find_map(|want| abi_splits.iter().find(|(_, a)| a == want).map(|(f, _)| f.clone()));
        for (f, _) in &abi_splits {
            if Some(f) != keep.as_ref() {
                let _ = fs::remove_file(staging.join(f));
                apks.retain(|x| x != f);
            }
        }
    }
    let base_path = staging.join(&base);
    let mut info = parse_apk(&base_path).map_err(|e| fail(e.to_string()))?;
    // ABIs live in the config splits for bundles.
    for f in &apks {
        if let Some(a) = split_abi(f) {
            if !info.abis.iter().any(|x| x == a) {
                info.abis.push(a.to_string());
            }
        }
    }
    let mut all = vec![base];
    all.extend(apks);
    // OBB paths must belong to this package.
    obbs.retain(|o| o.device_path.contains(&format!("/obb/{}/", info.package)));
    Ok((staging, info, all, obbs))
}

fn save_icon(info: &ApkInfo, dir: &Path) -> bool {
    let rgba = info
        .icon
        .as_ref()
        .and_then(|i| image::load_from_memory(&i.data).ok())
        .or_else(|| image::load_from_memory(&apkstart::icon::draw_app_icon(128)).ok());
    match rgba {
        Some(img) => img.resize(128, 128, image::imageops::FilterType::Lanczos3).to_rgba8().save_with_format(dir.join("icon.png"), image::ImageFormat::Png).is_ok(),
        None => false,
    }
}

fn to_lib(info: &ApkInfo, apks: Vec<String>, obbs: Vec<Obb>, has_icon: bool, src: &Path, staging: &Path) -> LibApp {
    let size = apks.iter().chain(obbs.iter().map(|o| &o.file)).filter_map(|f| fs::metadata(staging.join(f)).ok()).map(|m| m.len()).sum();
    LibApp {
        package: info.package.clone(),
        label: info.label.clone(),
        version_name: info.version_name.clone(),
        version_code: info.version_code,
        min_sdk: info.min_sdk,
        target_sdk: info.target_sdk,
        abis: info.abis.clone(),
        permissions: info.permissions.iter().map(|p| p.name.clone()).collect(),
        launch_activity: info.launch_activity.clone(),
        signer: info.signing.primary_fingerprints().first().map(|s| s.to_string()),
        debug_signed: info.signing.certificates.iter().any(|c| c.is_debug()),
        apks,
        obbs,
        has_icon,
        size_bytes: size,
        source_name: src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        imported_at: now(),
        last_played: None,
        installed_version: None,
    }
}

/// Import a file. `existing` is the library copy of the same package (if any),
/// used to run the upgrade diff before anything is replaced.
pub fn import(src: &Path, existing: &dyn Fn(&str) -> Option<LibApp>, runtime_api: i32) -> Result<Imported, String> {
    let (staging, info, apks, obbs) = stage(src)?;
    let has_icon = save_icon(&info, &staging);
    let mut app = to_lib(&info, apks, obbs, has_icon, src, &staging);

    if let Some(old) = existing(&info.package) {
        let old_info = parse_apk(old.base_apk()).map_err(|e| e.to_string())?;
        let report = diff(&old_info, &info, DiffOptions { runtime_api });
        app.installed_version = old.installed_version;
        app.last_played = old.last_played;
        return Ok(Imported::Update { staging, app, report, old_version: format!("{} ({})", old.version_name, old.version_code) });
    }
    commit(&staging, &app)?;
    Ok(Imported::Added(app))
}

/// Move a staged import into `apps\<package>`, replacing any previous copy.
pub fn commit(staging: &Path, app: &LibApp) -> Result<(), String> {
    let dest = app.dir();
    if dest.exists() {
        fs::remove_dir_all(&dest).map_err(|e| format!("could not replace {}: {e}", dest.display()))?;
    }
    fs::create_dir_all(dest.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    fs::rename(staging, &dest).map_err(|e| format!("could not move import into the library: {e}"))
}

pub fn discard(staging: &Path) {
    let _ = fs::remove_dir_all(staging);
}

pub fn remove(app: &LibApp) -> Result<(), String> {
    fs::remove_dir_all(app.dir()).map_err(|e| e.to_string())
}

/// API level of an AVD, from its config (`image.sysdir.1=system-images\android-36\...`).
pub fn avd_api(avd: &str) -> Option<i32> {
    let home = crate::avd::avd_home();
    let cfg = fs::read_to_string(home.join(format!("{avd}.avd")).join("config.ini")).ok()?;
    let line = cfg.lines().find(|l| l.starts_with("image.sysdir.1"))?;
    let i = line.find("android-")? + "android-".len();
    let digits: String = line[i..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_split_names() {
        assert_eq!(split_abi("003_config.arm64_v8a.apk"), Some("arm64-v8a"));
        assert_eq!(split_abi("split_config.x86_64.apk"), Some("x86_64"));
        assert_eq!(split_abi("config.xxhdpi.apk"), None);
        assert_eq!(split_abi("config.en.apk"), None);
    }
}
