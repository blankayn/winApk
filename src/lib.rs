//! # apkstart-rs
//!
//! A Rust port of the offline APK engine of
//! [ApkStart](https://github.com/RoutineMiku/apkstart), the Windows Android-app
//! runner: the hand-written ZIP, binary-XML (AXML) and `resources.arsc`
//! parsers, APK metadata extraction, and icon/ICO generation, all with no aapt,
//! adb or network.
//!
//! It also adds **`diff`**, an upgrade check that compares two APKs
//! (signing certificate, versionCode, SDK levels, permissions, exported
//! components, ABIs, launcher, orientation) and says whether ApkStart's
//! `adb install -r -g` would succeed and what it would silently grant.
//!
//! ```no_run
//! let old = apkstart::apk::parse_apk("app-1.0.apk")?;
//! let new = apkstart::apk::parse_apk("app-1.1.apk")?;
//! let report = apkstart::diff::diff(&old, &new, Default::default());
//! println!("{}", report.verdict.as_str());
//! # Ok::<(), apkstart::Error>(())
//! ```

pub mod apk;
pub mod arsc;
pub mod axml;
mod bytes;
pub mod diff;
pub mod error;
pub mod icon;
pub mod json;
pub mod permissions;
pub mod pkgname;
pub mod report;
pub mod sign;
mod strpool;
pub mod zip;

#[cfg(test)]
mod testutil;

pub use error::{Error, Result};
