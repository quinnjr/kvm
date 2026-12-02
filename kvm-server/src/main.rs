//! kvm-server: runs on the Windows machine that owns the keyboard and mouse.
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
//! Windows only lets a hook see keystrokes meant for an administrator window
//! if the hook's process is elevated too: run kvm-server as administrator to
//! keep typing on the client while such a window has focus here.
//!
//! It also answers TCP connections from outside the LAN only to close them. If
//! this PC could be reachable from the internet, also limit the port to the
//! local subnet in Windows Firewall, e.g. (as admin):
//!   netsh advfirewall firewall add rule name=kvm-server dir=in action=allow
//!     protocol=TCP localport=7878 remoteip=localsubnet
//! The mDNS library also answers "legacy" queries by unicast to the sender's
//! address, which a LAN attacker can forge. To be strict about no internet
//! traffic, also keep the server's outbound traffic on the LAN, e.g.:
//!   netsh advfirewall firewall add rule name=kvm-server-out dir=out
//!     action=block program=<path to kvm-server.exe>
//!     remoteip=0.0.0.0-9.255.255.255,11.0.0.0-169.253.255.255,169.255.0.0-172.15.255.255,172.32.0.0-192.167.255.255,192.169.0.0-223.255.255.255

#[cfg(windows)]
mod config;
#[cfg(windows)]
mod proto;
#[cfg(windows)]
mod secret;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod tray;

#[cfg(windows)]
fn main() {
    if std::env::args().any(|a| a == "--settings") {
        std::process::exit(if settings::run() { 0 } else { 1 });
    }
    server::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("kvm-server currently supports Windows only (the client runs anywhere).");
    std::process::exit(1);
}
