//! Text and JSON rendering for `info` and `diff`.
//!
//! The JSON field names for `info` mirror the object `parseApk` returns in
//! the JS app (`package`, `versionName`, `launchActivity`, `iconFile`, ...),
//! so existing tooling can switch over; new fields are added alongside.

use crate::apk::ApkInfo;
use crate::diff::{human, native_support, DiffReport, NativeSupport, SetDiff};
use crate::json::J;
use crate::permissions::classify;

pub fn info_json(i: &ApkInfo) -> J {
    J::obj()
        .set("ok", true)
        .set("filePath", i.file_path.as_str())
        .set("sizeBytes", i.size_bytes)
        .set("package", i.package.as_str())
        .set("label", i.label.as_str())
        .set("versionName", i.version_name.as_str())
        .set("versionCode", i.version_code)
        .set("minSdk", i.min_sdk)
        .set("targetSdk", i.target_sdk)
        .set("launchActivity", i.launch_activity.clone())
        .set("abis", i.abis.clone())
        .set("orientation", i.orientation.map(|o| o.as_str()))
        .set("iconFile", i.icon.as_ref().map(|x| x.file.clone()))
        .set("iconFormat", i.icon.as_ref().map(|x| x.kind.extension()))
        .set(
            "permissions",
            J::Arr(
                i.permissions
                    .iter()
                    .map(|p| {
                        let (risk, group) = classify(&p.name);
                        J::obj().set("name", p.name.as_str()).set("risk", risk.as_str()).set("group", group).set("maxSdk", p.max_sdk)
                    })
                    .collect(),
            ),
        )
        .set("features", J::Arr(i.features.iter().map(|f| J::obj().set("name", f.name.as_str()).set("required", f.required)).collect()))
        .set(
            "components",
            J::Arr(
                i.components
                    .iter()
                    .map(|c| J::obj().set("kind", c.kind.as_str()).set("name", c.name.as_str()).set("exported", c.exported).set("permission", c.permission.clone()))
                    .collect(),
            ),
        )
        .set(
            "flags",
            J::obj()
                .set("debuggable", i.debuggable)
                .set("allowBackup", i.allow_backup)
                .set("usesCleartextTraffic", i.uses_cleartext_traffic)
                .set("testOnly", i.test_only),
        )
        .set("nativeLibs", J::Obj(i.native_libs.iter().map(|(k, v)| (k.clone(), J::from(v.clone()))).collect()))
        .set("dexCount", i.dex_count)
        .set(
            "signing",
            J::obj().set("schemes", i.signing.schemes.clone()).set(
                "certificates",
                J::Arr(
                    i.signing
                        .certificates
                        .iter()
                        .map(|c| {
                            J::obj()
                                .set("sha256", c.sha256.as_str())
                                .set("subject", c.subject.as_str())
                                .set("issuer", c.issuer.as_str())
                                .set("notBefore", c.not_before.as_str())
                                .set("notAfter", c.not_after.as_str())
                                .set("schemes", c.schemes.clone())
                                .set("debugKey", c.is_debug())
                        })
                        .collect(),
                ),
            ),
        )
}

fn native_text(abis: &[String]) -> &'static str {
    match native_support(abis) {
        NativeSupport::None => "no native code (runs anywhere)",
        NativeSupport::X86 => "has x86 native code (runs natively on the x86_64 runtime)",
        NativeSupport::ArmOnly => "ARM-only native code (needs the native bridge on x86_64)",
        NativeSupport::Other => "unrecognised ABIs",
    }
}

pub fn info_text(i: &ApkInfo) -> String {
    let mut o = String::new();
    let mut line = |k: &str, v: String| o.push_str(&format!("{k:<16}{v}\n"));
    line("Label", i.label.clone());
    line("Package", i.package.clone());
    line("Version", format!("{} (code {})", i.version_name, i.version_code));
    line("SDK", format!("min {} / target {}", i.min_sdk, i.target_sdk));
    line("Launcher", i.launch_activity.clone().unwrap_or_else(|| "(none: no desktop shortcut possible)".into()));
    line("Orientation", i.orientation.map_or("sensor/unspecified", |o| o.as_str()).to_string());
    line("ABIs", if i.abis.is_empty() { "-".into() } else { i.abis.join(", ") });
    line("Native", native_text(&i.abis).to_string());
    line("Icon", i.icon.as_ref().map_or("(none, placeholder will be used)".into(), |x| format!("{} [{}]", x.file, x.kind.extension())));
    line("Size", human(i.size_bytes));
    line("Dex files", i.dex_count.to_string());
    let mut flags = Vec::new();
    if i.debuggable {
        flags.push("debuggable");
    }
    if i.test_only {
        flags.push("testOnly");
    }
    if i.uses_cleartext_traffic == Some(true) {
        flags.push("cleartext");
    }
    if !i.allow_backup {
        flags.push("no-backup");
    }
    line("Flags", if flags.is_empty() { "-".into() } else { flags.join(", ") });
    line("Signing", if i.signing.schemes.is_empty() { "UNSIGNED".into() } else { i.signing.schemes.join(", ") });
    for c in &i.signing.certificates {
        o.push_str(&format!("  cert  {}\n        {}\n        valid {} .. {}{}\n", c.sha256, c.subject, c.not_before, c.not_after, if c.is_debug() { "  [DEBUG KEY]" } else { "" }));
    }
    o.push_str(&format!("Permissions     {}\n", i.permissions.len()));
    let mut perms: Vec<_> = i.permissions.iter().map(|p| (classify(&p.name), &p.name)).collect();
    perms.sort_by(|a, b| b.0 .0.cmp(&a.0 .0).then(a.1.cmp(b.1)));
    for ((risk, group), name) in perms {
        o.push_str(&format!("  {:<10}{name}{}\n", risk.as_str(), if group == "normal" || group == "custom" { String::new() } else { format!("  ({group})") }));
    }
    let exported: Vec<_> = i.components.iter().filter(|c| c.exported).collect();
    o.push_str(&format!("Components      {} ({} exported)\n", i.components.len(), exported.len()));
    for c in exported {
        o.push_str(&format!("  exported  {:<15}{}{}\n", c.kind.as_str(), c.name, c.permission.as_ref().map_or(String::new(), |p| format!("  [needs {p}]"))));
    }
    o
}

fn set_json(d: &SetDiff) -> J {
    J::obj().set("added", d.added.clone()).set("removed", d.removed.clone())
}

pub fn diff_json(old: &ApkInfo, new: &ApkInfo, r: &DiffReport) -> J {
    let side = |i: &ApkInfo| {
        J::obj()
            .set("filePath", i.file_path.as_str())
            .set("package", i.package.as_str())
            .set("versionName", i.version_name.as_str())
            .set("versionCode", i.version_code)
            .set("signers", i.signing.primary_fingerprints().into_iter().map(str::to_string).collect::<Vec<_>>())
    };
    J::obj()
        .set("verdict", r.verdict.as_str())
        .set("runtimeApi", r.runtime_api)
        .set("old", side(old))
        .set("new", side(new))
        .set(
            "findings",
            J::Arr(r.findings.iter().map(|f| J::obj().set("severity", f.severity.as_str()).set("code", f.code).set("message", f.message.as_str())).collect()),
        )
        .set("permissions", set_json(&r.permissions))
        .set("components", set_json(&r.components))
        .set("requiredFeatures", set_json(&r.features))
        .set("abis", set_json(&r.abis))
        .set("nativeLibs", set_json(&r.native_libs))
}

pub fn diff_text(old: &ApkInfo, new: &ApkInfo, r: &DiffReport) -> String {
    let mut o = String::new();
    o.push_str(&format!("{}  {} {} ({})\n", "old", old.package, old.version_name, old.version_code));
    o.push_str(&format!("{}  {} {} ({})\n", "new", new.package, new.version_name, new.version_code));
    o.push_str(&format!("runtime API {}\n\n", r.runtime_api));
    for f in &r.findings {
        let tag = match f.severity {
            crate::diff::Severity::Blocker => "BLOCKER",
            crate::diff::Severity::Warning => "WARN   ",
            crate::diff::Severity::Info => "info   ",
        };
        o.push_str(&format!("{tag} {:<26}{}\n", f.code, f.message));
    }
    let list = |o: &mut String, title: &str, d: &SetDiff| {
        if d.is_empty() {
            return;
        }
        o.push_str(&format!("\n{title}\n"));
        for a in &d.added {
            o.push_str(&format!("  + {a}\n"));
        }
        for a in &d.removed {
            o.push_str(&format!("  - {a}\n"));
        }
    };
    list(&mut o, "Permissions", &r.permissions);
    list(&mut o, "Components", &r.components);
    list(&mut o, "Native libraries", &r.native_libs);
    list(&mut o, "Required features", &r.features);
    o.push_str(&format!(
        "\nVerdict: {}\n",
        match r.verdict {
            crate::diff::Verdict::Ok => "OK - safe to install as an update",
            crate::diff::Verdict::Review => "REVIEW - installs, but check the warnings above",
            crate::diff::Verdict::Blocked => "BLOCKED - `adb install -r` will fail or this is not the same app",
        }
    ));
    o
}
