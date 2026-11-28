# apkstart-rs

A Rust port of the offline APK engine of
[RoutineMiku/apkstart](https://github.com/RoutineMiku/apkstart), plus a new
**`diff` upgrade check**.

ApkStart is a ~20k-line Electron app that runs Android apps on Windows through
a QEMU Android emulator. Most of it is emulator, adb and window orchestration
tied to Electron and Windows. The part that works on its own is its
"zero-dependency" APK parsing layer: hand-written ZIP, binary-XML (AXML) and
`resources.arsc` parsers, plus icon/ICO generation. That layer is what this
crate ports to Rust, as a library and an `apkstart` CLI.

```
apkstart info     app.apk [--json]              # metadata, permissions, components, signing certs
apkstart diff     old.apk new.apk [--json] [--api 34] [--strict]   # NEW: upgrade check
apkstart manifest app.apk                       # decode AndroidManifest.xml to text
apkstart icon     app.apk [-o x.ico] [--raw x.png]
apkstart extract  app.apk out/ [--prefix res/]  # zip-slip safe
```

## ApkStart Player (Windows GUI)

`player/` builds **`ApkStart Player.exe`**, a desktop app for importing
Android apps and playing them:

1. **Import:** drag files onto the window, or click **+ Import app**. It accepts
   `.apk`, plus `.xapk`/`.apks` bundles (split APKs go through
   `install-multiple`, and OBB game data is pushed to
   `/sdcard/Android/obb/<package>/`). Files are copied into
   `%LOCALAPPDATA%\ApkStartPlayer\apps\<package>\`, with the icon, name,
   version, permissions (colour-coded by risk) and native-code support read by
   this crate.
2. **Play:** if Android isn't running, it boots the selected AVD with the
   Android SDK emulator, waits for boot, installs the app if needed
   (`adb install -r -g -t`), and launches its launcher activity. The game runs
   in the Android Emulator window. The emulator keeps running between plays,
   as in ApkStart, so the next Play is instant.
3. **Updates:** importing a package that's already in the library runs
   `apkstart diff` first. A safe update replaces it silently; otherwise a
   dialog lists the blockers and warnings. If an install fails because of a
   signature change or a downgrade, the player offers **Reinstall clean** (this
   erases app data) or, for a downgrade, **Play the installed (newer)
   version**.

**Requirements:** the Android SDK with the Android Emulator and at least one
AVD (Android Studio → Device Manager), and hardware virtualisation (WHPX). The
SDK is found through `ANDROID_HOME`, `ANDROID_SDK_ROOT` or
`%LOCALAPPDATA%\Android\Sdk`, or you can pick the folder in the app. CJK app
names render using the Windows system fonts.

Build it with:

```powershell
docker run --rm -v "${PWD}:/src" -w /src rust:1 sh -c "apt-get update -qq && apt-get install -y -qq gcc-mingw-w64-x86-64 && rustup target add x86_64-pc-windows-gnu && cargo build --release -p apkstart-player --target x86_64-pc-windows-gnu"
```

The exe is `target/x86_64-pc-windows-gnu/release/apkstart-player.exe` (about
5 MB, with the icon embedded through MinGW `windres`).

## Module map (JS → Rust)

| Upstream JS (`src/core/`) | Rust | Notes |
|---|---|---|
| `zip.js` (`ZipFile`, `resolveZipEntry`) | `src/zip.rs` | Tail-window central directory, Zip64, stored/deflate, zip-slip guard |
| `axml.js` | `src/axml.rs` (+ `strpool.rs`) | String pool, namespaces, element tree, typed values |
| `arsc.js` | `src/arsc.rs` | ResTable → package → type, config scoring, reference chains |
| `apk.js` (`parseApk`, `detectOrientation`) | `src/apk.rs` | Label, launcher, orientation, icon search, ABIs |
| `pkgname.js` | `src/pkgname.rs` | Package-name validation (path/shell-injection guard) |
| `png.js` (`encodePng`, `drawAppIcon`) | `src/icon.rs` | Same geometry and colours, 4× supersampling |
| `shortcut.js` (`pngBytesToIco`) | `src/icon.rs` | PNG-in-ICO |
| — | `src/sign.rs` | **New**: v1/v2/v3/v3.1 signing-certificate extraction |
| — | `src/diff.rs`, `permissions.rs` | **New**: upgrade diff and permission risk classes |

`info --json` uses the same field names as the object `parseApk` returns
(`package`, `versionName`, `launchActivity`, `iconFile`, ...), with the new
fields added alongside.

## The new feature: `apkstart diff`

ApkStart installs apps with `adb install -r -g -t` on an x86_64 API-34 image.
That has consequences the app never shows you. `diff` checks for them before
anything is installed:

| Finding | Severity | Why it matters in ApkStart |
|---|---|---|
| `SIGNATURE_MISMATCH` | blocker | `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; the only fix (uninstall) erases app data |
| `VERSION_DOWNGRADE` | blocker | `INSTALL_FAILED_VERSION_DOWNGRADE` |
| `PACKAGE_MISMATCH` | blocker | Not an update; it installs as a second app |
| `UNSIGNED` | blocker | Android refuses unsigned APKs |
| `MIN_SDK_TOO_HIGH` | blocker | minSdk above the runtime API (`--api`, default 34) |
| `TARGET_SDK_DEPRECATED` | blocker | Android 14+ blocks targetSdk < 23 |
| `NEW_DANGEROUS_PERMISSION` | warning | `-g` **grants it silently**, with no prompt |
| `NEW_SPECIAL_PERMISSION` | warning | Overlay, accessibility, install packages, all-files access... |
| `NEW_EXPORTED_COMPONENT` | warning | Other apps can start it without a permission |
| `ARM_ONLY` | warning | Runs through the native bridge on x86_64 (slow, or won't start) |
| `NO_LAUNCHER` | warning | ApkStart can't make a desktop shortcut for it |
| `DEBUGGABLE` / `TEST_ONLY` / `CLEARTEXT` / `DEBUG_SIGNED` | warning | Security flags that became true |
| `ORIENTATION_CHANGED`, `LAUNCHER_CHANGED`, `LABEL_CHANGED`, ABI/lib/permission/component lists, size | info | Emulator panel choice, shortcut name, etc. |

**Verdict and exit code:** `ok` (0), `review` (0, or 2 with `--strict`),
`blocked` (3). Errors exit 1 and usage errors exit 64, so `diff` can gate a
script or CI job.

```
$ apkstart diff app-1.0.apk app-1.1.apk
BLOCKER SIGNATURE_MISMATCH        signing certificate changed: install fails with INSTALL_FAILED_UPDATE_INCOMPATIBLE; ...
WARN    NEW_DANGEROUS_PERMISSION  android.permission.READ_CONTACTS (contacts): runtime permission that ApkStart's `adb install -g` grants without asking
...
Verdict: BLOCKED - `adb install -r` will fail or this is not the same app
```

Certificate fingerprints are SHA-256 over the DER certificate, the same value
`apksigner verify --print-certs` prints. They are **extracted, not
cryptographically verified**; use `apksigner verify` for that. A v3 key
rotation shows up as a mismatch, and the message says so.

## Bugs and gaps found in the original while porting

1. **Adaptive icons always lost to the legacy PNG** (`arsc.js` `score`). The
   score is `density`, with "−500 for anydpi". But anydpi is `0xfffe`, so it
   still scores 65034 and beats xxxhdpi (640). Every adaptive-icon app resolves
   to the `<adaptive-icon>` XML, and ApkStart then uses the foreground layer
   alone (no background) as the desktop icon. In Rust, anydpi ranks below
   every real bitmap.
2. **Compact resource entries** (`FLAG_COMPACT`, which aapt2 emits for Android
   14+ tables) were read as normal entries, which yields garbage. They are now
   decoded.
3. **Framework references** (`@android:...`, package `0x01`) fell back to the
   app's own package (`|| this.packages[0]`) and could resolve to an unrelated
   app resource. Now only package id `0` (shared library) falls back.
4. **Unchecked offsets everywhere.** Buffer reads past the end threw
   `RangeError` at arbitrary points, and a malformed string pool could make
   `count` huge. All reads are now bounds-checked; tests feed every truncation
   and thousands of random bit-flips to the ZIP, AXML and ARSC parsers.
5. **No zip-bomb limit.** `inflateRawSync` has no output cap. Rust caps inflate
   output at the declared uncompressed size.
6. **Obfuscated manifests.** Packers blank attribute names and rely on the
   resource-ID map (chunk `0x0180`), which the JS ignores. Rust restores the
   common `android:` names from the map.
7. The zip-slip guard now also rejects `:` (NTFS alternate data streams).

Fixes 1–3 can change results compared with the JS on some APKs; for 1 that's
the intent.

## Verification

* **46 tests** (`cargo test`): unit tests per module, fuzz-style
  truncation/bit-flip robustness, synthetic APKs built in-test (manifest,
  `resources.arsc`, deflated entries, v1 PKCS#7 and v2 signing block), and
  diff scenarios. `cargo clippy --all-targets -- -D warnings` is clean.
* **Differential test against the original JS** `parseApk`, on the real
  `assets/PinyinIME.apk` shipped in the repo and on an APK produced by
  upstream's `test/lib/make-apk.js`: all 20 compared fields are identical.
* **Certificate fingerprint** for PinyinIME (`5aa8e090…3d7734`) matches
  `openssl pkcs7 -print_certs | openssl x509 -outform DER | sha256sum`.

## Building

Rust isn't required on the host; everything was built in the official
`rust:1` Docker image:

```powershell
docker run --rm -v "${PWD}:/src" -w /src rust:1 cargo test
```

```powershell
docker run --rm -v "${PWD}:/src" -w /src rust:1 sh -c "apt-get update -qq && apt-get install -y -qq gcc-mingw-w64-x86-64 && rustup target add x86_64-pc-windows-gnu && cargo build --release --target x86_64-pc-windows-gnu"
```

With a local toolchain, run `cargo build --release`. Dependencies are
`miniz_oxide` (pure-Rust deflate) and `sha2`. A prebuilt Windows binary is in
`dist/apkstart.exe` (650 KB).

## Not ported

Everything that drives a device or the desktop: the QEMU/emulator lifecycle
(`engine.js`, `emulator.js`), adb (`adb.js`), install pipeline, file sharing,
window embedding (`appwin.js`, PowerShell agents), the Electron UI, and
multi-size DIB ICOs (they need an image decoder; PNG-in-ICO is used instead,
and WebP/JPEG icons fall back to the placeholder, as the JS does).

License: MIT, same as upstream.
