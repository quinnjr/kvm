//! KVM Server: runs on the computer whose keyboard and mouse are shared
//! (Windows or Linux), as a desktop app: a window with the status, screen
//! layout and settings, and on Windows a tray icon.
//!
//! When the pointer leaves the screen edge the client sits beside, local
//! input is taken over and forwarded to the client. Moving back across the
//! client's opposite edge (or pressing Scroll Lock) returns control here.
//! The server advertises itself over mDNS, only accepts clients on the
//! private LAN, and requires the shared password (see proto.rs).
//!
//! Started with --background (as at sign-in) it opens straight to the tray
//! (Windows) or minimized (Linux). Starting it again shows the running one.
//!
//! Windows: closing the window keeps it in the tray; quit from there. Windows
//! only lets a hook see keystrokes meant for an administrator window if the
//! hook's process is elevated too: run KVM Server as administrator to keep
//! typing on the client while such a window has focus here.
//!
//! Linux (X11 or Wayland): needs access to /dev/input and /dev/uinput, and an
//! X11 or XWayland display for the screen size; the window says what to run
//! if access is missing. See linux.rs for limitations.
//!
//! It answers TCP connections from outside the LAN only to close them. If
//! this computer could be reachable from the internet, also limit the port to
//! the local subnet in the firewall (the Windows installers do).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "linux"))]
mod app;
#[cfg(any(windows, target_os = "linux"))]
mod config;
#[cfg(any(windows, target_os = "linux"))]
mod gui;
#[cfg(any(windows, target_os = "linux"))]
#[cfg_attr(windows, path = "win.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
mod platform;
#[cfg(any(windows, target_os = "linux"))]
mod proto;
#[cfg(any(windows, target_os = "linux"))]
mod secret;
#[cfg(any(windows, target_os = "linux"))]
mod server;

#[cfg(any(windows, target_os = "linux"))]
fn main() {
    let background = std::env::args().any(|a| a == "--background");
    if !app::single_instance("kvm-server", 47801) {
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
    if let Ok(why) = std::env::var("KVM_RESTARTED_BECAUSE") {
        app::warn(why);
    }
    let (shared, net) = server::start(cfg.edge);
    net.restart(cfg.port, &cfg.password);
    #[cfg(windows)]
    app::tray("KVM Server", "Pause sharing", shared.paused.clone());

    let options = app::options("kvm-server", [500.0, 720.0], background);
    let result = eframe::run_native(
        "KVM Server",
        options,
        Box::new(move |cc| Ok(Box::new(gui::Gui::new(cc, shared, net, cfg, background)))),
    );
    if let Err(e) = result {
        app::fatal(&format!("KVM Server can't open its window: {e}"));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("kvm-server supports Windows and Linux only (the client runs on either).");
    std::process::exit(1);
}
