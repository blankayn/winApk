//! `apkstart` command-line front end.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use apkstart::apk::{manifest_xml, parse_apk};
use apkstart::diff::{diff, DiffOptions, Verdict, DEFAULT_RUNTIME_API};
use apkstart::icon::icon_to_ico;
use apkstart::report;
use apkstart::zip::{resolve_zip_entry, ZipFile};

const USAGE: &str = "\
apkstart - offline APK inspector (Rust port of ApkStart's APK engine)

USAGE:
  apkstart info <app.apk> [--json]
      Package, label, version, SDKs, launcher, orientation, ABIs, icon,
      permissions, exported components, flags and signing certificates.

  apkstart diff <old.apk> <new.apk> [--json] [--api N] [--strict]
      Upgrade check: would `adb install -r -g` of NEW over OLD succeed on an
      API-N runtime (default 34), and what changes (signature, versionCode,
      SDKs, permissions that -g auto-grants, exported components, ABIs,
      launcher, orientation)?

  apkstart manifest <app.apk>
      Decode the binary AndroidManifest.xml to text.

  apkstart icon <app.apk> [-o icon.ico] [--raw FILE]
      Extract the launcher icon as a PNG-in-ICO (placeholder if it isn't a
      PNG); --raw also writes the original image bytes.

  apkstart extract <app.apk> <dir> [--prefix PATH]
      Extract entries (zip-slip safe) whose name starts with PATH.

EXIT CODES:
  0 success / diff ok   1 error   2 diff needs review (with --strict)
  3 diff blocked (update would fail or is a different app)   64 usage error
";

struct Args {
    positional: Vec<String>,
    json: bool,
    strict: bool,
    api: i32,
    out: Option<PathBuf>,
    raw: Option<PathBuf>,
    prefix: String,
}

fn parse_args(argv: Vec<String>) -> Result<Args, String> {
    let mut a = Args { positional: Vec::new(), json: false, strict: false, api: DEFAULT_RUNTIME_API, out: None, raw: None, prefix: String::new() };
    let mut it = argv.into_iter();
    while let Some(x) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match x.as_str() {
            "--json" => a.json = true,
            "--strict" => a.strict = true,
            "--api" => a.api = value("--api")?.parse().map_err(|_| "--api expects an integer".to_string())?,
            "-o" | "--out" => a.out = Some(value("-o")?.into()),
            "--raw" => a.raw = Some(value("--raw")?.into()),
            "--prefix" => a.prefix = value("--prefix")?,
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option {s}")),
            _ => a.positional.push(x),
        }
    }
    Ok(a)
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if matches!(argv[0].as_str(), "-V" | "--version") {
        println!("apkstart {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let cmd = argv.remove(0);
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(64);
        }
    };
    match run(&cmd, &args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn need(args: &Args, n: usize, cmd: &str) -> Result<(), String> {
    if args.positional.len() != n {
        return Err(format!("`{cmd}` takes {n} path argument(s), got {}; see --help", args.positional.len()));
    }
    Ok(())
}

fn run(cmd: &str, args: &Args) -> Result<u8, String> {
    let e = |err: apkstart::Error| err.to_string();
    match cmd {
        "info" => {
            need(args, 1, cmd)?;
            let i = parse_apk(&args.positional[0]).map_err(e)?;
            if args.json {
                println!("{}", report::info_json(&i).pretty());
            } else {
                print!("{}", report::info_text(&i));
            }
            Ok(0)
        }
        "diff" => {
            need(args, 2, cmd)?;
            let old = parse_apk(&args.positional[0]).map_err(|x| format!("{}: {x}", args.positional[0]))?;
            let new = parse_apk(&args.positional[1]).map_err(|x| format!("{}: {x}", args.positional[1]))?;
            let r = diff(&old, &new, DiffOptions { runtime_api: args.api });
            if args.json {
                println!("{}", report::diff_json(&old, &new, &r).pretty());
            } else {
                print!("{}", report::diff_text(&old, &new, &r));
            }
            Ok(match r.verdict {
                Verdict::Blocked => 3,
                Verdict::Review if args.strict => 2,
                _ => 0,
            })
        }
        "manifest" => {
            need(args, 1, cmd)?;
            let zip = ZipFile::open(&args.positional[0]).map_err(e)?;
            print!("{}", manifest_xml(&zip).map_err(e)?);
            Ok(0)
        }
        "icon" => {
            need(args, 1, cmd)?;
            let src = Path::new(&args.positional[0]);
            let i = parse_apk(src).map_err(e)?;
            let out = args.out.clone().unwrap_or_else(|| PathBuf::from(format!("{}.ico", i.package)));
            let (ico, placeholder) = icon_to_ico(i.icon.as_ref().map(|x| x.data.as_slice()));
            std::fs::write(&out, ico).map_err(|x| format!("{}: {x}", out.display()))?;
            match (&i.icon, placeholder) {
                (Some(icon), false) => eprintln!("wrote {} from {}", out.display(), icon.file),
                (Some(icon), true) => eprintln!("wrote {} (placeholder: {} is {}, not PNG)", out.display(), icon.file, icon.kind.extension()),
                (None, _) => eprintln!("wrote {} (placeholder: no icon found in APK)", out.display()),
            }
            if let (Some(raw), Some(icon)) = (&args.raw, &i.icon) {
                std::fs::write(raw, &icon.data).map_err(|x| format!("{}: {x}", raw.display()))?;
                eprintln!("wrote {} ({} bytes, {})", raw.display(), icon.data.len(), icon.kind.extension());
            }
            Ok(0)
        }
        "extract" => {
            need(args, 2, cmd)?;
            let zip = ZipFile::open(&args.positional[0]).map_err(e)?;
            let dest = Path::new(&args.positional[1]);
            let (mut n, mut skipped) = (0usize, 0usize);
            let names: Vec<String> = zip.names().filter(|x| x.starts_with(&args.prefix) && !x.ends_with('/')).map(str::to_string).collect();
            for name in names {
                let Some(target) = resolve_zip_entry(dest, &name) else {
                    eprintln!("skipped unsafe entry name: {name:?}");
                    skipped += 1;
                    continue;
                };
                let data = match zip.read(&name) {
                    Ok(d) => d,
                    Err(x) => {
                        eprintln!("skipped {name}: {x}");
                        skipped += 1;
                        continue;
                    }
                };
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|x| format!("{}: {x}", parent.display()))?;
                }
                std::fs::write(&target, data).map_err(|x| format!("{}: {x}", target.display()))?;
                n += 1;
            }
            eprintln!("extracted {n} entries to {} ({skipped} skipped)", dest.display());
            Ok(0)
        }
        other => Err(format!("unknown command `{other}`; see --help")),
    }
}
