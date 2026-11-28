//! Android package-name validation (port of `src/core/pkgname.js`).
//!
//! The package name comes from an untrusted manifest but ApkStart later uses
//! it in file paths and `adb shell` command lines, so it must be a strict
//! ASCII Java-style dotted identifier with at least two segments:
//! `^[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)+$`.

pub fn valid_package_name(pkg: &str) -> bool {
    let mut segments = 0usize;
    for seg in pkg.split('.') {
        let mut chars = seg.bytes();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => {}
            _ => return false,
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// A filesystem-safe stand-in for an invalid package name (for logs only).
pub fn safe_file_part(pkg: &str) -> String {
    if valid_package_name(pkg) {
        return pkg.to_string();
    }
    let src = if pkg.is_empty() { "unknown" } else { pkg };
    let cleaned: String = src
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(64)
        .collect();
    format!("invalid-{cleaned}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_real_names() {
        for p in ["com.example.test", "a.b", "com.tencent.mm", "_x.y_1", "org.Foo.Bar9"] {
            assert!(valid_package_name(p), "{p}");
        }
    }

    #[test]
    fn rejects_injection_and_paths() {
        for p in [
            "", "com", "com.", ".com.x", "com..x", "1com.x", "com.1x", "../evil.x", "com.x;rm -rf",
            "C:\\x.y", "com.x/y", "com.x y", "com.ex\u{e4}mple", "com.x$(id)",
        ] {
            assert!(!valid_package_name(p), "{p:?} should be rejected");
        }
    }

    #[test]
    fn safe_part() {
        assert_eq!(safe_file_part("com.a.b"), "com.a.b");
        assert_eq!(safe_file_part("../x"), "invalid-___x");
        assert_eq!(safe_file_part(""), "invalid-unknown");
    }
}
