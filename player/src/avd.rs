//! Our own Android Virtual Device, built in Rust (no Android Studio / avdmanager).
//!
//! ## The AVD format (reverse-engineered)
//!
//! An AVD is **configuration, not an emulator**. Google's emulator (QEMU +
//! WHPX) runs it; the AVD only says which system image to boot and what
//! virtual hardware to present. On disk it is:
//!
//! ```text
//! <avd home>\<Name>.ini              avd.ini.encoding, path, path.rel, target
//! <avd home>\<Name>.avd\config.ini   hardware + image keys (below)
//! ```
//!
//! `<avd home>` is `ANDROID_AVD_HOME`, else `ANDROID_USER_HOME\avd`, else
//! `%USERPROFILE%\.android\avd`. Every `hw.*`/`disk.*` key that config.ini
//! leaves out is filled from `emulator\lib\hardware-properties.ini`, and the
//! emulator writes the fully resolved set to `hardware-qemu.ini` at boot.
//! Kernel, ramdisk, system and vendor paths are derived from
//! `image.sysdir.1` (relative to the SDK root). The data partition
//! (`userdata-qemu.img` + qcow2 overlay), cache and encryption-key images are
//! created on first boot, so a brand-new AVD folder needs only config.ini.
//!
//! ## What makes it fast
//!
//! Measured on a 4-core laptop i7 with Intel UHD + MX250: with `hw.gpu.mode=auto`
//! the emulator rejected the Intel Vulkan driver and fell back to SwiftShader
//! (CPU rendering) at 1080x2400. The profile below renders on the GPU
//! (`host`), draws ~2.3x fewer pixels, gives Android 16 the RAM it needs,
//! and keeps a quick-boot snapshot so later starts take seconds, not minutes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Name of the AVD the player creates and manages.
pub const PLAYER_AVD: &str = "ApkStartPlayer";

/// Extra emulator flags for the player's AVD. Guest Vulkan is disabled so
/// games use OpenGL ES on the host GPU instead of lavapipe (CPU Vulkan) on
/// machines whose Vulkan driver the emulator rejects.
pub const PLAYER_AVD_FLAGS: &[&str] = &["-gpu", "host", "-feature", "-Vulkan"];

pub fn avd_home() -> PathBuf {
    if let Some(p) = std::env::var_os("ANDROID_AVD_HOME") {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os("ANDROID_USER_HOME") {
        return PathBuf::from(p).join("avd");
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    home.join(".android").join("avd")
}

/// Parse a `key=value` ini (both `k=v` and `k = v` forms appear in the SDK).
pub fn read_ini(path: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with('[') {
                return None;
            }
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemImage {
    pub dir: PathBuf,
    /// Relative to the SDK root with a trailing separator, as `image.sysdir.1` wants it.
    pub sysdir_rel: String,
    pub platform: String,
    pub api: i32,
    pub tag_id: String,
    pub tag_display: String,
    pub abi: String,
}

impl SystemImage {
    pub fn play_store(&self) -> bool {
        self.tag_id.contains("playstore")
    }
    /// Preview/beta images and 16 KB-page images are slower and less compatible.
    pub fn experimental(&self) -> bool {
        let p = self.sysdir_rel.to_ascii_lowercase();
        p.contains("beta") || p.contains("ps16k") || p.contains("preview") || self.platform.contains('.')
    }
    pub fn describe(&self) -> String {
        format!("Android API {} {} ({})", self.api, self.tag_display, self.abi)
    }
}

/// Every installed system image: `system-images\<platform>\<tag>\<abi>\source.properties`.
pub fn system_images(sdk: &Path) -> Vec<SystemImage> {
    let mut out = Vec::new();
    let root = sdk.join("system-images");
    let Ok(platforms) = fs::read_dir(&root) else { return out };
    for p in platforms.flatten() {
        let Ok(tags) = fs::read_dir(p.path()) else { continue };
        for t in tags.flatten() {
            let Ok(abis) = fs::read_dir(t.path()) else { continue };
            for a in abis.flatten() {
                let dir = a.path();
                let props = read_ini(&dir.join("source.properties"));
                if props.is_empty() || !dir.join("system.img").is_file() {
                    continue;
                }
                let platform = p.file_name().to_string_lossy().into_owned();
                let tag = t.file_name().to_string_lossy().into_owned();
                let abi = a.file_name().to_string_lossy().into_owned();
                let api = props
                    .get("AndroidVersion.ApiLevel")
                    .and_then(|v| v.parse().ok())
                    .or_else(|| platform.trim_start_matches("android-").split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
                    .unwrap_or(0);
                out.push(SystemImage {
                    sysdir_rel: format!("system-images\\{platform}\\{tag}\\{abi}\\"),
                    tag_id: props.get("SystemImage.TagId").cloned().unwrap_or_else(|| tag.clone()),
                    tag_display: props.get("SystemImage.TagDisplay").cloned().unwrap_or(tag),
                    abi: props.get("SystemImage.Abi").cloned().unwrap_or(abi),
                    platform,
                    api,
                    dir,
                });
            }
        }
    }
    out
}

/// Best image for playing apps on an x86_64 PC: x86_64, stable, Google APIs,
/// API 30+ (has ARM translation), nearest to API 34.
pub fn pick_image(images: &[SystemImage]) -> Option<SystemImage> {
    images
        .iter()
        .filter(|i| i.abi == "x86_64" || i.abi == "x86")
        .max_by_key(|i| {
            let mut s: i64 = 0;
            if !i.experimental() {
                s += 10_000;
            }
            if i.api >= 30 {
                s += 5_000;
            }
            if i.abi == "x86_64" {
                s += 1_000;
            }
            if i.tag_id.contains("google_apis") {
                s += 100;
            }
            s - (i.api - 34).abs() as i64 * 10
        })
        .cloned()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub width: u32,
    pub height: u32,
    pub density: u32,
    pub ram_mb: u32,
    pub cores: u32,
    pub gpu_mode: &'static str,
    pub data_bytes: u64,
}

/// Sized from the host: never more than half the threads or a quarter of the RAM.
pub fn performance_profile(host_threads: usize, host_ram_mb: u64, api: i32) -> Profile {
    let cores = (host_threads / 2).clamp(2, 4) as u32;
    let mut ram_mb = match host_ram_mb {
        r if r >= 12 * 1024 => 4096,
        r if r >= 8 * 1024 => 3072,
        _ => 2048,
    };
    if api >= 34 {
        ram_mb = ram_mb.max(2560); // the emulator raises it to this anyway
    }
    Profile { width: 720, height: 1600, density: 320, ram_mb, cores, gpu_mode: "host", data_bytes: 8 * 1024 * 1024 * 1024 }
}

/// Host RAM in MB (Windows: GlobalMemoryStatusEx; elsewhere a safe guess).
pub fn host_ram_mb() -> u64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            length: u32,
            memory_load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page_file: u64,
            avail_page_file: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
        }
        let mut m = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: m is a correctly sized, initialised MEMORYSTATUSEX with dwLength set.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            return m.total_phys / (1024 * 1024);
        }
    }
    8 * 1024
}

/// The config.ini for `name` on `image` with `p`. Keys and value formats
/// mirror what Android Studio writes, so Device Manager can open it too.
pub fn config_ini(name: &str, image: &SystemImage, p: &Profile) -> String {
    let yn = |b: bool| if b { "yes" } else { "no" };
    let mut kv: Vec<(&str, String)> = vec![
        ("AvdId", name.into()),
        ("PlayStore.enabled", (image.play_store()).to_string()),
        ("abi.type", image.abi.clone()),
        ("avd.ini.displayname", "ApkStart Player (fast)".into()),
        ("avd.ini.encoding", "UTF-8".into()),
        ("disk.dataPartition.size", p.data_bytes.to_string()),
        // Quick boot: restore the snapshot saved on exit instead of booting cold.
        ("fastboot.forceColdBoot", "no".into()),
        ("fastboot.forceFastBoot", "yes".into()),
        ("hw.accelerometer", "yes".into()),
        ("hw.audioInput", yn(false).into()),
        ("hw.audioOutput", yn(true).into()),
        ("hw.battery", "yes".into()),
        // No virtual cameras: "virtualscene" renders a whole 3D room.
        ("hw.camera.back", "none".into()),
        ("hw.camera.front", "none".into()),
        ("hw.cpu.arch", if image.abi == "x86" { "x86".into() } else { "x86_64".into() }),
        ("hw.cpu.ncore", p.cores.to_string()),
        ("hw.dPad", "no".into()),
        ("hw.gps", "yes".into()),
        ("hw.gpu.enabled", "yes".into()),
        ("hw.gpu.mode", p.gpu_mode.into()),
        ("hw.gyroscope", "yes".into()),
        ("hw.initialOrientation", "portrait".into()),
        ("hw.keyboard", "yes".into()),
        ("hw.lcd.density", p.density.to_string()),
        ("hw.lcd.height", p.height.to_string()),
        ("hw.lcd.width", p.width.to_string()),
        ("hw.mainKeys", "no".into()),
        ("hw.ramSize", p.ram_mb.to_string()),
        ("hw.sdCard", "no".into()),
        ("hw.sensors.orientation", "yes".into()),
        ("hw.sensors.proximity", "yes".into()),
        ("hw.trackBall", "no".into()),
        ("image.sysdir.1", image.sysdir_rel.clone()),
        ("runtime.network.latency", "none".into()),
        ("runtime.network.speed", "full".into()),
        ("showDeviceFrame", "no".into()),
        ("tag.display", image.tag_display.clone()),
        ("tag.id", image.tag_id.clone()),
        ("tag.ids", image.tag_id.clone()),
        ("target", image.platform.clone()),
    ];
    kv.sort_by(|a, b| a.0.cmp(b.0));
    kv.into_iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// Create (or, with `replace`, rebuild) the AVD. Returns the image used.
pub fn create(sdk: &Path, name: &str, replace: bool) -> Result<(SystemImage, Profile), String> {
    let images = system_images(sdk);
    let image = pick_image(&images).ok_or_else(|| {
        "no x86/x86_64 Android system image is installed. In Android Studio open SDK Manager -> SDK Platforms, tick \
         \"Show Package Details\" and install a \"Google APIs Intel x86_64 Atom System Image\" (API 33 or 34 recommended)."
            .to_string()
    })?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let profile = performance_profile(threads, host_ram_mb(), image.api);

    let home = avd_home();
    let dir = home.join(format!("{name}.avd"));
    let ini = home.join(format!("{name}.ini"));
    if dir.exists() || ini.exists() {
        if !replace {
            return Err(format!("an AVD named {name} already exists"));
        }
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("could not remove the old {name}: {e} (is it running?)"))?;
        }
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::write(dir.join("config.ini"), config_ini(name, &image, &profile)).map_err(|e| e.to_string())?;
    let top = format!(
        "avd.ini.encoding=UTF-8\npath={}\npath.rel=avd\\{name}.avd\ntarget={}\n",
        dir.display(),
        image.platform
    );
    fs::write(&ini, top).map_err(|e| e.to_string())?;
    Ok((image, profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(rel: &str, api: i32, tag: &str, abi: &str) -> SystemImage {
        SystemImage {
            dir: PathBuf::from(rel),
            sysdir_rel: rel.into(),
            platform: rel.split('\\').nth(1).unwrap_or("").into(),
            api,
            tag_id: tag.into(),
            tag_display: tag.into(),
            abi: abi.into(),
        }
    }

    #[test]
    fn picks_stable_x86_64_near_34() {
        let imgs = vec![
            img("system-images\\android-37.2-beta3\\google_apis_ps16k\\x86_64\\", 37, "google_apis_ps16k", "x86_64"),
            img("system-images\\android-36\\google_apis\\x86_64\\", 36, "google_apis", "x86_64"),
            img("system-images\\android-34\\google_apis\\arm64-v8a\\", 34, "google_apis", "arm64-v8a"),
        ];
        assert_eq!(pick_image(&imgs).unwrap().api, 36);
        let mut more = imgs.clone();
        more.push(img("system-images\\android-34\\google_apis\\x86_64\\", 34, "google_apis", "x86_64"));
        assert_eq!(pick_image(&more).unwrap().api, 34);
        assert!(pick_image(&imgs[2..]).is_none(), "ARM images can't run on WHPX");
    }

    #[test]
    fn profile_scales_with_host() {
        let p = performance_profile(8, 16 * 1024, 36);
        assert_eq!((p.cores, p.ram_mb, p.gpu_mode), (4, 4096, "host"));
        let p = performance_profile(4, 8 * 1024, 30);
        assert_eq!((p.cores, p.ram_mb), (2, 3072));
        let p = performance_profile(2, 4 * 1024, 36);
        assert_eq!((p.cores, p.ram_mb), (2, 2560));
    }

    #[test]
    fn config_has_the_keys_the_emulator_needs() {
        let i = img("system-images\\android-36\\google_apis\\x86_64\\", 36, "google_apis", "x86_64");
        let c = config_ini("ApkStartPlayer", &i, &performance_profile(8, 16384, 36));
        for k in ["image.sysdir.1=system-images\\android-36\\google_apis\\x86_64\\", "hw.gpu.mode=host", "hw.lcd.width=720", "fastboot.forceColdBoot=no", "target=android-36", "abi.type=x86_64", "hw.camera.back=none"] {
            assert!(c.contains(k), "missing {k}");
        }
        let lines: Vec<&str> = c.lines().collect();
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted);
    }
}
