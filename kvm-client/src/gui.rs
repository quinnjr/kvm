//! The KVM Client window: which server to take input from, the connection,
//! and the settings, all live.

use crate::app::{self, ACCENT, BAD, GOOD, IDLE, WARN};
use crate::client::{Settings, Shared, Status};
use crate::config::{Choice, Config};
use eframe::egui::{self, Color32, RichText, Ui};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const NAME: &str = "KVM Client";

pub struct Gui {
    shared: Arc<Shared>,
    /// The settings as saved.
    cfg: Config,
    /// Being edited.
    password: String,
    show_password: bool,
    address: String,
    autostart: bool,
    icon: egui::TextureHandle,
    saved: Option<(Instant, Result<(), String>)>,
    background: bool,
    started: bool,
}

impl Gui {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Shared>,
        cfg: Config,
        background: bool,
    ) -> Self {
        let icon = app::setup(&cc.egui_ctx);
        Self {
            shared,
            password: cfg.password.clone(),
            show_password: false,
            address: cfg.server.clone(),
            cfg,
            autostart: app::autostart("kvm-client"),
            icon,
            saved: None,
            background,
            started: false,
        }
    }

    /// Saves `cfg` and hands it to the connection.
    fn commit(&mut self, cfg: Config) {
        if app::has_problem("keyring") {
            // Used for now, but saved only once the password can be read,
            // so the real one isn't overwritten.
            self.shared.apply(Settings::from(&cfg));
            self.cfg = cfg;
            return;
        }
        let result = cfg.save();
        if result.is_ok() {
            self.shared.apply(Settings::from(&cfg));
            self.cfg = cfg;
        }
        self.saved = Some((Instant::now(), result));
    }

    fn status(&self) -> (String, Color32) {
        if !app::problems().is_empty() {
            return ("Needs attention".into(), BAD);
        }
        match self.shared.status() {
            Status::NeedsPassword => ("Not set up".into(), WARN),
            Status::Paused => ("Paused".into(), IDLE),
            Status::Searching => ("Looking for a server".into(), WARN),
            Status::Connecting(_) => ("Connecting".into(), ACCENT),
            Status::Connected { .. } => ("Connected".into(), GOOD),
            Status::Rejected { .. } => ("Can't connect".into(), BAD),
        }
    }

    fn connection(&mut self, ui: &mut Ui) {
        let paused = self.shared.paused.load(Ordering::Relaxed);
        match self.shared.status() {
            Status::Connected {
                name,
                addr,
                since,
                size,
            } => {
                ui.label(RichText::new(format!("Taking input from {name}")).strong());
                ui.label(
                    RichText::new(format!(
                        "{} · this screen {}×{} · connected {}",
                        addr.ip(),
                        size.0,
                        size.1,
                        app::duration(since)
                    ))
                    .color(app::muted(ui)),
                );
                ui.ctx().request_repaint_after(Duration::from_secs(20));
            }
            Status::Connecting(name) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Connecting to {name}…"));
                });
            }
            Status::Searching => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(match self.cfg.choice() {
                        Choice::Pinned => format!("Waiting for {} to appear…", self.pinned_name()),
                        Choice::Manual => format!("Trying {}…", self.cfg.server),
                        Choice::Auto => "Looking for a KVM Server on this network…".into(),
                    });
                });
            }
            Status::Rejected { name, why } => {
                ui.label(
                    RichText::new(format!("Can't connect to {name}"))
                        .strong()
                        .color(BAD),
                );
                ui.label(format!("{why}."));
                ui.label(
                    RichText::new(
                        "Check that the password here matches KVM Server's. It tries again \
                         in a minute, or at once when you change a setting.",
                    )
                    .color(app::muted(ui)),
                );
            }
            Status::Paused => {
                ui.label("Paused: input from the server isn't taken.");
            }
            Status::NeedsPassword => {
                ui.label("Enter the server's password below to connect.");
            }
        }
        let label = if paused { "Resume" } else { "Pause" };
        if ui.button(label).clicked() {
            self.shared.paused.store(!paused, Ordering::Relaxed);
            self.shared.restart();
            app::info(if paused { "resumed" } else { "paused" });
        }
    }

    fn pinned_name(&self) -> String {
        let found = self.shared.found();
        found
            .iter()
            .find(|f| f.fullname == self.cfg.pinned)
            .map_or_else(
                || self.cfg.pinned.split('.').next().unwrap_or("").to_string(),
                |f| f.name.clone(),
            )
    }

    fn servers(&mut self, ui: &mut Ui) {
        let found = self.shared.found();
        let choice = self.cfg.choice();
        let mut pick: Option<(Choice, String)> = None;

        if ui
            .radio(choice == Choice::Auto, "Any KVM Server on this network")
            .clicked()
        {
            pick = Some((Choice::Auto, String::new()));
        }
        for f in &found {
            let on = choice == Choice::Pinned && f.fullname == self.cfg.pinned;
            ui.horizontal(|ui| {
                if ui.radio(on, RichText::new(&f.name).strong()).clicked() {
                    pick = Some((Choice::Pinned, f.fullname.clone()));
                }
                let addrs: Vec<String> = f.addrs.iter().map(|a| a.ip().to_string()).collect();
                ui.label(RichText::new(addrs.join(", ")).color(app::muted(ui)));
            });
        }
        if choice == Choice::Pinned && !found.iter().any(|f| f.fullname == self.cfg.pinned) {
            ui.horizontal(|ui| {
                let _ = ui.radio(true, RichText::new(self.pinned_name()).strong());
                ui.label(RichText::new("not seen right now").color(app::muted(ui)));
            });
        }
        if found.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.spinner();
                ui.label(RichText::new("Looking for servers…").color(app::muted(ui)));
            });
        }
        ui.horizontal(|ui| {
            if ui
                .radio(choice == Choice::Manual, "This address:")
                .clicked()
            {
                pick = Some((Choice::Manual, String::new()));
            }
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.address)
                    .hint_text("192.168.1.10:7878")
                    .desired_width(160.0),
            );
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (entered || ui.button("Use").clicked()) && !self.address.trim().is_empty() {
                pick = Some((Choice::Manual, String::new()));
            }
        });
        let mut probe = self.cfg.clone();
        probe.server = self.address.trim().to_string();
        let address_problem = match probe.server_addr() {
            Err(e) if !probe.server.is_empty() => Some(e),
            _ => None,
        };
        if let Some(e) = &address_problem {
            ui.label(RichText::new(e).color(WARN));
        }

        if let Some((choice, pinned)) = pick {
            if choice == Choice::Manual && (address_problem.is_some() || probe.server.is_empty()) {
                return; // nothing usable typed yet
            }
            let mut cfg = self.cfg.clone();
            cfg.set_choice(choice);
            if choice == Choice::Pinned {
                cfg.pinned = pinned;
            }
            if choice == Choice::Manual {
                cfg.server = probe.server;
            }
            self.commit(cfg);
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        let first_run = self.cfg.password.is_empty();
        if first_run {
            ui.label(
                RichText::new(
                    "Enter the password set in KVM Server on the computer whose keyboard and \
                     mouse you want to use.",
                )
                .color(ACCENT),
            );
        }
        egui::Grid::new("settings")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label("Password");
                app::password(ui, &mut self.password, &mut self.show_password);
                ui.end_row();
                ui.label("");
                if ui
                    .checkbox(&mut self.autostart, "Start when I sign in")
                    .changed()
                    && let Err(e) = app::set_autostart("kvm-client", self.autostart)
                {
                    self.autostart = !self.autostart;
                    self.saved = Some((Instant::now(), Err(format!("start at sign-in: {e}"))));
                }
                ui.end_row();
            });
        if app::keyring_retry(ui) {
            let (cfg, keyring) = Config::load();
            match keyring {
                Some(e) => app::set_problem("keyring", Some(app::keyring_problem(e))),
                None => {
                    app::set_problem("keyring", None);
                    self.shared.apply(Settings::from(&cfg));
                    self.password = cfg.password.clone();
                    self.address = cfg.server.clone();
                    self.cfg = cfg;
                    app::info("read the saved password");
                }
            }
        }
        let dirty = self.password.trim() != self.cfg.password;
        ui.horizontal(|ui| {
            let label = if first_run {
                "Save and connect"
            } else {
                "Save changes"
            };
            let can_save =
                dirty && !self.password.trim().is_empty() && !app::has_problem("keyring");
            if app::primary(ui, can_save, label) {
                let mut cfg = self.cfg.clone();
                cfg.password = self.password.trim().to_string();
                self.password = cfg.password.clone();
                self.commit(cfg);
                app::info("password saved");
            }
            if dirty && !first_run && ui.button("Undo").clicked() {
                self.password = self.cfg.password.clone();
            }
        });
        if let Some((when, result)) = &self.saved {
            match result {
                Ok(()) if when.elapsed() < Duration::from_secs(4) => {
                    ui.label(RichText::new("Saved.").color(GOOD));
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                Ok(()) => self.saved = None,
                Err(e) => {
                    ui.label(RichText::new(format!("Couldn't save: {e}")).color(BAD));
                }
            }
        }
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.started {
            self.started = true;
            app::start_minimized(ctx, self.background);
        }
        if app::window_logic(ctx) {
            // Let go of the server first, so nothing stays pressed here.
            self.shared.paused.store(true, Ordering::Relaxed);
            self.shared.restart();
            std::thread::sleep(Duration::from_millis(200));
            app::quit();
        }
        // The tray may have paused or resumed.
        let paused = self.shared.paused.load(Ordering::Relaxed);
        if paused != matches!(self.shared.status(), Status::Paused) {
            self.shared.restart();
        }
        app::debug_screenshot(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let (status, color) = self.status();
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::same(18)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        app::header(
                            ui,
                            &self.icon,
                            NAME,
                            "Uses the keyboard and mouse of KVM Server",
                            (&status, color),
                        );
                        ui.add_space(6.0);
                        app::problem_cards(ui);
                        if self.cfg.password.is_empty() {
                            app::card(ui, "Get started", |ui| self.settings(ui));
                            app::card(ui, "Server", |ui| self.servers(ui));
                            return;
                        }
                        app::card(ui, "Connection", |ui| self.connection(ui));
                        app::card(ui, "Server", |ui| self.servers(ui));
                        app::card(ui, "Settings", |ui| self.settings(ui));
                        app::activity(ui);
                        ui.add_space(4.0);
                        app::footer(ui);
                    });
            });
    }
}
