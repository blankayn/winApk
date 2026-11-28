//! Embed the ApkStart icon into the Windows exe (Explorer, taskbar, Alt-Tab).
//! Uses the MinGW `windres` when cross-compiling; skipped silently elsewhere.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico = out.join("app.ico");
    let png = apkstart::icon::draw_app_icon(256);
    std::fs::write(&ico, apkstart::icon::png_to_ico(&png).expect("icon")).expect("write ico");
    let rc = out.join("app.rc");
    std::fs::write(&rc, format!("1 ICON \"{}\"\n", ico.display().to_string().replace('\\', "/"))).expect("write rc");
    let obj = out.join("app_res.o");

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let windres = if target_env == "gnu" {
        // Native MinGW has plain `windres`; Linux cross toolchains prefix it.
        if Command::new("x86_64-w64-mingw32-windres").arg("--version").output().is_ok() {
            "x86_64-w64-mingw32-windres"
        } else {
            "windres"
        }
    } else {
        println!("cargo:warning=exe icon not embedded (MSVC target: use rc.exe or embed-resource)");
        return;
    };
    let ok = Command::new(windres)
        .arg(&rc)
        .args(["-O", "coff", "-o"])
        .arg(&obj)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", obj.display());
    } else {
        println!("cargo:warning=windres not found: exe icon not embedded");
    }
}
