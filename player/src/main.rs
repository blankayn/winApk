//! ApkStart Player: a Windows app that imports Android apps (APK / XAPK /
//! APKS) into a library and plays them on the Android emulator.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod avd;
mod library;
mod runtime;

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apkstart::diff::{native_support, NativeSupport, Severity, Verdict, DEFAULT_RUNTIME_API};
use apkstart::permissions::{classify, Risk};
use eframe::egui::{self, Color32, RichText, TextureHandle, Vec2};
use library::{Imported, LibApp, Settings};
use runtime::{find_sdk, needs_clean_reinstall, Sdk};

const GREEN: Color32 = Color32::from_rgb(61, 220, 132);
const AMBER: Color32 = Color32::from_rgb(240, 180, 60);
const RED: Color32 = Color32::from_rgb(235, 90, 90);
const BOOT_TIMEOUT: Duration = Duration::from_secs(420);

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Default, PartialEq)]
struct RuntimeStatus {
    sdk: Option<PathBuf>,
    device: Option<String>,
    booted: bool,
}

#[derive(Default)]
struct JobOk {
    message: String,
    played: Option<(String, i64)>,
    /// A snapshot save hung: turn quick boot off for this PC.
    disable_quickboot: bool,
}

enum Msg {
    Log(Level, String),
    Status(RuntimeStatus),
    Avds(Vec<String>),
    Imported(Result<Imported, String>),
    ImportFinished,
    JobDone { label: String, result: Result<JobOk, String>, pkg: Option<String> },
}

/// Cloneable handle for worker threads.
#[derive(Clone)]
struct Bus {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Bus {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }
    fn log(&self, level: Level, s: impl Into<String>) {
        self.send(Msg::Log(level, s.into()));
    }
}

struct PendingUpdate {
    staging: PathBuf,
    app: LibApp,
    report: apkstart::diff::DiffReport,
    old_version: String,
}

struct PlayerApp {
    bus: Bus,
    rx: Receiver<Msg>,
    library: Vec<LibApp>,
    settings: Settings,
    sdk_override: Arc<Mutex<Option<PathBuf>>>,
    icons: HashMap<String, TextureHandle>,
    placeholder: TextureHandle,
    selected: Option<String>,
    logs: Vec<(Level, String)>,
    show_log: bool,
    status: RuntimeStatus,
    avds: Vec<String>,
    busy: Option<String>,
    importing: usize,
    pending: Vec<PendingUpdate>,
    clean_offer: Option<(String, String)>,
    banner: Option<(Level, String)>,
}

fn rgba_texture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<TextureHandle> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let ci = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture(name, ci, egui::TextureOptions::LINEAR))
}

fn install_fonts(ctx: &egui::Context) {
    // egui's built-in fonts have no CJK glyphs; many app names are Chinese,
    // Japanese or Korean, so fall back to the Windows system fonts.
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows")).join("Fonts");
    let mut added = 0;
    for f in ["msyh.ttc", "msyh.ttf", "simhei.ttf", "YuGothM.ttc", "meiryo.ttc", "malgun.ttf"] {
        if added >= 3 {
            break;
        }
        if let Ok(bytes) = std::fs::read(dir.join(f)) {
            let key = format!("sys-{f}");
            fonts.font_data.insert(key.clone(), Arc::new(egui::FontData::from_owned(bytes)));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push(key.clone());
            }
            added += 1;
        }
    }
    ctx.set_fonts(fonts);
}

impl PlayerApp {
    fn new(cc: &eframe::CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        install_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let (tx, rx) = channel();
        let bus = Bus { tx, ctx: cc.egui_ctx.clone() };
        let settings = library::load_settings();
        let placeholder = rgba_texture(&cc.egui_ctx, "placeholder", &apkstart::icon::draw_app_icon(128)).expect("placeholder icon");
        let mut app = PlayerApp {
            bus,
            rx,
            library: library::load_library(),
            sdk_override: Arc::new(Mutex::new(settings.sdk_path.clone())),
            settings,
            icons: HashMap::new(),
            placeholder,
            selected: None,
            logs: Vec::new(),
            show_log: false,
            status: RuntimeStatus::default(),
            avds: Vec::new(),
            busy: None,
            importing: 0,
            pending: Vec::new(),
            clean_offer: None,
            banner: None,
        };
        app.start_status_poller();
        app.refresh_avds();
        app.log(Level::Info, format!("Library: {} ({} apps)", library::data_dir().display(), app.library.len()));
        if !initial.is_empty() {
            app.import(initial);
        }
        app
    }

    fn log(&mut self, level: Level, s: impl Into<String>) {
        let s = s.into();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(library::data_dir().join("player.log")) {
            let _ = writeln!(f, "{} {s}", library::now());
        }
        if matches!(level, Level::Error | Level::Ok) {
            self.banner = Some((level, s.clone()));
        }
        self.logs.push((level, s));
        if self.logs.len() > 500 {
            self.logs.drain(..100);
        }
    }

    fn sdk(&self) -> Option<Sdk> {
        find_sdk(self.settings.sdk_path.as_deref()).map(|root| Sdk { root })
    }

    /// Chosen AVD: the user's pick, else our fast device, else the first one.
    fn avd(&self) -> Option<String> {
        self.settings
            .avd
            .clone()
            .filter(|a| self.avds.contains(a))
            .or_else(|| self.avds.iter().find(|a| *a == avd::PLAYER_AVD).cloned())
            .or_else(|| self.avds.first().cloned())
    }

    /// Build (or rebuild) the player's own tuned AVD in Rust.
    fn create_fast_device(&mut self, replace: bool) {
        let Some(sdk) = self.sdk() else { return };
        if replace && self.status.device.is_some() {
            self.log(Level::Error, "Stop Android before rebuilding the fast device.");
            return;
        }
        match avd::create(&sdk.root, avd::PLAYER_AVD, replace) {
            Ok((img, p)) => {
                self.settings.avd = Some(avd::PLAYER_AVD.to_string());
                let _ = library::save_settings(&self.settings);
                if !self.avds.iter().any(|a| a == avd::PLAYER_AVD) {
                    self.avds.push(avd::PLAYER_AVD.to_string());
                }
                self.log(Level::Ok, format!(
                    "Created fast device {}: {}, {}x{} @{}dpi, {} MB RAM, {} cores, GPU {}. The first start boots fully, then it quick-boots.",
                    avd::PLAYER_AVD, img.describe(), p.width, p.height, p.density, p.ram_mb, p.cores, p.gpu_mode
                ));
                for a in &mut self.library {
                    a.installed_version = None; // a new device has nothing installed
                }
                self.save();
            }
            Err(e) => self.log(Level::Error, format!("Could not create the fast device: {e}")),
        }
    }

    fn runtime_api(&self) -> i32 {
        self.avd().and_then(|a| library::avd_api(&a)).unwrap_or(DEFAULT_RUNTIME_API)
    }

    fn start_status_poller(&self) {
        let bus = self.bus.clone();
        let over = self.sdk_override.clone();
        std::thread::spawn(move || loop {
            let explicit = over.lock().ok().and_then(|g| g.clone());
            let sdk = find_sdk(explicit.as_deref());
            let mut st = RuntimeStatus { sdk: sdk.clone(), ..Default::default() };
            if let Some(root) = sdk {
                let s = Sdk { root };
                st.device = s.online_device();
                st.booted = st.device.as_deref().map_or(false, |d| s.boot_completed(d));
            }
            bus.send(Msg::Status(st));
            std::thread::sleep(Duration::from_secs(3));
        });
    }

    fn refresh_avds(&self) {
        let bus = self.bus.clone();
        if let Some(sdk) = self.sdk() {
            std::thread::spawn(move || bus.send(Msg::Avds(sdk.list_avds())));
        }
    }

    fn save(&mut self) {
        if let Err(e) = library::save_library(&self.library) {
            self.log(Level::Error, format!("could not save library: {e}"));
        }
    }

    // ---------------------------------------------------------------- jobs

    fn import(&mut self, paths: Vec<PathBuf>) {
        let snapshot = self.library.clone();
        let api = self.runtime_api();
        self.importing += 1;
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            for p in paths {
                bus.log(Level::Info, format!("Importing {}...", p.display()));
                let existing = |pkg: &str| snapshot.iter().find(|a| a.package == pkg).cloned();
                bus.send(Msg::Imported(library::import(&p, &existing, api)));
            }
            bus.send(Msg::ImportFinished);
        });
    }

    /// Run a job that needs the emulator. One at a time.
    fn runtime_job(&mut self, label: &str, pkg: Option<String>, f: impl FnOnce(&Sdk, &Bus) -> Result<JobOk, String> + Send + 'static) {
        if self.busy.is_some() {
            return;
        }
        let Some(sdk) = self.sdk() else {
            self.log(Level::Error, "No Android SDK found. Install Android Studio (with the Android Emulator), or pick the SDK folder in Settings.");
            return;
        };
        self.busy = Some(label.to_string());
        let bus = self.bus.clone();
        let label = label.to_string();
        std::thread::spawn(move || {
            let result = f(&sdk, &bus);
            bus.send(Msg::JobDone { label, result, pkg });
        });
    }

    fn ensure_device(sdk: &Sdk, avd: Option<&str>, no_quickboot: bool, bus: &Bus) -> Result<String, String> {
        if let Some(s) = sdk.online_device() {
            if sdk.boot_completed(&s) {
                return Ok(s);
            }
            bus.log(Level::Info, format!("{s} is still booting..."));
            return sdk.wait_boot(BOOT_TIMEOUT, |m| bus.log(Level::Info, m));
        }
        let avd = avd.ok_or("No Android device yet. Click \"Fast device\" to create one.")?;
        let fast = avd == avd::PLAYER_AVD;
        let mut flags: Vec<&str> = if fast { avd::PLAYER_AVD_FLAGS.to_vec() } else { Vec::new() };
        if fast && no_quickboot {
            flags.push("-no-snapshot");
        }
        let quick = fast && !no_quickboot && avd::avd_home().join(format!("{avd}.avd")).join("snapshots").join("default_boot").is_dir();
        bus.log(Level::Info, if quick {
            format!("Starting Android ({avd}) from its quick-boot snapshot...")
        } else {
            format!("Starting Android ({avd}). The first boot can take 1-3 minutes...")
        });
        let started = std::time::Instant::now();
        sdk.start_emulator(avd, &flags, &library::data_dir().join("emulator.log"))?;
        let serial = sdk.wait_boot(BOOT_TIMEOUT, |m| bus.log(Level::Info, m))?;
        bus.log(Level::Info, format!("Android booted in {} s", started.elapsed().as_secs()));
        Ok(serial)
    }

    fn start_runtime(&mut self) {
        let avd = self.avd();
        let no_qb = self.settings.quickboot_disabled;
        self.runtime_job("Starting Android", None, move |sdk, bus| {
            let s = Self::ensure_device(sdk, avd.as_deref(), no_qb, bus)?;
            Ok(JobOk { message: format!("Android is ready ({s})"), played: None, ..Default::default() })
        });
    }

    fn stop_runtime(&mut self) {
        let dev = self.status.device.clone();
        let no_qb = self.settings.quickboot_disabled;
        self.runtime_job("Stopping Android", None, move |sdk, bus| {
            let d = dev.ok_or("Android isn't running")?;
            let mut note = String::new();
            let mut disable = false;
            if !no_qb && sdk.running_avd(&d).as_deref() == Some(avd::PLAYER_AVD) {
                bus.log(Level::Info, "Saving the quick-boot snapshot...");
                match sdk.save_quickboot(&d, Duration::from_secs(30)) {
                    Ok(()) => note = " (quick-boot snapshot saved: next start takes seconds)".into(),
                    Err(e) => {
                        bus.log(Level::Warn, format!("Quick-boot snapshot failed ({e}). Turning quick boot off on this PC."));
                        // A half-written snapshot would roll the device back on the next
                        // start; delete it so the next start cold-boots from the real disk.
                        if sdk.emulator_count() <= 1 {
                            let _ = sdk.force_kill_qemu();
                            std::thread::sleep(Duration::from_secs(3));
                        }
                        let snap = avd::avd_home().join(format!("{}.avd", avd::PLAYER_AVD)).join("snapshots").join("default_boot");
                        let _ = std::fs::remove_dir_all(snap);
                        disable = true;
                        note = " (quick boot is now off: starts will cold-boot)".into();
                    }
                }
            }
            if disable {
                return Ok(JobOk { message: format!("Android stopped{note}"), disable_quickboot: true, ..Default::default() });
            }
            sdk.kill_emulator(&d)?;
            Ok(JobOk { message: format!("Android stopped{note}"), played: None, ..Default::default() })
        });
    }

    fn play(&mut self, app: LibApp, clean: bool) {
        let avd = self.avd();
        let no_qb = self.settings.quickboot_disabled;
        let pkg = app.package.clone();
        self.selected = Some(pkg.clone());
        self.runtime_job(&format!("Launching {}", app.label), Some(pkg), move |sdk, bus| {
            let serial = Self::ensure_device(sdk, avd.as_deref(), no_qb, bus)?;
            let installed = sdk.installed_version(&serial, &app.package);
            if clean {
                bus.log(Level::Warn, format!("Uninstalling the old {} (its data is erased)...", app.label));
                let _ = sdk.uninstall(&serial, &app.package);
            }
            if clean || installed != Some(app.version_code) {
                bus.log(Level::Info, format!("Installing {} {}...", app.label, app.version_name));
                sdk.install(&serial, &app.apk_paths())?;
                for o in &app.obbs {
                    bus.log(Level::Info, format!("Copying game data {}...", o.device_path));
                    sdk.push(&serial, &app.dir().join(&o.file), &o.device_path)?;
                }
            } else {
                bus.log(Level::Info, format!("{} {} is already installed", app.label, app.version_name));
            }
            let comp = sdk.launch(&serial, &app.package, app.launch_activity.as_deref())?;
            Ok(JobOk { message: format!("Playing {} - see the Android Emulator window ({comp})", app.label), played: Some((app.package.clone(), app.version_code)), ..Default::default() })
        });
    }

    /// Launch whatever version is already on the emulator, without installing.
    fn launch_installed(&mut self, app: LibApp) {
        let avd = self.avd();
        let no_qb = self.settings.quickboot_disabled;
        self.runtime_job(&format!("Launching {}", app.label), Some(app.package.clone()), move |sdk, bus| {
            let serial = Self::ensure_device(sdk, avd.as_deref(), no_qb, bus)?;
            let v = sdk.installed_version(&serial, &app.package).ok_or_else(|| format!("{} is not installed on the emulator", app.label))?;
            let comp = sdk.launch(&serial, &app.package, app.launch_activity.as_deref())?;
            Ok(JobOk { message: format!("Playing the installed {} (versionCode {v}) - see the Android Emulator window ({comp})", app.label), played: None, ..Default::default() })
        });
    }

    fn simple_job(&mut self, label: &str, pkg: String, f: fn(&Sdk, &str, &str) -> Result<(), String>, done: &'static str) {
        let dev = self.status.device.clone();
        self.runtime_job(label, Some(pkg.clone()), move |sdk, _| {
            let d = dev.ok_or("Android isn't running")?;
            f(sdk, &d, &pkg)?;
            Ok(JobOk { message: format!("{done}: {pkg}"), played: None, ..Default::default() })
        });
    }

    // ---------------------------------------------------------------- messages

    fn pump(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Log(l, s) => self.log(l, s),
                Msg::Status(s) => {
                    if s.sdk.is_some() && self.status.sdk.is_none() && self.avds.is_empty() {
                        self.status = s;
                        self.refresh_avds();
                    } else {
                        self.status = s;
                    }
                }
                Msg::Avds(a) => self.avds = a,
                Msg::ImportFinished => self.importing = self.importing.saturating_sub(1),
                Msg::Imported(Err(e)) => self.log(Level::Error, format!("Import failed: {e}")),
                Msg::Imported(Ok(Imported::Added(app))) => {
                    self.log(Level::Ok, format!("Added {} {} to the library", app.label, app.version_name));
                    self.selected = Some(app.package.clone());
                    self.library.push(app);
                    self.library.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
                    self.save();
                }
                Msg::Imported(Ok(Imported::Update { staging, app, report, old_version })) => {
                    if report.verdict == Verdict::Ok {
                        self.apply_update(staging, app);
                    } else {
                        self.pending.push(PendingUpdate { staging, app, report, old_version });
                    }
                }
                Msg::JobDone { label, result, pkg } => {
                    self.busy = None;
                    match result {
                        Ok(ok) => {
                            if ok.disable_quickboot {
                                self.settings.quickboot_disabled = true;
                                let _ = library::save_settings(&self.settings);
                            }
                            if let Some((p, vc)) = ok.played {
                                if let Some(a) = self.library.iter_mut().find(|a| a.package == p) {
                                    a.installed_version = Some(vc);
                                    a.last_played = Some(library::now());
                                }
                                self.save();
                            }
                            self.log(Level::Ok, ok.message);
                        }
                        Err(e) => {
                            if let (true, Some(p)) = (needs_clean_reinstall(&e), pkg) {
                                self.clean_offer = Some((p, e.clone()));
                            }
                            self.log(Level::Error, format!("{label} failed: {e}"));
                        }
                    }
                }
            }
        }
    }

    fn apply_update(&mut self, staging: PathBuf, app: LibApp) {
        match library::commit(&staging, &app) {
            Ok(()) => {
                self.icons.retain(|k, _| !k.starts_with(&format!("{}#", app.package)));
                self.log(Level::Ok, format!("Updated {} to {}", app.label, app.version_name));
                self.selected = Some(app.package.clone());
                if let Some(slot) = self.library.iter_mut().find(|a| a.package == app.package) {
                    *slot = app;
                } else {
                    self.library.push(app);
                }
                self.save();
            }
            Err(e) => {
                library::discard(&staging);
                self.log(Level::Error, e);
            }
        }
    }

    fn icon(&mut self, ctx: &egui::Context, app: &LibApp) -> egui::TextureId {
        let key = format!("{}#{}", app.package, app.version_code);
        if !self.icons.contains_key(&key) {
            let tex = std::fs::read(app.icon_path()).ok().and_then(|b| rgba_texture(ctx, &key, &b)).unwrap_or_else(|| self.placeholder.clone());
            self.icons.insert(key.clone(), tex);
        }
        self.icons[&key].id()
    }

    fn pick_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .set_title("Import Android apps")
            .add_filter("Android apps (*.apk, *.xapk, *.apks)", &["apk", "xapk", "apks"])
            .add_filter("All files", &["*"])
            .pick_files()
        {
            self.import(files);
        }
    }

    // ---------------------------------------------------------------- UI

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top").exact_height(56.0).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                let logo = self.placeholder.id();
                ui.add(egui::Image::new((logo, Vec2::splat(32.0))));
                ui.label(RichText::new("ApkStart Player").size(20.0).strong());
                ui.add_space(16.0);
                if ui.add_enabled(true, egui::Button::new(RichText::new("+  Import app").strong()).min_size(Vec2::new(120.0, 30.0))).clicked() {
                    self.pick_files();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let running = self.status.device.is_some();
                    let idle = self.busy.is_none();
                    if running {
                        if ui.add_enabled(idle, egui::Button::new("Stop Android")).clicked() {
                            self.stop_runtime();
                        }
                    } else if ui.add_enabled(idle && self.status.sdk.is_some(), egui::Button::new("Start Android")).clicked() {
                        self.start_runtime();
                    }
                    if self.status.sdk.is_some() {
                        let has_fast = self.avds.iter().any(|a| a == avd::PLAYER_AVD);
                        ui.menu_button("\u{2699}", |ui| {
                            if ui.add_enabled(idle, egui::Button::new(if has_fast { "Rebuild fast device (erases apps on it)" } else { "Create fast device" })).clicked() {
                                self.create_fast_device(has_fast);
                                ui.close_menu();
                            }
                            let mut qb = !self.settings.quickboot_disabled;
                            if ui.checkbox(&mut qb, "Quick boot for the fast device").on_hover_text("Resume from a snapshot in seconds. Turned off automatically if saving a snapshot hangs on this PC.").changed() {
                                self.settings.quickboot_disabled = !qb;
                                let _ = library::save_settings(&self.settings);
                            }
                            if ui.button("Open library folder").clicked() {
                                let _ = std::process::Command::new("explorer").arg(library::data_dir()).spawn();
                                ui.close_menu();
                            }
                        });
                        if !has_fast
                            && ui
                                .add_enabled(idle, egui::Button::new(RichText::new("\u{26A1} Fast device").strong().color(Color32::BLACK)).fill(AMBER))
                                .on_hover_text("Create a tuned Android device: GPU rendering, 720x1600, more RAM, quick boot")
                                .clicked()
                        {
                            self.create_fast_device(false);
                        }
                    }
                    if !self.avds.is_empty() {
                        let current = self.avd().unwrap_or_default();
                        let mut chosen = current.clone();
                        let shown = |a: &str| if a == avd::PLAYER_AVD { "\u{26A1} Fast device".to_string() } else { a.to_string() };
                        egui::ComboBox::from_id_salt("avd").selected_text(shown(&chosen)).width(150.0).show_ui(ui, |ui| {
                            for a in &self.avds {
                                ui.selectable_value(&mut chosen, a.clone(), shown(a));
                            }
                        });
                        if chosen != current {
                            self.settings.avd = Some(chosen);
                            let _ = library::save_settings(&self.settings);
                        }
                    }
                    let (color, text) = match (&self.status.sdk, &self.status.device, self.status.booted) {
                        (None, _, _) => (RED, "No Android SDK".to_string()),
                        (_, Some(d), true) => (GREEN, format!("Android ready  {d}")),
                        (_, Some(_), false) => (AMBER, "Android booting...".to_string()),
                        (_, None, _) if self.busy.as_deref() == Some("Starting Android") => (AMBER, "Starting Android...".into()),
                        _ => (Color32::GRAY, "Android stopped".to_string()),
                    };
                    ui.label(RichText::new(text).color(color));
                    ui.label(RichText::new("\u{25CF}").color(color));
                    if self.status.sdk.is_none() && ui.button("Choose SDK folder...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().set_title("Android SDK folder").pick_folder() {
                            self.settings.sdk_path = Some(d.clone());
                            if let Ok(mut g) = self.sdk_override.lock() {
                                *g = Some(d);
                            }
                            let _ = library::save_settings(&self.settings);
                            self.refresh_avds();
                        }
                    }
                });
            });
        });
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom").resizable(false).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(b) = &self.busy {
                    ui.add(egui::Spinner::new());
                    ui.label(format!("{b}..."));
                } else if self.importing > 0 {
                    ui.add(egui::Spinner::new());
                    ui.label("Importing...");
                } else if let Some((l, s)) = self.logs.last() {
                    ui.label(RichText::new(s).color(level_color(*l, ui)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.toggle_value(&mut self.show_log, "Log");
                });
            });
            if self.show_log {
                egui::ScrollArea::vertical().max_height(170.0).stick_to_bottom(true).show(ui, |ui| {
                    for (l, s) in &self.logs {
                        ui.label(RichText::new(s).monospace().color(level_color(*l, ui)));
                    }
                });
            }
        });
    }

    fn details(&mut self, ctx: &egui::Context) {
        let Some(app) = self.selected.as_ref().and_then(|p| self.library.iter().find(|a| &a.package == p)).cloned() else { return };
        egui::SidePanel::right("details").resizable(true).default_width(330.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let id = self.icon(ctx, &app);
                    ui.add(egui::Image::new((id, Vec2::splat(56.0))));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&app.label).size(18.0).strong());
                        ui.label(RichText::new(&app.package).weak());
                    });
                });
                ui.add_space(6.0);
                let idle = self.busy.is_none();
                ui.horizontal(|ui| {
                    if ui.add_enabled(idle, egui::Button::new(RichText::new("\u{25B6}  Play").strong().color(Color32::BLACK)).fill(GREEN).min_size(Vec2::new(110.0, 32.0))).clicked() {
                        self.play(app.clone(), false);
                    }
                    let running = self.status.device.is_some();
                    if ui.add_enabled(idle && running, egui::Button::new("Stop app")).clicked() {
                        self.simple_job("Stopping app", app.package.clone(), |s, d, p| s.force_stop(d, p), "Stopped");
                    }
                });
                ui.separator();
                egui::Grid::new("facts").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(RichText::new(k).weak());
                        ui.label(v);
                        ui.end_row();
                    };
                    row(ui, "Version", format!("{} ({})", app.version_name, app.version_code));
                    row(ui, "Android", format!("min API {} / target {}", app.min_sdk, app.target_sdk));
                    row(ui, "Size", apkstart::diff::human(app.size_bytes));
                    row(ui, "Files", format!("{} APK(s){}", app.apks.len(), if app.obbs.is_empty() { String::new() } else { format!(", {} OBB", app.obbs.len()) }));
                    row(ui, "Native code", match native_support(&app.abis) {
                        NativeSupport::None => "none (runs anywhere)".into(),
                        NativeSupport::X86 => "x86 (native speed)".into(),
                        NativeSupport::ArmOnly => "ARM only (translated)".into(),
                        NativeSupport::Other => app.abis.join(", "),
                    });
                    row(ui, "Installed", match app.installed_version {
                        Some(v) if v == app.version_code => "yes".into(),
                        Some(v) => format!("older ({v}), updates on Play"),
                        None => "on first Play".into(),
                    });
                    row(ui, "Signed by", app.signer.as_ref().map_or("unsigned".into(), |s| format!("{}...{}", &s[..8], if app.debug_signed { " (debug key)" } else { "" })));
                    row(ui, "From", app.source_name.clone());
                });
                if native_support(&app.abis) == NativeSupport::ArmOnly {
                    ui.add_space(4.0);
                    ui.label(RichText::new("ARM-only app: it runs through the emulator's ARM translation, which is slower and not available in every system image.").color(AMBER).small());
                }
                ui.separator();
                let mut perms: Vec<(Risk, &str, &str)> = app.permissions.iter().map(|p| {
                    let (r, g) = classify(p);
                    (r, p.as_str(), g)
                }).collect();
                perms.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
                let risky = perms.iter().filter(|p| p.0 != Risk::Normal).count();
                ui.label(RichText::new(format!("Permissions ({}, {} sensitive)", perms.len(), risky)).strong());
                ui.label(RichText::new("All are granted automatically when the app is installed.").small().weak());
                for (r, p, g) in perms {
                    let short = p.strip_prefix("android.permission.").unwrap_or(p);
                    let (c, tag) = match r {
                        Risk::Dangerous => (RED, format!("  {g}")),
                        Risk::Special => (AMBER, format!("  {g}")),
                        Risk::Normal => (ui.visuals().weak_text_color(), String::new()),
                    };
                    ui.label(RichText::new(format!("{short}{tag}")).color(c).small());
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let running = self.status.device.is_some();
                    if ui.add_enabled(idle && running, egui::Button::new("Uninstall from Android")).clicked() {
                        self.simple_job("Uninstalling", app.package.clone(), |s, d, p| s.uninstall(d, p), "Uninstalled");
                        if let Some(a) = self.library.iter_mut().find(|a| a.package == app.package) {
                            a.installed_version = None;
                        }
                        self.save();
                    }
                    if ui.button("Remove from library").clicked() {
                        match library::remove(&app) {
                            Ok(()) => {
                                self.library.retain(|a| a.package != app.package);
                                self.selected = None;
                                self.save();
                                self.log(Level::Info, format!("Removed {} from the library", app.label));
                            }
                            Err(e) => self.log(Level::Error, format!("could not remove: {e}")),
                        }
                    }
                    if ui.button("Open folder").clicked() {
                        let _ = std::process::Command::new("explorer").arg(app.dir()).spawn();
                    }
                });
            });
        });
    }

    fn grid(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.library.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.25);
                    ui.add(egui::Image::new((self.placeholder.id(), Vec2::splat(96.0))));
                    ui.add_space(12.0);
                    ui.label(RichText::new("Drop an Android app here").size(22.0).strong());
                    ui.label(RichText::new(".apk, .xapk or .apks").weak());
                    ui.add_space(12.0);
                    if ui.add(egui::Button::new(RichText::new("Browse...").size(16.0)).min_size(Vec2::new(140.0, 36.0))).clicked() {
                        self.pick_files();
                    }
                });
                return;
            }
            ui.add_space(6.0);
            ui.label(RichText::new(format!("Library ({})", self.library.len())).size(16.0).strong());
            ui.add_space(6.0);
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(12.0, 12.0);
                    let apps = self.library.clone();
                    for app in apps {
                        self.card(ui, ctx, &app);
                    }
                });
            });
        });
    }

    fn card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, app: &LibApp) {
        let selected = self.selected.as_deref() == Some(app.package.as_str());
        let fill = if selected { Color32::from_rgb(38, 56, 48) } else { ui.visuals().faint_bg_color };
        let icon = self.icon(ctx, app);
        let idle = self.busy.is_none();
        egui::Frame::group(ui.style()).fill(fill).inner_margin(10.0).show(ui, |ui| {
            ui.set_width(150.0);
            ui.vertical_centered(|ui| {
                if ui.add(egui::Button::image(egui::Image::new((icon, Vec2::splat(72.0)))).frame(false)).on_hover_text("Details").clicked() {
                    self.selected = Some(app.package.clone());
                }
                let label: String = app.label.chars().take(22).collect();
                if ui.add(egui::Label::new(RichText::new(label).strong()).sense(egui::Sense::click())).clicked() {
                    self.selected = Some(app.package.clone());
                }
                ui.label(RichText::new(format!("v{}", app.version_name)).small().weak());
                ui.add_space(4.0);
                let playing_this = self.busy.as_deref().map_or(false, |b| b.ends_with(&app.label));
                let text = if playing_this { "Starting..." } else { "\u{25B6}  Play" };
                if ui.add_enabled(idle, egui::Button::new(RichText::new(text).strong().color(Color32::BLACK)).fill(GREEN).min_size(Vec2::new(120.0, 28.0))).clicked() {
                    self.play(app.clone(), false);
                }
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(p) = self.pending.first() {
            let mut decision: Option<bool> = None;
            egui::Window::new("Update check").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(520.0).show(ctx, |ui| {
                ui.label(RichText::new(format!("{}: {} -> {} ({})", p.app.label, p.old_version, p.app.version_name, p.app.version_code)).strong());
                let (c, v) = match p.report.verdict {
                    Verdict::Blocked => (RED, "This update can't be installed over the current one as is."),
                    Verdict::Review => (AMBER, "This update installs, but check these changes:"),
                    Verdict::Ok => (GREEN, "Safe update."),
                };
                ui.label(RichText::new(v).color(c));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for f in p.report.findings.iter().filter(|f| f.severity != Severity::Info) {
                        let col = if f.severity == Severity::Blocker { RED } else { AMBER };
                        ui.label(RichText::new(format!("\u{2022} {}", f.message)).color(col));
                    }
                });
                if p.report.verdict == Verdict::Blocked {
                    ui.label(RichText::new("If you replace it anyway, Play will offer a clean reinstall, which erases the app's data.").small().weak());
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Replace in library").strong()).clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Keep current version").clicked() {
                        decision = Some(false);
                    }
                });
            });
            if let Some(d) = decision {
                let p = self.pending.remove(0);
                if d {
                    self.apply_update(p.staging, p.app);
                } else {
                    library::discard(&p.staging);
                    self.log(Level::Info, format!("Kept {} {}", p.app.label, p.old_version));
                }
            }
        }

        if let Some((pkg, err)) = self.clean_offer.clone() {
            let mut close = false;
            egui::Window::new("Install failed").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(err.as_str());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if err.contains("INSTALL_FAILED_VERSION_DOWNGRADE") && ui.add(egui::Button::new(RichText::new("\u{25B6}  Play the installed (newer) version").strong().color(Color32::BLACK)).fill(GREEN)).clicked() {
                        if let Some(app) = self.library.iter().find(|a| a.package == pkg).cloned() {
                            self.launch_installed(app);
                        }
                        close = true;
                    }
                    if ui.button(RichText::new("Reinstall clean (erases app data)").color(RED)).clicked() {
                        if let Some(app) = self.library.iter().find(|a| a.package == pkg).cloned() {
                            self.play(app, true);
                        }
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.clean_offer = None;
            }
        }
    }

    fn drag_and_drop(&mut self, ctx: &egui::Context) {
        let (hovering, dropped): (bool, Vec<PathBuf>) = ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect()));
        if hovering {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(190));
            painter.text(screen.center(), egui::Align2::CENTER_CENTER, "Drop to import", egui::FontId::proportional(28.0), GREEN);
        }
        if !dropped.is_empty() {
            self.import(dropped);
        }
    }
}

fn level_color(l: Level, ui: &egui::Ui) -> Color32 {
    match l {
        Level::Info => ui.visuals().text_color(),
        Level::Ok => GREEN,
        Level::Warn => AMBER,
        Level::Error => RED,
    }
}

impl eframe::App for PlayerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        self.top_bar(ctx);
        self.bottom_bar(ctx);
        self.details(ctx);
        self.grid(ctx);
        self.dialogs(ctx);
        self.drag_and_drop(ctx);
        if self.busy.is_some() || self.importing > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

fn main() -> eframe::Result {
    let _ = std::fs::create_dir_all(library::data_dir());
    // Headless: `ApkStart Player.exe --create-fast-device [--rebuild]` builds the
    // tuned AVD and exits (for scripts/installers). The result goes to player.log.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--create-fast-device") {
        let settings = library::load_settings();
        let msg = match find_sdk(settings.sdk_path.as_deref()) {
            None => "create-fast-device: no Android SDK found".to_string(),
            Some(root) => match avd::create(&root, avd::PLAYER_AVD, args.iter().any(|a| a == "--rebuild")) {
                Ok((img, p)) => format!(
                    "create-fast-device: created {} on {} ({}x{} @{}dpi, {} MB, {} cores, gpu {})",
                    avd::PLAYER_AVD, img.describe(), p.width, p.height, p.density, p.ram_mb, p.cores, p.gpu_mode
                ),
                Err(e) => format!("create-fast-device: failed: {e}"),
            },
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(library::data_dir().join("player.log")) {
            let _ = writeln!(f, "{} {msg}", library::now());
        }
        std::process::exit(if msg.contains("failed") || msg.contains("no Android") { 1 } else { 0 });
    }
    let initial: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).filter(|p| p.is_file()).collect();
    let icon = image::load_from_memory(&apkstart::icon::draw_app_icon(64)).map(|i| i.to_rgba8()).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ApkStart Player")
        .with_inner_size([1040.0, 680.0])
        .with_min_inner_size([720.0, 460.0])
        .with_drag_and_drop(true);
    if let Some(i) = icon {
        viewport = viewport.with_icon(egui::IconData { width: i.width(), height: i.height(), rgba: i.into_raw() });
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("ApkStart Player", options, Box::new(move |cc| Ok(Box::new(PlayerApp::new(cc, initial)))))
}
