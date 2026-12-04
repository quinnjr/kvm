//! The desktop-app side both programs share (kvm-client compiles this same
//! file via `#[path]`): look and feel, the activity log, problems to show,
//! the tray icon (Windows), keeping to a single running copy, and starting
//! at sign-in.
#![allow(dead_code)] // each program uses a different part

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Ui};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const ACCENT: Color32 = Color32::from_rgb(0x3b, 0x82, 0xf6);
pub const GOOD: Color32 = Color32::from_rgb(0x22, 0xc5, 0x5e);
pub const WARN: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
pub const BAD: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);
pub const IDLE: Color32 = Color32::from_rgb(0x94, 0xa3, 0xb8);

const ICON_PNG: &[u8] = include_bytes!("../../packaging/icons/kvm-256.png");

/// Set by the tray or a second launch: bring the window back.
pub static SHOW: AtomicBool = AtomicBool::new(false);
/// Set by the tray: quit (the app gets a chance to clean up first).
pub static QUIT: AtomicBool = AtomicBool::new(false);

static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Redraws the window soon; callable from any thread.
pub fn repaint() {
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------- activity

#[derive(Clone, Copy, PartialEq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone)]
pub struct Entry {
    pub when: Instant,
    pub level: Level,
    pub text: String,
}

static LOG: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

/// Adds a line to the activity list (and stderr, for whoever started us
/// from a terminal). Never call this from an input hook: it takes a lock.
pub fn log(level: Level, text: impl Into<String>) {
    let text = text.into();
    // Printed from a thread of its own, so a paused terminal never stalls
    // the caller.
    static PRINT: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
    let print = PRINT.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        thread::spawn(move || rx.into_iter().for_each(|line| eprintln!("{line}")));
        Mutex::new(tx)
    });
    let _ = print.lock().unwrap().send(text.clone());
    let mut log = LOG.lock().unwrap();
    log.push_front(Entry {
        when: Instant::now(),
        level,
        text,
    });
    log.truncate(200);
    drop(log);
    repaint();
}

pub fn info(text: impl Into<String>) {
    log(Level::Info, text);
}

pub fn warn(text: impl Into<String>) {
    log(Level::Warn, text);
}

pub fn error(text: impl Into<String>) {
    log(Level::Error, text);
}

/// Newest first.
pub fn entries() -> Vec<Entry> {
    LOG.lock().unwrap().iter().cloned().collect()
}

// ---------------------------------------------------------------- problems

/// Something the user has to fix before the program can do its job.
#[derive(Clone, PartialEq)]
pub struct Problem {
    pub title: String,
    pub detail: String,
    /// Shown in a copyable box, e.g. commands to run.
    pub commands: Option<String>,
}

static PROBLEMS: Mutex<BTreeMap<&'static str, Problem>> = Mutex::new(BTreeMap::new());

/// Shows (Some) or clears (None) the problem with this key.
pub fn set_problem(key: &'static str, problem: Option<Problem>) {
    let mut problems = PROBLEMS.lock().unwrap();
    let changed = match &problem {
        Some(p) => problems.insert(key, p.clone()).as_ref() != Some(p),
        None => problems.remove(key).is_some(),
    };
    drop(problems);
    if changed {
        if let Some(p) = problem {
            error(p.title);
        }
        repaint();
    }
}

pub fn has_problem(key: &str) -> bool {
    PROBLEMS.lock().unwrap().contains_key(key)
}

/// The keyring couldn't be read: until it can, the password isn't known and
/// mustn't be saved over.
pub fn keyring_problem(why: String) -> Problem {
    Problem {
        title: "Can't read the saved password".into(),
        detail: format!(
            "{why}. Once the keyring is available, press \"Try again\" under Settings."
        ),
        commands: None,
    }
}

/// While the keyring can't be read: a note and a "Try again" button (true
/// when pressed). Saving stays off, so the real password isn't overwritten.
pub fn keyring_retry(ui: &mut Ui) -> bool {
    if !has_problem("keyring") {
        return false;
    }
    ui.label(RichText::new("Saving is off until the saved password can be read.").color(WARN));
    ui.button("Try again").clicked()
}

/// Tells the user why we're stopping (a message box on Windows, where
/// there's no console), then exits.
pub fn fatal(message: &str) -> ! {
    eprintln!("{message}");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use winapi::um::winuser::{MB_ICONERROR, MB_OK, MessageBoxW};
        let wide =
            |s: &str| -> Vec<u16> { std::ffi::OsStr::new(s).encode_wide().chain([0]).collect() };
        let (text, title) = (wide(message), wide("KVM"));
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }
    std::process::exit(1)
}

pub fn problems() -> Vec<Problem> {
    PROBLEMS.lock().unwrap().values().cloned().collect()
}

// ---------------------------------------------------------------- the look

/// Window options shared by both programs.
pub fn options(app_id: &str, mut size: [f32; 2], background: bool) -> eframe::NativeOptions {
    // Debug builds: KVM_WINDOW_HEIGHT=<px> to see more at once.
    if let Some(h) = std::env::var("KVM_WINDOW_HEIGHT")
        .ok()
        .filter(|_| cfg!(debug_assertions))
        .and_then(|h| h.parse().ok())
    {
        size[1] = h;
    }
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).expect("window icon image");
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id(app_id)
            .with_inner_size(size)
            .with_min_inner_size([420.0, 460.0])
            .with_icon(icon)
            // Started at sign-in on Windows: straight to the tray.
            .with_visible(!(background && cfg!(windows))),
        ..Default::default()
    }
}

/// One-time setup when the window opens: theme, and remembering the context
/// so other threads can ask for a redraw.
pub fn setup(ctx: &egui::Context) -> egui::TextureHandle {
    let _ = CTX.set(ctx.clone());
    ctx.all_styles_mut(|style| {
        use egui::{FontFamily::Proportional, FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, Proportional)),
            (TextStyle::Body, FontId::new(14.0, Proportional)),
            (TextStyle::Button, FontId::new(14.0, Proportional)),
            (TextStyle::Small, FontId::new(11.5, Proportional)),
            (
                TextStyle::Monospace,
                FontId::new(13.0, egui::FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        let dark = style.visuals.dark_mode;
        let v = &mut style.visuals;
        v.panel_fill = Color32::from_gray(if dark { 22 } else { 241 });
        v.window_fill = v.panel_fill;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = ACCENT;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
            &mut v.widgets.noninteractive,
        ] {
            w.corner_radius = CornerRadius::same(6);
        }
    });
    let png = eframe::icon_data::from_png_bytes(ICON_PNG).expect("icon image");
    let image =
        egui::ColorImage::from_rgba_unmultiplied([png.width as _, png.height as _], &png.rgba);
    ctx.load_texture("kvm-icon", image, egui::TextureOptions::LINEAR)
}

/// Muted text color for labels and hints.
pub fn muted(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_gray(150)
    } else {
        Color32::from_gray(105)
    }
}

/// A rounded panel with an optional small caption.
pub fn card<R>(ui: &mut Ui, caption: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let dark = ui.visuals().dark_mode;
    egui::Frame::new()
        .fill(Color32::from_gray(if dark { 32 } else { 255 }))
        .stroke(Stroke::new(
            1.0,
            Color32::from_gray(if dark { 44 } else { 226 }),
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !caption.is_empty() {
                ui.label(
                    RichText::new(caption.to_uppercase())
                        .small()
                        .strong()
                        .color(muted(ui)),
                );
                ui.add_space(2.0);
            }
            add(ui)
        })
        .inner
}

/// A colored dot and text on a tinted background.
pub fn pill(ui: &mut Ui, text: &str, color: Color32) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(13.5), color);
    let size = egui::vec2(galley.size().x + 34.0, 26.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(13), color.gamma_multiply(0.16));
    painter.circle_filled(egui::pos2(rect.left() + 14.0, rect.center().y), 4.0, color);
    painter.galley(
        egui::pos2(rect.left() + 24.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
}

/// The icon, the program's name and a line about it, and its status.
pub fn header(
    ui: &mut Ui,
    icon: &egui::TextureHandle,
    title: &str,
    subtitle: &str,
    status: (&str, Color32),
) {
    ui.horizontal(|ui| {
        ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(44.0, 44.0)));
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.heading(RichText::new(title).strong());
            ui.label(RichText::new(subtitle).color(muted(ui)));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            pill(ui, status.0, status.1);
        });
    });
}

/// Problems the user needs to fix, as red cards at the top.
pub fn problem_cards(ui: &mut Ui) {
    for p in problems() {
        egui::Frame::new()
            .fill(BAD.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, BAD.gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(&p.title).strong().color(BAD));
                ui.label(&p.detail);
                if let Some(cmds) = &p.commands {
                    egui::Frame::new()
                        .fill(ui.visuals().extreme_bg_color)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(cmds).monospace());
                        });
                    if ui.button("Copy commands").clicked() {
                        ui.ctx().copy_text(cmds.clone());
                    }
                }
            });
    }
}

/// A password box with a Show/Hide toggle.
pub fn password(ui: &mut Ui, value: &mut String, shown: &mut bool) -> egui::Response {
    ui.horizontal(|ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(value)
                .password(!*shown)
                .desired_width(ui.available_width() - 64.0),
        );
        if ui
            .add_sized(
                [56.0, 28.0],
                egui::Button::new(if *shown { "Hide" } else { "Show" }),
            )
            .clicked()
        {
            *shown = !*shown;
        }
        edit
    })
    .inner
}

/// The main action of a card: filled with the accent color when enabled.
pub fn primary(ui: &mut Ui, enabled: bool, label: &str) -> bool {
    let button = if enabled {
        egui::Button::new(RichText::new(label).color(Color32::WHITE).strong()).fill(ACCENT)
    } else {
        egui::Button::new(label)
    };
    ui.add_enabled(enabled, button).clicked()
}

/// A two-option switch drawn as one segmented control.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for &(option, label) in options {
            let on = *value == option;
            let mut button = egui::Button::new(if on {
                RichText::new(label).color(Color32::WHITE).strong()
            } else {
                RichText::new(label)
            })
            .min_size(egui::vec2(96.0, 28.0));
            if on {
                button = button.fill(ACCENT);
            }
            if ui.add(button).clicked() && !on {
                *value = option;
                changed = true;
            }
        }
    });
    changed
}

/// The activity list, newest first.
pub fn activity(ui: &mut Ui) {
    let entries = entries();
    egui::CollapsingHeader::new(
        RichText::new(format!("ACTIVITY ({})", entries.len()))
            .small()
            .strong()
            .color(muted(ui)),
    )
    .id_salt("activity")
    .default_open(false)
    .show(ui, |ui| {
        if entries.is_empty() {
            ui.label(RichText::new("Nothing yet.").color(muted(ui)));
        }
        egui::ScrollArea::vertical()
            .max_height(180.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new("activity-grid")
                    .num_columns(2)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        for e in &entries {
                            ui.label(RichText::new(ago(e.when)).small().color(muted(ui)));
                            let text = RichText::new(&e.text);
                            ui.label(match e.level {
                                Level::Info => text,
                                Level::Warn => text.color(WARN),
                                Level::Error => text.color(BAD),
                            });
                            ui.end_row();
                        }
                    });
            });
    });
    // Keep the times fresh.
    ui.ctx().request_repaint_after(Duration::from_secs(30));
}

/// "just now", "5 min ago", "2 h ago".
pub fn ago(when: Instant) -> String {
    let s = when.elapsed().as_secs();
    match s {
        0..=44 => "just now".into(),
        45..=3599 => format!("{} min ago", s.div_ceil(60).max(1)),
        _ => format!("{} h ago", s / 3600),
    }
}

/// "for 5 min", "for 2 h 10 min".
pub fn duration(since: Instant) -> String {
    let m = since.elapsed().as_secs() / 60;
    match m {
        0 => "less than a minute".into(),
        1..=59 => format!("{m} min"),
        _ => format!("{} h {} min", m / 60, m % 60),
    }
}

/// A fresh random password that's easy to type: 3 groups of 5 letters and
/// digits (about 74 bits).
pub fn generate_password() -> String {
    const CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut out = String::new();
    while out.len() < 17 {
        let mut b = [0u8; 1];
        getrandom::fill(&mut b).expect("OS random number generator");
        // 248 = 8 * 31: below it, every character is equally likely.
        if b[0] < 248 {
            if out.len() == 5 || out.len() == 11 {
                out.push('-');
            }
            out.push(CHARS[(b[0] % 31) as usize] as char);
        }
    }
    out
}

// ---------------------------------------------------------------- the window

/// Per-frame window handling: comes back when asked (tray, second launch),
/// and on Windows closing only hides it to the tray. Returns true when the
/// app should quit (the tray's Quit); the app cleans up, then calls `quit`.
pub fn window_logic(ctx: &egui::Context) -> bool {
    if SHOW.swap(false, Ordering::Relaxed) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
    if cfg!(windows) && ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            info("still running in the tray: right-click its icon to quit");
        }
    }
    QUIT.load(Ordering::Relaxed)
}

/// What closing does, and a Quit button.
pub fn footer(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let text = if cfg!(windows) {
            "Closing this window keeps it running in the tray."
        } else {
            "Closing this window stops it."
        };
        ui.label(RichText::new(text).small().color(muted(ui)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Quit").clicked() {
                QUIT.store(true, Ordering::Relaxed);
                ui.ctx().request_repaint();
            }
        });
    });
}

pub fn quit() -> ! {
    std::process::exit(0)
}

/// Launched at sign-in: on Linux (no tray) start minimized.
pub fn start_minimized(ctx: &egui::Context, background: bool) {
    if background && !cfg!(windows) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

/// Debug builds only: KVM_SCREENSHOT=<file> saves the window (raw RGBA after
/// a "width height" line) after KVM_SCREENSHOT_DELAY seconds (default 1),
/// then exits.
#[cfg(debug_assertions)]
pub fn debug_screenshot(ctx: &egui::Context) {
    static START: OnceLock<Instant> = OnceLock::new();
    static TAKEN: AtomicBool = AtomicBool::new(false);
    let Some(path) = std::env::var_os("KVM_SCREENSHOT") else {
        return;
    };
    let delay: f64 = std::env::var("KVM_SCREENSHOT_DELAY")
        .ok()
        .and_then(|d| d.parse().ok())
        .unwrap_or(1.0);
    let start = *START.get_or_init(|| {
        // KVM_SELFTEST_HIDE: hide the window at once, and have another
        // thread bring it back the way the tray does, before the shot.
        if std::env::var_os("KVM_SELFTEST_HIDE").is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(1500));
                SHOW.store(true, Ordering::Relaxed);
                repaint();
            });
        }
        Instant::now()
    });
    if start.elapsed().as_secs_f64() >= delay && !TAKEN.swap(true, Ordering::Relaxed) {
        ctx.request_screenshot(move |image| {
            let mut out = format!("{} {}\n", image.width(), image.height()).into_bytes();
            for px in image.pixels() {
                out.extend_from_slice(&px.to_array());
            }
            std::fs::write(&path, out).expect("write screenshot");
            std::process::exit(0);
        });
    }
    ctx.request_repaint_after(Duration::from_millis(100));
}

#[cfg(not(debug_assertions))]
pub fn debug_screenshot(_ctx: &egui::Context) {}

/// Debug builds only: KVM_DEBUG_PASSWORD stands in for the keyring, so the
/// app can be tried where there is none.
pub fn debug_password() -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var("KVM_DEBUG_PASSWORD").ok()
    } else {
        None
    }
}

// ---------------------------------------------------------------- one copy

/// Makes this the only running copy of `name`, listening on a fixed local
/// port. If another copy already runs, asks it to show its window and
/// returns false.
pub fn single_instance(name: &str, port: u16) -> bool {
    let hello = format!("{name}\n");
    if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.write_all(hello.as_bytes());
                SHOW.store(true, Ordering::Relaxed);
                repaint();
            }
        });
        return true;
    }
    // Something holds the port: if it's us, it answers with our name.
    let Ok(mut stream) =
        TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1))
    else {
        return true;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let mut reply = vec![0; hello.len()];
    !(stream.read_exact(&mut reply).is_ok() && reply == hello.as_bytes())
}

// ---------------------------------------------------------------- sign-in

/// Starts this program (with --background) when the user signs in?
pub fn autostart(name: &str) -> bool {
    autostart::enabled(name)
}

pub fn set_autostart(name: &str, on: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    autostart::set(name, &exe, on)
}

#[cfg(windows)]
mod autostart {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use winapi::shared::winerror::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use winapi::um::winnt::REG_SZ;
    use winapi::um::winreg::{
        HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    pub fn enabled(name: &str) -> bool {
        let (key, value) = (wide(RUN), wide(name));
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        status == ERROR_SUCCESS as i32
    }

    pub fn set(name: &str, exe: &Path, on: bool) -> Result<(), String> {
        let (key, value) = (wide(RUN), wide(name));
        let status = if on {
            let command = wide(&format!("\"{}\" --background", exe.display()));
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    value.as_ptr(),
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                )
            }
        } else {
            match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) } {
                s if s == ERROR_FILE_NOT_FOUND as i32 => ERROR_SUCCESS as i32,
                s => s,
            }
        };
        if status == ERROR_SUCCESS as i32 {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(status).to_string())
        }
    }
}

#[cfg(not(windows))]
mod autostart {
    use std::path::{Path, PathBuf};

    /// ~/.config/autostart/<name>.desktop (the XDG autostart spec).
    fn file(name: &str) -> Option<PathBuf> {
        let var = |v| std::env::var_os(v).filter(|v| !v.is_empty());
        let base = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("autostart").join(format!("{name}.desktop")))
    }

    pub fn enabled(name: &str) -> bool {
        file(name).is_some_and(|f| f.exists())
    }

    /// One argument of a desktop entry's Exec key. The spec quotes it (with
    /// backslashes before " ` $ \\), escapes the whole value as a string
    /// (doubling backslashes again) and reserves % for field codes.
    pub(super) fn exec_arg(arg: &str) -> String {
        let mut quoted = String::from("\"");
        for c in arg.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted.replace('\\', "\\\\").replace('%', "%%")
    }

    pub fn set(name: &str, exe: &Path, on: bool) -> Result<(), String> {
        let file = file(name).ok_or("can't tell where the home folder is")?;
        if !on {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let quoted = exec_arg(&exe.display().to_string());
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec={quoted} --background\n\
             Icon={name}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        );
        std::fs::create_dir_all(file.parent().expect("autostart dir"))
            .and_then(|()| std::fs::write(&file, entry))
            .map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------- tray

/// The tray icon (Windows): click to open the window; menu with Open, a
/// pause switch and Quit. `paused` is shared with the app, which sees the
/// tray's changes on its next frame.
#[cfg(windows)]
pub fn tray(title: &'static str, pause_label: &'static str, paused: std::sync::Arc<AtomicBool>) {
    use std::sync::Arc;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use winapi::um::winuser::{DispatchMessageW, GetMessageW, MSG, SetTimer, TranslateMessage};

    thread::spawn(move || {
        let menu = Menu::new();
        let open = MenuItem::new(format!("Open {title}"), true, None);
        let pause = CheckMenuItem::new(pause_label, true, paused.load(Ordering::Relaxed), None);
        let quit = MenuItem::new(format!("Quit {title}"), true, None);
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &pause,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .expect("build tray menu");
        let (open_id, pause_id, quit_id) =
            (open.id().clone(), pause.id().clone(), quit.id().clone());
        let toggle = paused.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            if e.id == open_id {
                SHOW.store(true, Ordering::Relaxed);
            } else if e.id == pause_id {
                toggle.fetch_xor(true, Ordering::Relaxed);
            } else if e.id == quit_id {
                QUIT.store(true, Ordering::Relaxed);
                // The app cleans up on its next frame; don't wait forever.
                thread::spawn(|| {
                    thread::sleep(Duration::from_secs(3));
                    self::quit();
                });
            }
            repaint();
        })));
        TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                SHOW.store(true, Ordering::Relaxed);
                repaint();
            }
        }));

        let small =
            eframe::icon_data::from_png_bytes(include_bytes!("../../packaging/icons/kvm-32.png"))
                .expect("tray icon image");
        let _tray = TrayIconBuilder::new()
            .with_tooltip(title)
            .with_icon(Icon::from_rgba(small.rgba, small.width, small.height).expect("tray icon"))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .expect("create tray icon");

        // Keep the check mark in step with pausing from the window.
        unsafe { SetTimer(std::ptr::null_mut(), 0, 300, None) };
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                pause.set_checked(paused.load(Ordering::Relaxed));
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_passwords() {
        let a = generate_password();
        assert_eq!(a.len(), 17, "{a}");
        assert_eq!(a.matches('-').count(), 2, "{a}");
        assert_ne!(a, generate_password());
    }

    #[cfg(not(windows))]
    #[test]
    fn exec_lines() {
        assert_eq!(autostart::exec_arg("/usr/bin/kvm"), r#""/usr/bin/kvm""#);
        assert_eq!(autostart::exec_arg("/a b/50%/x"), r#""/a b/50%%/x""#);
        assert_eq!(autostart::exec_arg(r#"/a"b\c"#), r#""/a\\"b\\\\c""#);
    }

    #[test]
    fn times() {
        assert_eq!(ago(Instant::now()), "just now");
        let ten = Instant::now() - Duration::from_secs(600);
        assert_eq!(ago(ten), "10 min ago");
        assert_eq!(duration(ten), "10 min");
    }

    #[test]
    fn icons_decode() {
        for (png, size) in [
            (ICON_PNG, 256),
            (&include_bytes!("../../packaging/icons/kvm-32.png")[..], 32),
        ] {
            let icon = eframe::icon_data::from_png_bytes(png).expect("valid PNG");
            assert_eq!((icon.width, icon.height), (size, size));
        }
    }
}
