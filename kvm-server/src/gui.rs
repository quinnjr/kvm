//! The KVM Server window: what's connected and where the keyboard and mouse
//! are, the screen layout, and the settings, all live.

use crate::app::{self, ACCENT, BAD, GOOD, IDLE, WARN};
use crate::config::{Config, Edge};
use crate::platform;
use crate::server::{Net, Shared};
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Ui};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const NAME: &str = "KVM Server";

pub struct Gui {
    shared: Arc<Shared>,
    net: Net,
    /// The settings as saved.
    cfg: Config,
    /// The settings being edited.
    password: String,
    port: u16,
    show_password: bool,
    autostart: bool,
    icon: egui::TextureHandle,
    host: String,
    addrs: Vec<IpAddr>,
    addrs_at: Instant,
    /// The outcome of the last save, for a moment.
    saved: Option<(Instant, Result<(), String>)>,
    background: bool,
    started: bool,
}

impl Gui {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Shared>,
        net: Net,
        cfg: Config,
        background: bool,
    ) -> Self {
        let icon = app::setup(&cc.egui_ctx);
        // First run: suggest a password, saved only when the user says so.
        let password = if cfg.password.is_empty() {
            app::generate_password()
        } else {
            cfg.password.clone()
        };
        Self {
            shared,
            net,
            password,
            port: cfg.port,
            show_password: cfg.password.is_empty(),
            cfg,
            autostart: app::autostart("kvm-server"),
            icon,
            host: platform::hostname(),
            addrs: lan_addresses(),
            addrs_at: Instant::now(),
            saved: None,
            background,
            started: false,
        }
    }

    fn save(&mut self) {
        if app::has_problem("keyring") {
            return; // the button is off; never save over the real password
        }
        let mut cfg = self.cfg.clone();
        cfg.password = self.password.trim().to_string();
        cfg.port = self.port;
        cfg.edge = self.shared.edge();
        let result = cfg.save();
        if result.is_ok() {
            if (cfg.port, &cfg.password) != (self.cfg.port, &self.cfg.password) {
                self.net.restart(cfg.port, &cfg.password);
            }
            self.password = cfg.password.clone();
            self.cfg = cfg;
            app::info("settings saved");
        }
        self.saved = Some((Instant::now(), result));
    }

    /// Short status for the header, and its color.
    fn status(&self) -> (String, Color32) {
        let status = self.shared.status();
        if !app::problems().is_empty() {
            ("Needs attention".into(), BAD)
        } else if self.cfg.password.is_empty() {
            ("Not set up".into(), WARN)
        } else if self.shared.paused.load(Ordering::Relaxed) {
            ("Paused".into(), IDLE)
        } else if status.listening.is_none() {
            ("Starting".into(), IDLE)
        } else if platform::not_forwarding().is_some() {
            ("Not sharing".into(), IDLE)
        } else if self.shared.active() {
            ("Controlling client".into(), ACCENT)
        } else if status.client.is_some() {
            ("Client connected".into(), GOOD)
        } else {
            ("Waiting for client".into(), WARN)
        }
    }

    fn screens(&mut self, ui: &mut Ui) {
        let status = self.shared.status();
        let client = status.client.as_ref();
        let active = self.shared.active();
        let edge = self.shared.edge();
        let local = platform::desktop();

        // The two screens, side by side as configured.
        let gap = 18.0;
        let max_w = (ui.available_width() - gap) / 2.0 - 8.0;
        let size = |w: f64, h: f64| {
            let aspect = (w / h.max(1.0)).clamp(0.5, 3.5) as f32;
            let h = 92.0_f32.min(max_w / aspect);
            egui::vec2(h * aspect, h)
        };
        let here = size(local.w, local.h);
        let there = client.map_or(egui::vec2(here.y * 1.6, here.y), |c| {
            size(c.size.0, c.size.1)
        });
        let height = here.y.max(there.y) + 26.0;
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        let total = here.x + gap + there.x;
        let left = rect.center().x - total / 2.0;
        let base = rect.top() + 6.0 + here.y.max(there.y);
        let (here_x, there_x) = match edge {
            Edge::Right => (left, left + here.x + gap),
            Edge::Left => (left + there.x + gap, left),
        };
        let dark = ui.visuals().dark_mode;
        let screen =
            |x: f32, size: egui::Vec2, lit: bool, present: bool, title: &str, sub: &str| {
                let r = egui::Rect::from_min_size(egui::pos2(x, base - size.y), size);
                let (fill, text) = if lit {
                    (ACCENT, Color32::WHITE)
                } else if present {
                    (
                        Color32::from_gray(if dark { 52 } else { 226 }),
                        ui.visuals().strong_text_color(),
                    )
                } else {
                    (Color32::TRANSPARENT, app::muted(ui))
                };
                painter.rect_filled(r, CornerRadius::same(8), fill);
                let outline = if present {
                    Stroke::new(1.0, Color32::from_gray(if dark { 70 } else { 200 }))
                } else {
                    Stroke::new(1.5, app::muted(ui))
                };
                painter.rect_stroke(r, CornerRadius::same(8), outline, egui::StrokeKind::Inside);
                // Stand.
                let foot = egui::Rect::from_center_size(
                    egui::pos2(r.center().x, r.bottom() + 10.0),
                    egui::vec2(36.0, 4.0),
                );
                painter.rect_filled(
                    foot,
                    CornerRadius::same(2),
                    Color32::from_gray(if dark { 70 } else { 190 }),
                );
                painter.text(
                    r.center() - egui::vec2(0.0, 8.0),
                    egui::Align2::CENTER_CENTER,
                    title,
                    egui::FontId::proportional(14.0),
                    text,
                );
                painter.text(
                    r.center() + egui::vec2(0.0, 10.0),
                    egui::Align2::CENTER_CENTER,
                    sub,
                    egui::FontId::proportional(11.5),
                    if lit {
                        Color32::from_white_alpha(210)
                    } else {
                        app::muted(ui)
                    },
                );
            };
        screen(
            here_x,
            here,
            !active,
            true,
            "This computer",
            &format!("{}×{}", local.w, local.h),
        );
        match client {
            Some(c) => screen(
                there_x,
                there,
                active,
                true,
                "Client",
                &format!("{}×{}", c.size.0, c.size.1),
            ),
            None => screen(there_x, there, false, false, "Client", "not connected"),
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("The client's screen is on the");
            let mut e = edge;
            if app::segmented(ui, &mut e, &[(Edge::Left, "Left"), (Edge::Right, "Right")]) {
                self.shared.set_edge(e);
                self.save_edge(e);
            }
        });

        let side = match edge {
            Edge::Right => "right",
            Edge::Left => "left",
        };
        let back = match edge {
            Edge::Right => "left",
            Edge::Left => "right",
        };
        let hint = if let Some(why) = platform::not_forwarding() {
            format!("Not sharing: {why}.")
        } else if self.shared.paused.load(Ordering::Relaxed) {
            "Sharing is paused: the keyboard and mouse stay on this computer.".into()
        } else if active {
            format!(
                "Your keyboard and mouse are controlling the client. Move off its {back} \
                 edge, or press Scroll Lock, to come back."
            )
        } else if client.is_some() {
            format!(
                "Move the pointer off the {side} edge of this screen to control the client. \
                 Scroll Lock brings it back."
            )
        } else {
            "Open KVM Client on the other computer and enter the same password.".into()
        };
        ui.label(RichText::new(hint).color(app::muted(ui)));

        ui.horizontal(|ui| {
            let paused = self.shared.paused.load(Ordering::Relaxed);
            let can_switch = client.is_some() && !active && !paused;
            if ui
                .add_enabled(can_switch, egui::Button::new("Switch to client"))
                .on_hover_text("Hands the keyboard and mouse over as soon as the pointer moves")
                .clicked()
            {
                self.shared.switch_now();
            }
            let label = if paused {
                "Resume sharing"
            } else {
                "Pause sharing"
            };
            if ui.button(label).clicked() {
                self.shared.paused.store(!paused, Ordering::Relaxed);
                app::info(if paused {
                    "sharing resumed"
                } else {
                    "sharing paused"
                });
            }
        });
    }

    fn save_edge(&mut self, edge: Edge) {
        self.cfg.edge = edge;
        if app::has_problem("keyring") {
            return; // used, but saved only once the password can be read
        }
        let mut cfg = self.cfg.clone();
        cfg.edge = edge;
        if let Err(e) = cfg.save() {
            self.saved = Some((Instant::now(), Err(e)));
        }
    }

    fn connection(&mut self, ui: &mut Ui) {
        if self.addrs_at.elapsed() > Duration::from_secs(10) {
            self.addrs = lan_addresses();
            self.addrs_at = Instant::now();
        }
        let status = self.shared.status();
        let caption = |ui: &mut Ui, text: &str| {
            ui.label(RichText::new(text).small().color(app::muted(ui)));
        };
        caption(ui, "This computer");
        ui.label(RichText::new(&self.host).strong());
        match status.listening {
            Some(port) => {
                for ip in &self.addrs {
                    ui.horizontal(|ui| {
                        let addr = format!("{ip}:{port}");
                        ui.label(RichText::new(&addr).monospace());
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(addr);
                        }
                    });
                }
                if self.addrs.is_empty() {
                    ui.label(format!("port {port} (no LAN address found)"));
                }
            }
            None => {
                ui.label(RichText::new("Not listening").color(app::muted(ui)));
            }
        }
        ui.add_space(4.0);
        caption(ui, "Client");
        match &status.client {
            Some(c) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(c.addr.ip().to_string()).strong());
                    ui.label(
                        RichText::new(format!(
                            "{}×{} screen · connected {}",
                            c.size.0,
                            c.size.1,
                            app::duration(c.since)
                        ))
                        .color(app::muted(ui)),
                    );
                });
            }
            None => {
                ui.label(RichText::new("None connected yet").color(app::muted(ui)));
            }
        }
        ui.ctx().request_repaint_after(Duration::from_secs(20));
    }

    fn settings(&mut self, ui: &mut Ui) {
        let first_run = self.cfg.password.is_empty();
        if first_run {
            ui.label(
                RichText::new(
                    "Choose a password to start sharing. Enter the same one in KVM Client on \
                     the other computer. A random one is filled in for you.",
                )
                .color(ACCENT),
            );
        }
        egui::Grid::new("settings")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label("Password");
                ui.vertical(|ui| {
                    app::password(ui, &mut self.password, &mut self.show_password);
                    ui.horizontal(|ui| {
                        if ui.small_button("Generate new").clicked() {
                            self.password = app::generate_password();
                            self.show_password = true;
                        }
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(self.password.clone());
                        }
                    });
                });
                ui.end_row();

                ui.label("Port");
                ui.add(egui::DragValue::new(&mut self.port).range(1024..=65535));
                ui.end_row();

                ui.label("");
                if ui
                    .checkbox(&mut self.autostart, "Start when I sign in")
                    .changed()
                    && let Err(e) = app::set_autostart("kvm-server", self.autostart)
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
                    self.shared.set_edge(cfg.edge);
                    self.net.restart(cfg.port, &cfg.password);
                    if !cfg.password.is_empty() {
                        self.password = cfg.password.clone();
                    }
                    self.port = cfg.port;
                    self.cfg = cfg;
                    app::info("read the saved password");
                }
            }
        }
        let dirty = self.password.trim() != self.cfg.password || self.port != self.cfg.port;
        let problem = if self.password.trim().is_empty() {
            Some("A password is required.")
        } else if self.password.trim().len() < 8 {
            Some("Use at least 8 characters.")
        } else {
            None
        };
        ui.horizontal(|ui| {
            let label = if first_run {
                "Save and start"
            } else {
                "Save changes"
            };
            let can_save = dirty && problem.is_none() && !app::has_problem("keyring");
            if app::primary(ui, can_save, label) {
                self.save();
            }
            if dirty && !first_run && ui.button("Undo").clicked() {
                self.password = self.cfg.password.clone();
                self.port = self.cfg.port;
            }
            if let Some(p) = problem {
                ui.label(RichText::new(p).color(WARN));
            } else if dirty && !first_run {
                ui.label(
                    RichText::new("The client reconnects with the new settings.")
                        .color(app::muted(ui)),
                );
            }
        });
        if let Some((when, result)) = &self.saved {
            if when.elapsed() < Duration::from_secs(4) {
                match result {
                    Ok(()) => ui.label(RichText::new("Saved.").color(GOOD)),
                    Err(e) => ui.label(RichText::new(format!("Couldn't save: {e}")).color(BAD)),
                };
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            } else if result.is_ok() {
                self.saved = None;
            } else {
                ui.label(
                    RichText::new(format!("Couldn't save: {}", result.as_ref().unwrap_err()))
                        .color(BAD),
                );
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
            app::quit();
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
                            "Shares this keyboard and mouse",
                            (&status, color),
                        );
                        ui.add_space(6.0);
                        app::problem_cards(ui);
                        if self.cfg.password.is_empty() {
                            app::card(ui, "Get started", |ui| self.settings(ui));
                            return;
                        }
                        app::card(ui, "Screens", |ui| self.screens(ui));
                        app::card(ui, "Connection", |ui| self.connection(ui));
                        app::card(ui, "Settings", |ui| self.settings(ui));
                        app::activity(ui);
                        ui.add_space(4.0);
                        app::footer(ui);
                    });
            });
    }
}

/// This computer's private-LAN IPv4 addresses, the ones a client can use.
fn lan_addresses() -> Vec<IpAddr> {
    let mut addrs: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|i| i.ip())
        .filter(|ip| ip.is_ipv4() && !ip.is_loopback() && crate::proto::is_lan(*ip))
        .collect();
    addrs.sort();
    addrs.dedup();
    addrs
}
