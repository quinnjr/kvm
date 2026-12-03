//! kvm-client: runs on the machine being controlled.
//!
//! Usage: kvm-client              run (opens settings first if no password is set)
//!        kvm-client --settings   just the settings window
//!
//! Finds the server via mDNS (or uses the configured LAN address), proves it
//! knows the password and checks the server does too, then replays every
//! event the server sends. Reconnects automatically.
//!
//! Supported client platforms: Windows and Linux (X11). rdev's macOS input
//! injection can't drag, scrolls very slowly and ignores extra buttons.

mod config;
#[path = "../../kvm-server/src/proto.rs"]
mod proto;
#[path = "../../kvm-server/src/secret.rs"]
mod secret;
mod settings;
#[cfg(windows)]
mod tray;

use config::Config;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use rdev::{EventType, simulate};
use std::collections::HashMap;
use std::error::Error;
use std::io::{BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() {
    if std::env::args().any(|a| a == "--settings") {
        std::process::exit(if settings::run() { 0 } else { 1 });
    }
    let mut cfg = load_config();
    if cfg.password.is_empty() {
        println!("No password set yet -- opening settings.");
        if !settings::run() {
            return;
        }
        cfg = load_config();
    }
    let server = match cfg.server_addr() {
        Ok(server) => server,
        Err(e) => {
            eprintln!("bad server setting: {e} (run with --settings to fix)");
            std::process::exit(2);
        }
    };

    #[cfg(windows)]
    {
        dpi_aware(); // before any window exists
        tray::spawn();
    }

    // Servers that failed the password check recently: skipped by discovery,
    // so an impostor answering mDNS first can't lock us out of the real one.
    let mut failed = HashMap::<SocketAddr, Instant>::new();
    loop {
        failed.retain(|_, when| when.elapsed() < Duration::from_secs(60));
        let connected = match server {
            Some(addr) => TcpStream::connect_timeout(&addr, Duration::from_secs(5))
                .inspect_err(|e| eprintln!("connect {addr}: {e}"))
                .ok()
                .map(|stream| (stream, addr)),
            None => discover(&failed),
        };
        if let Some((stream, addr)) = connected {
            match handshake(&stream, &cfg.password) {
                Ok((reader, session)) => match replay(reader, session) {
                    Ok(()) => println!("server closed connection"),
                    Err(e) => eprintln!("connection ended: {e}"),
                },
                Err(e) => {
                    eprintln!("rejected server {addr}: {e}");
                    failed.insert(addr, Instant::now());
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        println!("reconnecting...");
    }
}

/// The settings, or exit if the keyring can't be read (that's not the same
/// as having no password yet).
fn load_config() -> Config {
    Config::load().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    })
}

/// Mutual password check (see proto.rs). Returns the reader positioned at the
/// first event line and the session that verifies those lines.
fn handshake<'a>(
    stream: &'a TcpStream,
    password: &str,
) -> Result<(BufReader<&'a TcpStream>, proto::Session)> {
    // The server sends a heartbeat every 2 s, so this much silence means it's
    // gone (this also bounds the handshake).
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let _deadline = proto::deadline(stream, 10)?; // however slowly it drips bytes
    stream.set_nodelay(true).ok();
    let (w, h) = screen_size(); // per connection: the resolution may have changed
    let mut writer = stream;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();

    let hello = format!("{w} {h} {}", proto::nonce());
    writer.write_all(format!("{hello}\n").as_bytes())?;
    if !proto::read_line(&mut reader, &mut line)? {
        return Err("server hung up (wrong password?)".into());
    }
    let (server_nonce, server_proof) = line.split_once(' ').ok_or("bad reply from server")?;
    let hello = proto::bound_hello(stream.peer_addr()?.ip(), &hello);
    if !proto::verify(password, "server", &hello, server_nonce, server_proof) {
        return Err("it failed the password check -- not obeying it".into());
    }
    let proof = proto::proof(password, "client", &hello, server_nonce);
    writer.write_all(format!("{proof}\n").as_bytes())?;
    println!("connected to {} ({w}x{h})", stream.peer_addr()?);
    Ok((reader, proto::Session::new(password, &hello, server_nonce)))
}

/// Replays decrypted events until the connection ends, then releases anything
/// still held down so no key or button stays stuck on this machine.
fn replay(reader: BufReader<&TcpStream>, session: proto::Session) -> Result<()> {
    let mut held = Vec::new();
    let result = replay_lines(reader, session, &mut held);
    for press in held {
        let _ = simulate(&match press {
            EventType::KeyPress(k) => EventType::KeyRelease(k),
            EventType::ButtonPress(b) => EventType::ButtonRelease(b),
            other => other,
        });
    }
    result
}

fn replay_lines(
    mut reader: BufReader<&TcpStream>,
    mut session: proto::Session,
    held: &mut Vec<EventType>,
) -> Result<()> {
    let mut line = String::new();
    // Event contents are never logged: they're keystrokes, maybe a password
    // typed at a lock screen (which is also when replaying tends to fail).
    let mut warned = false;
    while proto::read_line(&mut reader, &mut line)? {
        let json = session
            .open(&line)
            .ok_or("event failed to decrypt -- dropping connection")?;
        if json.is_empty() {
            continue; // heartbeat
        }
        let ev = match serde_json::from_str::<EventType>(&json).map(native) {
            Ok(Some(ev)) => ev,
            Ok(None) => continue, // no equivalent on this platform
            Err(_) => {
                if !std::mem::replace(&mut warned, true) {
                    eprintln!("can't read an event from the server (different versions?)");
                }
                continue;
            }
        };
        // X auto-repeats held keys itself; replaying Windows' repeats too
        // would double the repeat rate.
        if cfg!(target_os = "linux") && matches!(ev, EventType::KeyPress(_)) && held.contains(&ev) {
            continue;
        }
        match ev {
            EventType::KeyPress(_) | EventType::ButtonPress(_) if !held.contains(&ev) => {
                held.push(ev)
            }
            EventType::KeyRelease(k) => held.retain(|p| *p != EventType::KeyPress(k)),
            EventType::ButtonRelease(b) => held.retain(|p| *p != EventType::ButtonPress(b)),
            _ => {}
        }
        if simulate(&ev).is_err() && !std::mem::replace(&mut warned, true) {
            eprintln!("this machine refused an input event (locked?)");
        }
    }
    Ok(())
}

/// Translates Windows-specific details for this platform; None to drop.
#[cfg(target_os = "linux")]
fn native(ev: EventType) -> Option<EventType> {
    use rdev::{Button::Unknown, Key};
    // Windows numbers the side buttons 1 and 2; X11 calls them 8 and 9 (1 and
    // 2 are left and middle there).
    let x11 = |b| match b {
        Unknown(n @ 1..=2) => Unknown(n + 7),
        other => other,
    };
    Some(match ev {
        EventType::ButtonPress(b) => EventType::ButtonPress(x11(b)),
        EventType::ButtonRelease(b) => EventType::ButtonRelease(x11(b)),
        // Keys rdev can't name arrive as raw Windows key codes, which would
        // be a different key here.
        EventType::KeyPress(Key::Unknown(_)) | EventType::KeyRelease(Key::Unknown(_)) => {
            return None;
        }
        other => other,
    })
}

#[cfg(not(target_os = "linux"))]
fn native(ev: EventType) -> Option<EventType> {
    Some(ev)
}

/// Looks for a kvm-server on the private LAN for up to 10 seconds and returns
/// the first connection that opens, with the address dialled.
///
/// A server can advertise several addresses (e.g. Windows hosts also have
/// WSL/Hyper-V virtual adapters), so try each LAN one. Skips addresses in
/// `failed`. mdns-sd reports each service only once per browse, so the caller
/// just calls this again for a fresh look.
fn discover(failed: &HashMap<SocketAddr, Instant>) -> Option<(TcpStream, SocketAddr)> {
    let mdns = ServiceDaemon::new().expect("start mDNS");
    let rx = mdns.browse(proto::SERVICE).expect("mDNS browse");
    println!("looking for a kvm-server on the LAN...");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found = None;
    while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        let ServiceEvent::ServiceResolved(s) = event else {
            continue;
        };
        found = s
            .get_addresses_v4()
            .into_iter()
            .map(|ip| SocketAddr::from((ip, s.port)))
            .filter(|addr| proto::is_lan(addr.ip()) && !failed.contains_key(addr))
            .take(4) // a real server has a few; don't let one advert stall us
            .take_while(|_| Instant::now() < deadline)
            .find_map(|addr| {
                let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
                println!("found {} at {addr}", s.fullname);
                Some((stream, addr))
            });
        if found.is_some() {
            break;
        }
    }
    mdns.shutdown().ok();
    found
}

/// Physical pixels everywhere, so sizes are right under display scaling.
#[cfg(windows)]
fn dpi_aware() {
    use winapi::shared::windef::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
    use winapi::um::winuser::SetProcessDpiAwarenessContext;
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Size of the area the server's absolute coordinates are mapped onto:
/// rdev's `simulate` maps MouseMove onto the whole virtual desktop (all
/// monitors), so report that.
#[cfg(windows)]
fn screen_size() -> (u64, u64) {
    use winapi::um::winuser::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
    let m = |i| unsafe { GetSystemMetrics(i) }.max(1) as u64;
    (m(SM_CXVIRTUALSCREEN), m(SM_CYVIRTUALSCREEN))
}

#[cfg(not(windows))]
fn screen_size() -> (u64, u64) {
    rdev::display_size().expect("get display size")
}
