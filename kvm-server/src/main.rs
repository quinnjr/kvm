//! kvm-server: runs on the machine that owns the keyboard and mouse (Windows
//! or Linux).
//!
//! Usage: kvm-server              run (opens settings first if no password is set)
//!        kvm-server --settings   just the settings window
//!
//! When the cursor hits the configured screen edge, local input is grabbed and
//! forwarded to the client. Moving back across the client's opposite edge (or
//! pressing ScrollLock) returns control here. The server advertises itself over
//! mDNS, only accepts clients on the private LAN, and requires the shared
//! password (see proto.rs for the protocol).
//!
//! Windows: quit from the tray icon. Windows only lets a hook see keystrokes
//! meant for an administrator window if the hook's process is elevated too:
//! run kvm-server as administrator to keep typing on the client while such a
//! window has focus here.
//!
//! Linux (X11 or Wayland): quit with Ctrl+C. Needs access to /dev/input and
//! /dev/uinput, and an X11 or XWayland display for the screen size; see
//! linux.rs for setup and limitations.
//!
//! It also answers TCP connections from outside the LAN only to close them. If
//! this machine could be reachable from the internet, also limit the port to
//! the local subnet in the firewall, e.g. on Windows (as admin):
//!   netsh advfirewall firewall add rule name=kvm-server dir=in action=allow
//!     protocol=TCP localport=7878 remoteip=localsubnet
//! The mDNS library also answers "legacy" queries by unicast to the sender's
//! address, which a LAN attacker can forge. To be strict about no internet
//! traffic, also keep the server's outbound traffic on the LAN, e.g.:
//!   netsh advfirewall firewall add rule name=kvm-server-out dir=out
//!     action=block program=<path to kvm-server.exe>
//!     remoteip=0.0.0.0-9.255.255.255,11.0.0.0-169.253.255.255,169.255.0.0-172.15.255.255,172.32.0.0-192.167.255.255,192.169.0.0-223.255.255.255

#[cfg(any(windows, target_os = "linux"))]
mod config;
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
mod settings;
#[cfg(windows)]
mod tray;

#[cfg(any(windows, target_os = "linux"))]
fn main() {
    if std::env::args().any(|a| a == "--settings") {
        std::process::exit(if settings::run() { 0 } else { 1 });
    }
    server::run();
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("kvm-server supports Windows and Linux only (the client runs on either).");
    std::process::exit(1);
}
