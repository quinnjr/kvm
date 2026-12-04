//! KVM Client: runs on the computer being controlled, as a desktop app: a
//! window with the connection, the server to use and the settings, and on
//! Windows a tray icon.
//!
//! Finds KVM Servers on the LAN via mDNS (or uses a typed-in LAN address),
//! proves it knows the password and checks the server does too, then replays
//! every event the server sends. Reconnects automatically.
//!
//! Started with --background (as at sign-in) it opens straight to the tray
//! (Windows) or minimized (Linux). Starting it again shows the running one.
//!
//! Supported client platforms: Windows and Linux (X11). rdev's macOS input
//! injection can't drag, scrolls very slowly and ignores extra buttons.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "../../kvm-server/src/app.rs"]
mod app;
mod client;
mod config;
mod gui;
#[path = "../../kvm-server/src/proto.rs"]
mod proto;
#[path = "../../kvm-server/src/secret.rs"]
mod secret;

fn main() {
    let background = std::env::args().any(|a| a == "--background");
    if !app::single_instance("kvm-client", 47802) {
        return; // the running one shows its window instead
    }
    let (mut cfg, keyring) = config::Config::load();
    if let Some(e) = keyring {
        app::set_problem("keyring", Some(app::keyring_problem(e)));
    }
    if let Some(password) = app::debug_password() {
        app::set_problem("keyring", None);
        cfg.password = password;
    }
    let shared = client::start(&cfg);
    #[cfg(windows)]
    app::tray("KVM Client", "Pause", shared.paused.clone());

    let options = app::options("kvm-client", [480.0, 640.0], background);
    let result = eframe::run_native(
        "KVM Client",
        options,
        Box::new(move |cc| Ok(Box::new(gui::Gui::new(cc, shared, cfg, background)))),
    );
    if let Err(e) = result {
        app::fatal(&format!("KVM Client can't open its window: {e}"));
    }
}
