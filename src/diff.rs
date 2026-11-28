//! **New feature: APK upgrade diff.**
//!
//! `apkstart diff old.apk new.apk` answers "what happens if I install this
//! update in ApkStart?" before anything touches the emulator. ApkStart
//! installs with `adb install -r -g -t`, so:
//!
//! * a **signature change** fails with `INSTALL_FAILED_UPDATE_INCOMPATIBLE`,
//!   and the only fix (uninstall) wipes the app's data;
//! * a **lower versionCode** fails with `INSTALL_FAILED_VERSION_DOWNGRADE`;
//! * `-g` **auto-grants every runtime permission**, so newly requested
//!   dangerous permissions are never shown to the user;
//! * the bundled runtime is an **x86_64 API 34** image: ARM-only native code
//!   needs the native bridge, a `minSdk` above the runtime API can't install,
//!   and Android 14 blocks `targetSdk < 23`;
//! * the desktop shortcut depends on a **launcher activity**, and the
//!   emulator panel is chosen from the app's **orientation**.
//!
//! The result is a list of findings, each a blocker, warning or info, plus
//! an overall verdict.

use std::collections::BTreeSet;

use crate::apk::{ApkInfo, Component};
use crate::permissions::{classify, Risk};

/// API level of ApkStart's bundled runtime (Android 14 x86_64 system image).
pub const DEFAULT_RUNTIME_API: i32 = 34;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Blocker,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Blocker => "blocker",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Safe to install as an update.
    Ok,
    /// Will install, but something deserves a look.
    Review,
    /// `adb install -r` will fail, or it isn't an update of the same app.
    Blocked,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Review => "review",
            Verdict::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl SetDiff {
    fn of<'a>(old: impl IntoIterator<Item = &'a str>, new: impl IntoIterator<Item = &'a str>) -> Self {
        let o: BTreeSet<&str> = old.into_iter().collect();
        let n: BTreeSet<&str> = new.into_iter().collect();
        SetDiff {
            added: n.difference(&o).map(|s| s.to_string()).collect(),
            removed: o.difference(&n).map(|s| s.to_string()).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct DiffReport {
    pub runtime_api: i32,
    pub verdict: Verdict,
    pub findings: Vec<Finding>,
    pub permissions: SetDiff,
    pub components: SetDiff,
    pub features: SetDiff,
    pub abis: SetDiff,
    pub native_libs: SetDiff,
}

#[derive(Debug, Clone, Copy)]
pub struct DiffOptions {
    pub runtime_api: i32,
}

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions { runtime_api: DEFAULT_RUNTIME_API }
    }
}

/// How the app's native code runs on an x86/x86_64 runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSupport {
    /// No native libraries: pure Java/Kotlin, runs anywhere.
    None,
    /// Ships x86/x86_64 libraries: runs natively.
    X86,
    /// ARM-only: needs the ARM-to-x86 native bridge (slower, not in every image).
    ArmOnly,
    /// Only ABIs we don't recognise (mips, riscv64...).
    Other,
}

pub fn native_support(abis: &[String]) -> NativeSupport {
    if abis.is_empty() {
        NativeSupport::None
    } else if abis.iter().any(|a| a == "x86_64" || a == "x86") {
        NativeSupport::X86
    } else if abis.iter().any(|a| a.starts_with("arm")) {
        NativeSupport::ArmOnly
    } else {
        NativeSupport::Other
    }
}

fn component_key(c: &Component) -> String {
    format!("{} {}", c.kind.as_str(), c.name)
}

pub fn diff(old: &ApkInfo, new: &ApkInfo, opt: DiffOptions) -> DiffReport {
    let mut f: Vec<Finding> = Vec::new();
    let mut push = |severity, code, message: String| f.push(Finding { severity, code, message });
    use Severity::*;

    // ---- identity ----
    if old.package != new.package {
        push(Blocker, "PACKAGE_MISMATCH", format!(
            "different package ({} -> {}): this is not an update; it would install as a second, separate app",
            old.package, new.package
        ));
    }

    // ---- version ----
    match new.version_code.cmp(&old.version_code) {
        std::cmp::Ordering::Less => push(Blocker, "VERSION_DOWNGRADE", format!(
            "versionCode goes down ({} -> {}): `adb install -r` fails with INSTALL_FAILED_VERSION_DOWNGRADE",
            old.version_code, new.version_code
        )),
        std::cmp::Ordering::Equal => push(Info, "SAME_VERSION", format!(
            "same versionCode {} (reinstall; versionName {} -> {})", old.version_code, old.version_name, new.version_name
        )),
        std::cmp::Ordering::Greater => push(Info, "VERSION_UP", format!(
            "version {} ({}) -> {} ({})", old.version_name, old.version_code, new.version_name, new.version_code
        )),
    }

    // ---- signing ----
    let (os, ns) = (&old.signing, &new.signing);
    if !ns.is_signed() {
        push(Blocker, "UNSIGNED", "new APK carries no signing certificate; Android refuses to install it".into());
    } else if os.is_signed() {
        let o: BTreeSet<&str> = os.primary_fingerprints().into_iter().collect();
        let n: BTreeSet<&str> = ns.primary_fingerprints().into_iter().collect();
        let all_old: BTreeSet<&str> = os.certificates.iter().map(|c| c.sha256.as_str()).collect();
        if o != n && o.is_disjoint(&n) && all_old.is_disjoint(&n) {
            let rotation = if ns.schemes.iter().any(|s| s.starts_with("v3")) {
                " (unless it is a v3 key rotation of the old key, which this tool doesn't verify)"
            } else {
                ""
            };
            push(Blocker, "SIGNATURE_MISMATCH", format!(
                "signing certificate changed{rotation}: install fails with INSTALL_FAILED_UPDATE_INCOMPATIBLE; \
                 uninstalling first would erase the app's data. old {} / new {}",
                short_fps(&o), short_fps(&n)
            ));
        } else if o != n {
            push(Warning, "SIGNERS_CHANGED", format!("signer set changed: old {} / new {}", short_fps(&o), short_fps(&n)));
        }
    }
    if ns.certificates.iter().any(|c| c.is_debug()) && !os.certificates.iter().any(|c| c.is_debug()) {
        push(Warning, "DEBUG_SIGNED", "new APK is signed with the Android debug key (CN=Android Debug)".into());
    }

    // ---- platform compatibility with the runtime ----
    if new.min_sdk > opt.runtime_api {
        push(Blocker, "MIN_SDK_TOO_HIGH", format!(
            "minSdk {} is above the runtime's API {}: INSTALL_FAILED_OLDER_SDK", new.min_sdk, opt.runtime_api
        ));
    } else if new.min_sdk > old.min_sdk {
        push(Info, "MIN_SDK_UP", format!("minSdk {} -> {}", old.min_sdk, new.min_sdk));
    }
    if opt.runtime_api >= 34 && new.target_sdk > 0 && new.target_sdk < 23 {
        push(Blocker, "TARGET_SDK_DEPRECATED", format!(
            "targetSdk {} < 23: Android 14+ blocks it with INSTALL_FAILED_DEPRECATED_SDK_VERSION", new.target_sdk
        ));
    }
    if new.target_sdk != old.target_sdk {
        let sev = if new.target_sdk < old.target_sdk { Warning } else { Info };
        push(sev, "TARGET_SDK_CHANGED", format!("targetSdk {} -> {}", old.target_sdk, new.target_sdk));
    }

    // ---- native code on the x86_64 runtime ----
    let (on, nn) = (native_support(&old.abis), native_support(&new.abis));
    match (on, nn) {
        (o, NativeSupport::ArmOnly) if o != NativeSupport::ArmOnly => push(Warning, "ARM_ONLY", format!(
            "new APK's native code is ARM-only ({}): on the x86_64 runtime it runs through the native bridge (slower, \
             and it won't start at all on images without one)", new.abis.join(", ")
        )),
        (NativeSupport::ArmOnly, NativeSupport::X86) => push(Info, "X86_NATIVE", "new APK ships x86 native code: no more ARM translation".into()),
        (_, NativeSupport::Other) => push(Warning, "UNKNOWN_ABI", format!("no x86 or ARM libraries ({}): may not run", new.abis.join(", "))),
        _ => {}
    }
    let abis = SetDiff::of(old.abis.iter().map(String::as_str), new.abis.iter().map(String::as_str));
    if !abis.is_empty() {
        push(Info, "ABIS_CHANGED", format!("ABIs: {}", fmt_set(&abis)));
    }
    let libs_old: Vec<String> = old.native_libs.iter().flat_map(|(a, v)| v.iter().map(move |l| format!("{a}/{l}"))).collect();
    let libs_new: Vec<String> = new.native_libs.iter().flat_map(|(a, v)| v.iter().map(move |l| format!("{a}/{l}"))).collect();
    let native_libs = SetDiff::of(libs_old.iter().map(String::as_str), libs_new.iter().map(String::as_str));

    // ---- permissions (auto-granted by `adb install -g`) ----
    let permissions = SetDiff::of(old.permissions.iter().map(|p| p.name.as_str()), new.permissions.iter().map(|p| p.name.as_str()));
    for p in &permissions.added {
        let (risk, group) = classify(p);
        match risk {
            Risk::Dangerous => push(Warning, "NEW_DANGEROUS_PERMISSION", format!(
                "{p} ({group}): runtime permission that ApkStart's `adb install -g` grants without asking"
            )),
            Risk::Special => push(Warning, "NEW_SPECIAL_PERMISSION", format!("{p} ({group})")),
            Risk::Normal => {}
        }
    }
    let normal_added = permissions.added.iter().filter(|p| classify(p).0 == Risk::Normal).count();
    if normal_added > 0 {
        push(Info, "NEW_PERMISSIONS", format!("{normal_added} normal/custom permission(s) added"));
    }
    if !permissions.removed.is_empty() {
        push(Info, "PERMISSIONS_REMOVED", format!("{} permission(s) removed", permissions.removed.len()));
    }

    // ---- components ----
    let components = SetDiff::of(
        old.components.iter().map(component_key).collect::<Vec<_>>().iter().map(String::as_str),
        new.components.iter().map(component_key).collect::<Vec<_>>().iter().map(String::as_str),
    );
    for c in &new.components {
        let was_exported = old.components.iter().any(|o| o.kind == c.kind && o.name == c.name && o.exported);
        if c.exported && !was_exported && c.permission.is_none() && Some(&c.name) != new.launch_activity.as_ref() {
            push(Warning, "NEW_EXPORTED_COMPONENT", format!(
                "{} {} is exported without a permission: other apps can start it", c.kind.as_str(), c.name
            ));
        }
    }

    // ---- ApkStart integration: shortcut, window, panel ----
    match (&old.launch_activity, &new.launch_activity) {
        (Some(_), None) => push(Warning, "NO_LAUNCHER", "new APK has no MAIN/LAUNCHER activity: ApkStart can't create a desktop shortcut that opens it".into()),
        (Some(a), Some(b)) if a != b => push(Info, "LAUNCHER_CHANGED", format!("launcher activity {a} -> {b}")),
        _ => {}
    }
    if old.orientation != new.orientation {
        let s = |o: Option<crate::apk::Orientation>| o.map_or("sensor/unspecified", |o| o.as_str());
        push(Info, "ORIENTATION_CHANGED", format!(
            "natural orientation {} -> {}: ApkStart will pick a different emulator panel",
            s(old.orientation), s(new.orientation)
        ));
    }
    if old.label != new.label {
        push(Info, "LABEL_CHANGED", format!("label \"{}\" -> \"{}\" (shortcut name changes)", old.label, new.label));
    }

    // ---- security flags ----
    if new.debuggable && !old.debuggable {
        push(Warning, "DEBUGGABLE", "android:debuggable became true".into());
    }
    if new.test_only && !old.test_only {
        push(Warning, "TEST_ONLY", "android:testOnly became true (installs only with -t, which ApkStart passes)".into());
    }
    if new.uses_cleartext_traffic == Some(true) && old.uses_cleartext_traffic != Some(true) {
        push(Warning, "CLEARTEXT", "android:usesCleartextTraffic became true (plain HTTP allowed)".into());
    }

    let features = SetDiff::of(
        old.features.iter().filter(|x| x.required).map(|x| x.name.as_str()),
        new.features.iter().filter(|x| x.required).map(|x| x.name.as_str()),
    );
    if !features.added.is_empty() {
        push(Info, "NEW_REQUIRED_FEATURES", format!("required hardware features added: {}", features.added.join(", ")));
    }

    let delta = new.size_bytes as i64 - old.size_bytes as i64;
    push(Info, "SIZE", format!("size {} -> {} ({}{})", human(old.size_bytes), human(new.size_bytes), if delta >= 0 { "+" } else { "-" }, human(delta.unsigned_abs())));

    f.sort_by_key(|x| std::cmp::Reverse(x.severity)); // stable: keeps check order within a severity
    let verdict = if f.iter().any(|x| x.severity == Blocker) {
        Verdict::Blocked
    } else if f.iter().any(|x| x.severity == Warning) {
        Verdict::Review
    } else {
        Verdict::Ok
    };
    DiffReport { runtime_api: opt.runtime_api, verdict, findings: f, permissions, components, features, abis, native_libs }
}

fn short_fps(s: &BTreeSet<&str>) -> String {
    if s.is_empty() {
        return "(none)".into();
    }
    s.iter().map(|f| format!("{}...", &f[..f.len().min(16)])).collect::<Vec<_>>().join(",")
}

fn fmt_set(d: &SetDiff) -> String {
    let mut parts = Vec::new();
    if !d.added.is_empty() {
        parts.push(format!("+{}", d.added.join(" +")));
    }
    if !d.removed.is_empty() {
        parts.push(format!("-{}", d.removed.join(" -")));
    }
    parts.join(" ")
}

pub fn human(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apk::parse_apk_bytes;
    use crate::testutil::{fake_cert, sample_apk, ManifestSpec};

    fn info(spec: ManifestSpec) -> ApkInfo {
        parse_apk_bytes(sample_apk(&spec), "x.apk").unwrap()
    }

    fn signed(cn: &str) -> Option<Vec<u8>> {
        Some(fake_cert(cn, "250101000000Z", "491231235959Z"))
    }

    fn codes(r: &DiffReport) -> Vec<&'static str> {
        r.findings.iter().map(|f| f.code).collect()
    }

    #[test]
    fn clean_upgrade_is_ok() {
        let old = info(ManifestSpec { cert: signed("Rel"), ..Default::default() });
        let new = info(ManifestSpec { cert: signed("Rel"), version_code: 8, ..Default::default() });
        let r = diff(&old, &new, DiffOptions::default());
        assert_eq!(r.verdict, Verdict::Ok, "{:?}", r.findings);
        assert!(codes(&r).contains(&"VERSION_UP"));
    }

    #[test]
    fn downgrade_and_signature_change_block() {
        let old = info(ManifestSpec { cert: signed("Rel"), version_code: 9, ..Default::default() });
        let new = info(ManifestSpec { cert: signed("Other"), version_code: 8, ..Default::default() });
        let r = diff(&old, &new, DiffOptions::default());
        assert_eq!(r.verdict, Verdict::Blocked);
        let c = codes(&r);
        assert!(c.contains(&"VERSION_DOWNGRADE") && c.contains(&"SIGNATURE_MISMATCH"), "{c:?}");
        assert_eq!(r.findings[0].severity, Severity::Blocker, "sorted most severe first");
    }

    #[test]
    fn unsigned_new_apk_blocks() {
        let old = info(ManifestSpec { cert: signed("Rel"), ..Default::default() });
        let new = info(ManifestSpec { version_code: 8, ..Default::default() });
        assert!(codes(&diff(&old, &new, DiffOptions::default())).contains(&"UNSIGNED"));
    }

    #[test]
    fn permissions_exports_and_arm() {
        let old = info(ManifestSpec { cert: signed("Rel"), abis: vec!["x86_64".into(), "arm64-v8a".into()], ..Default::default() });
        let new = info(ManifestSpec {
            cert: signed("Rel"),
            version_code: 8,
            extra_permissions: vec!["android.permission.CAMERA".into(), "android.permission.SYSTEM_ALERT_WINDOW".into(), "android.permission.VIBRATE".into()],
            exported_service: Some(".Spy".into()),
            abis: vec!["arm64-v8a".into()],
            debuggable: true,
            ..Default::default()
        });
        let r = diff(&old, &new, DiffOptions::default());
        assert_eq!(r.verdict, Verdict::Review);
        let c = codes(&r);
        for want in ["NEW_DANGEROUS_PERMISSION", "NEW_SPECIAL_PERMISSION", "NEW_PERMISSIONS", "NEW_EXPORTED_COMPONENT", "ARM_ONLY", "DEBUGGABLE", "ABIS_CHANGED"] {
            assert!(c.contains(&want), "missing {want} in {c:?}");
        }
        assert_eq!(r.permissions.added.len(), 3);
        assert_eq!(r.components.added, ["service com.example.test.Spy"]);
    }

    #[test]
    fn runtime_api_checks() {
        let old = info(ManifestSpec { cert: signed("Rel"), ..Default::default() });
        let new = info(ManifestSpec { cert: signed("Rel"), version_code: 8, min_sdk: 35, target_sdk: 35, ..Default::default() });
        assert!(codes(&diff(&old, &new, DiffOptions::default())).contains(&"MIN_SDK_TOO_HIGH"));
        assert!(!codes(&diff(&old, &new, DiffOptions { runtime_api: 35 })).contains(&"MIN_SDK_TOO_HIGH"));
        let new = info(ManifestSpec { cert: signed("Rel"), version_code: 8, target_sdk: 22, ..Default::default() });
        assert!(codes(&diff(&old, &new, DiffOptions::default())).contains(&"TARGET_SDK_DEPRECATED"));
    }

    #[test]
    fn other_package_blocks() {
        let old = info(ManifestSpec::default());
        let new = info(ManifestSpec { package: "com.example.other".into(), ..Default::default() });
        assert!(codes(&diff(&old, &new, DiffOptions::default())).contains(&"PACKAGE_MISMATCH"));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(5 * 1024 * 1024), "5.0 MB");
    }
}
