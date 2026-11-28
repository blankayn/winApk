//! The Android runtime: the Android SDK emulator, driven through adb.
//!
//! Same model as ApkStart: the emulator boots once and stays up; "play"
//! just means install-if-needed, then `am start` the launcher activity.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Hide the console window that adb/emulator would otherwise flash up.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

/// Candidate SDK folders: explicit setting, env vars, Android Studio default.
pub fn find_sdk(explicit: Option<&Path>) -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        c.push(p.to_path_buf());
    }
    for v in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(p) = std::env::var_os(v) {
            c.push(PathBuf::from(p));
        }
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        c.push(PathBuf::from(l).join("Android").join("Sdk"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        c.push(PathBuf::from(&h).join("Android").join("Sdk"));
        c.push(PathBuf::from(h).join("Library/Android/sdk"));
    }
    c.into_iter().find(|p| p.join("platform-tools").join(exe("adb")).is_file())
}

#[derive(Debug, Clone)]
pub struct Sdk {
    pub root: PathBuf,
}

impl Sdk {
    pub fn adb(&self) -> PathBuf {
        self.root.join("platform-tools").join(exe("adb"))
    }

    pub fn emulator(&self) -> PathBuf {
        self.root.join("emulator").join(exe("emulator"))
    }

    pub fn has_emulator(&self) -> bool {
        self.emulator().is_file()
    }

    fn cmd(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        c.stdin(Stdio::null());
        #[cfg(windows)]
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }

    fn run(&self, program: &Path, args: &[&str], what: &str) -> Result<Output, String> {
        self.cmd(program).args(args).output().map_err(|e| format!("{what}: could not run {}: {e}", program.display()))
    }

    /// `adb <args>`; Ok(stdout) on exit 0, Err(stdout+stderr) otherwise.
    pub fn adb_out(&self, serial: Option<&str>, args: &[&str]) -> Result<String, String> {
        let mut full: Vec<&str> = Vec::new();
        if let Some(s) = serial {
            full.extend(["-s", s]);
        }
        full.extend_from_slice(args);
        let o = self.run(&self.adb(), &full, "adb")?;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if o.status.success() {
            Ok(out)
        } else {
            Err(format!("{}{}", out, String::from_utf8_lossy(&o.stderr)).trim().to_string())
        }
    }

    pub fn list_avds(&self) -> Vec<String> {
        if !self.has_emulator() {
            return Vec::new();
        }
        match self.run(&self.emulator(), &["-list-avds"], "emulator") {
            Ok(o) => String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("INFO") && !l.starts_with("WARNING") && !l.contains(' '))
                .map(str::to_string)
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// First emulator/device in state `device`.
    pub fn online_device(&self) -> Option<String> {
        let out = self.adb_out(None, &["devices"]).ok()?;
        let devices: Vec<&str> = out
            .lines()
            .skip(1)
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let (s, st) = (it.next()?, it.next()?);
                (st == "device").then_some(s)
            })
            .collect();
        devices.iter().find(|s| s.starts_with("emulator-")).or(devices.first()).map(|s| s.to_string())
    }

    pub fn boot_completed(&self, serial: &str) -> bool {
        self.adb_out(Some(serial), &["shell", "getprop", "sys.boot_completed"]).map(|s| s.trim() == "1").unwrap_or(false)
    }

    /// Start the emulator detached (it keeps running after the player exits).
    pub fn start_emulator(&self, avd: &str, extra: &[&str], log: &Path) -> Result<(), String> {
        if !self.has_emulator() {
            return Err("the Android SDK has no emulator installed (install \"Android Emulator\" in Android Studio's SDK Manager)".into());
        }
        let logf = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
        let logf2 = logf.try_clone().map_err(|e| e.to_string())?;
        let mut c = Command::new(self.emulator());
        c.args(["-avd", avd, "-netdelay", "none", "-netspeed", "full", "-no-boot-anim"])
            .args(extra)
            .current_dir(self.root.join("emulator"))
            .stdin(Stdio::null())
            .stdout(logf)
            .stderr(logf2);
        #[cfg(windows)]
        c.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        c.spawn().map(|_| ()).map_err(|e| format!("could not start the emulator: {e}"))
    }

    /// Wait until a device is online and Android has finished booting.
    pub fn wait_boot(&self, timeout: Duration, mut tick: impl FnMut(&str)) -> Result<String, String> {
        let start = Instant::now();
        let mut said_online = false;
        loop {
            if start.elapsed() > timeout {
                return Err(format!("Android did not finish booting within {} s", timeout.as_secs()));
            }
            if let Some(s) = self.online_device() {
                if !said_online {
                    tick(&format!("{s} is online, waiting for Android to finish booting..."));
                    said_online = true;
                }
                if self.boot_completed(&s) {
                    return Ok(s);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// Installed versionCode of `pkg`, if installed.
    pub fn installed_version(&self, serial: &str, pkg: &str) -> Option<i64> {
        let out = self.adb_out(Some(serial), &["shell", "pm", "list", "packages", "--show-versioncode", pkg]).ok()?;
        out.lines().find_map(|l| {
            let rest = l.trim().strip_prefix("package:")?;
            let (name, vc) = rest.split_once(" versionCode:")?;
            (name == pkg).then(|| vc.trim().parse().ok()).flatten()
        })
    }

    /// `adb install -r -g -t` (or `install-multiple` for split APKs).
    /// Errors carry the `INSTALL_FAILED_*` code when adb reports one.
    pub fn install(&self, serial: &str, apks: &[PathBuf]) -> Result<(), String> {
        let paths: Vec<String> = apks.iter().map(|p| p.display().to_string()).collect();
        let mut args: Vec<&str> = vec![if apks.len() > 1 { "install-multiple" } else { "install" }, "-r", "-g", "-t"];
        args.extend(paths.iter().map(String::as_str));
        match self.adb_out(Some(serial), &args) {
            Ok(out) if !out.contains("Failure") => Ok(()),
            Ok(out) | Err(out) => Err(install_failure(&out)),
        }
    }

    pub fn uninstall(&self, serial: &str, pkg: &str) -> Result<(), String> {
        let out = self.adb_out(Some(serial), &["uninstall", pkg])?;
        if out.contains("Success") { Ok(()) } else { Err(out.trim().to_string()) }
    }

    pub fn push(&self, serial: &str, local: &Path, remote: &str) -> Result<(), String> {
        if let Some((dir, _)) = remote.rsplit_once('/') {
            let _ = self.adb_out(Some(serial), &["shell", "mkdir", "-p", dir]);
        }
        self.adb_out(Some(serial), &["push", &local.display().to_string(), remote]).map(|_| ())
    }

    /// Launch the app's launcher activity, resolved by the system (handles aliases).
    pub fn launch(&self, serial: &str, pkg: &str, hint: Option<&str>) -> Result<String, String> {
        let resolved = self
            .adb_out(Some(serial), &["shell", "cmd", "package", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.LAUNCHER", pkg])
            .ok()
            .and_then(|o| o.lines().rev().map(str::trim).find(|l| l.contains('/')).map(str::to_string));
        let component = resolved.or_else(|| hint.map(|a| format!("{pkg}/{a}")));
        if let Some(c) = &component {
            let out = self.adb_out(Some(serial), &["shell", "am", "start", "-n", c])?;
            if !out.contains("Error") {
                return Ok(c.clone());
            }
        }
        // Last resort: let monkey fire the LAUNCHER intent.
        let out = self.adb_out(Some(serial), &["shell", "monkey", "-p", pkg, "-c", "android.intent.category.LAUNCHER", "1"])?;
        if out.contains("No activities found") {
            return Err(format!("{pkg} has no launchable activity"));
        }
        Ok(format!("{pkg} (via monkey)"))
    }

    pub fn force_stop(&self, serial: &str, pkg: &str) -> Result<(), String> {
        self.adb_out(Some(serial), &["shell", "am", "force-stop", pkg]).map(|_| ())
    }

    /// Name of the AVD running as `serial` (emulator console `avd name`).
    pub fn running_avd(&self, serial: &str) -> Option<String> {
        let out = self.adb_out(Some(serial), &["emu", "avd", "name"]).ok()?;
        out.lines().map(str::trim).find(|l| !l.is_empty() && *l != "OK").map(str::to_string)
    }

    /// Save the quick-boot snapshot so the next start resumes instead of booting.
    /// Bounded by `timeout`: with some host GPU drivers the emulator hangs while
    /// writing GPU textures, and a Stop button must never hang with it.
    pub fn save_quickboot(&self, serial: &str, timeout: Duration) -> Result<(), String> {
        let mut child = self
            .cmd(&self.adb())
            .args(["-s", serial, "emu", "avd", "snapshot", "save", "default_boot"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("adb: {e}"))?;
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let o = child.wait_with_output().map_err(|e| e.to_string())?;
                    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
                    return if out.contains("KO") || !o.status.success() { Err(out.trim().to_string()) } else { Ok(()) };
                }
                Ok(None) if start.elapsed() > timeout => {
                    let _ = child.kill();
                    return Err(format!("timed out after {} s", timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(250)),
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Number of emulators adb can see (online or not).
    pub fn emulator_count(&self) -> usize {
        self.adb_out(None, &["devices"]).map(|o| o.lines().filter(|l| l.starts_with("emulator-")).count()).unwrap_or(0)
    }

    /// Force-close the emulator engine. Only used when it hung; the caller
    /// checks that it is the only emulator running.
    pub fn force_kill_qemu(&self) -> Result<(), String> {
        let mut c = self.cmd(Path::new("taskkill"));
        c.args(["/F", "/IM", "qemu-system-x86_64.exe", "/IM", "qemu-system-x86_64-headless.exe"]);
        c.output().map(|_| ()).map_err(|e| format!("taskkill: {e}"))
    }

    pub fn kill_emulator(&self, serial: &str) -> Result<(), String> {
        self.adb_out(Some(serial), &["emu", "kill"]).map(|_| ())
    }
}

/// Pull `INSTALL_FAILED_XYZ` out of adb's output and explain the common ones.
pub fn install_failure(out: &str) -> String {
    let code = out
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|w| w.starts_with("INSTALL_") || w.starts_with("INSTALL_PARSE_FAILED"))
        .unwrap_or("");
    let hint = match code {
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE" => "the installed copy is signed with a different key. Use \"Reinstall clean\" (this erases the app's data).",
        "INSTALL_FAILED_VERSION_DOWNGRADE" => "a newer version is installed. Use \"Reinstall clean\" (this erases the app's data).",
        "INSTALL_FAILED_OLDER_SDK" => "the app needs a newer Android version than this emulator.",
        "INSTALL_FAILED_NO_MATCHING_ABIS" => "the app's native code doesn't run on this emulator's CPU (no ARM translation in this system image).",
        "INSTALL_FAILED_DEPRECATED_SDK_VERSION" => "the app targets a very old Android version that Android 14+ refuses to install.",
        "INSTALL_FAILED_INSUFFICIENT_STORAGE" => "the emulator is out of storage. Wipe data or enlarge the AVD's internal storage.",
        "INSTALL_FAILED_MISSING_SPLIT" => "the app is a split bundle and some parts are missing. Import the full .xapk/.apks.",
        _ => "",
    };
    let first = out.lines().find(|l| l.contains("Failure") || l.contains("INSTALL_")).unwrap_or(out).trim();
    if hint.is_empty() { format!("install failed: {first}") } else { format!("install failed ({code}): {hint}") }
}

pub fn needs_clean_reinstall(err: &str) -> bool {
    err.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") || err.contains("INSTALL_FAILED_VERSION_DOWNGRADE")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_codes() {
        let e = install_failure("Performing Streamed Install\nadb: failed to install x.apk: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package com.x signatures do not match]");
        assert!(e.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") && e.contains("Reinstall clean"));
        assert!(needs_clean_reinstall(&e));
        let e = install_failure("Failure [INSTALL_FAILED_WEIRD]");
        assert!(e.starts_with("install failed: Failure"));
        assert!(!needs_clean_reinstall(&e));
    }
}
