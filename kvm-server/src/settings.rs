//! The egui settings window (`kvm-server --settings`).

use crate::config::{Config, Edge};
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
            .with_inner_size([340.0, 160.0])
            .with_resizable(false)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!(
                    "../../packaging/icons/kvm-256.png"
                ))
                .expect("window icon image"),
            ),
        ..Default::default()
    };
    let result = eframe::run_ui_native("kvm-server settings", options, move |ui, _frame| {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            egui::Grid::new("settings")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Client screen is on the");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut cfg.edge, Edge::Left, "Left");
                        ui.radio_value(&mut cfg.edge, Edge::Right, "Right");
                    });
                    ui.end_row();
                    ui.label("Port");
                    ui.add(egui::DragValue::new(&mut cfg.port).range(1024..=65535));
                    ui.end_row();
                    ui.label("Password");
                    ui.add(egui::TextEdit::singleline(&mut cfg.password).password(true));
                    ui.end_row();
                });
            ui.separator();
            ui.horizontal(|ui| {
                let ok = !cfg.password.is_empty();
                if ui.add_enabled(ok, egui::Button::new("Save")).clicked() {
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
                if !ok {
                    ui.label("A password is required.");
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

#[cfg(test)]
mod tests {
    /// The window and tray icons decode (both programs embed these files).
    #[test]
    fn icons_decode() {
        for (png, size) in [
            (
                &include_bytes!("../../packaging/icons/kvm-256.png")[..],
                256,
            ),
            (&include_bytes!("../../packaging/icons/kvm-32.png")[..], 32),
        ] {
            let icon = eframe::icon_data::from_png_bytes(png).expect("valid PNG");
            assert_eq!((icon.width, icon.height), (size, size));
        }
    }
}
