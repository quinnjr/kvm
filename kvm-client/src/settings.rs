//! The egui settings window (`kvm-client --settings`).

use crate::config::Config;
use eframe::egui;
use std::cell::Cell;
use std::rc::Rc;

/// Shows the settings window; returns true if the user saved.
pub fn run() -> bool {
    let saved = Rc::new(Cell::new(false));
    let flag = saved.clone();
    let mut cfg = match Config::load() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e}");
            return false;
        }
    };
    let mut error = None::<String>;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([380.0, 150.0])
            .with_resizable(false)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!(
                    "../../packaging/icons/kvm-256.png"
                ))
                .expect("window icon image"),
            ),
        ..Default::default()
    };
    let result = eframe::run_ui_native("kvm-client settings", options, move |ui, _frame| {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            egui::Grid::new("settings")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Server");
                    ui.add(
                        egui::TextEdit::singleline(&mut cfg.server)
                            .hint_text("blank = find on LAN, or 192.168.1.10:7878"),
                    );
                    ui.end_row();
                    ui.label("Password");
                    ui.add(egui::TextEdit::singleline(&mut cfg.password).password(true));
                    ui.end_row();
                });
            ui.separator();
            let problem = match cfg.server_addr() {
                Err(e) => Some(e),
                Ok(_) if cfg.password.is_empty() => Some("A password is required.".into()),
                Ok(_) => None,
            };
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(problem.is_none(), egui::Button::new("Save"))
                    .clicked()
                {
                    match cfg.save() {
                        Ok(()) => {
                            flag.set(true);
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => error = Some(format!("Could not save: {e}")),
                    }
                }
                if ui.button("Cancel").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if let Some(p) = &problem {
                    ui.label(p);
                }
            });
            if let Some(e) = &error {
                ui.colored_label(egui::Color32::RED, e);
            }
        });
    });
    if let Err(e) = result {
        eprintln!("settings window failed: {e}");
    }
    saved.get()
}
