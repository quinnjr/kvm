//! The connection side: finds servers on the LAN, connects to the chosen
//! one, proves it knows the password and checks the server does too, then
//! replays every event the server sends. Reconnects automatically, and
//! starts over at once when the window changes the settings.

use crate::app;
use crate::config::{Choice, Config};
use crate::proto;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use rdev::{EventType, simulate};
use std::collections::HashMap;
use std::error::Error;
use std::io::{BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// What the connection uses from the settings.
#[derive(Clone)]
pub struct Settings {
    pub choice: Choice,
    pub pinned: String,
    pub manual: Option<SocketAddr>,
    pub password: String,
}

impl Settings {
    pub fn from(cfg: &Config) -> Self {
        Self {
            choice: cfg.choice(),
            pinned: cfg.pinned.clone(),
            manual: cfg.server_addr().ok().flatten(),
            password: cfg.password.clone(),
        }
    }
}

/// What the window shows.
#[derive(Clone)]
pub enum Status {
    NeedsPassword,
    Paused,
    Searching,
    Connecting(String),
    Connected {
        name: String,
        addr: SocketAddr,
        since: Instant,
        size: (u64, u64),
    },
    Rejected {
        name: String,
        why: String,
    },
}

/// A server seen on the LAN.
#[derive(Clone)]
pub struct Found {
    /// Its full mDNS name, which identifies it.
    pub fullname: String,
    /// Its computer name.
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

pub struct Shared {
    pub paused: Arc<AtomicBool>,
    settings: Mutex<Settings>,
    /// Bumped on every change, so the worker starts over.
    generation: AtomicU64,
    /// The live connection, so it can be cut from the window.
    current: Mutex<Option<TcpStream>>,
    status: Mutex<Status>,
    found: Mutex<Vec<Found>>,
}

impl Shared {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn found(&self) -> Vec<Found> {
        self.found.lock().unwrap().clone()
    }

    /// Uses new settings, dropping the current connection.
    pub fn apply(&self, settings: Settings) {
        *self.settings.lock().unwrap() = settings;
        self.restart();
    }

    /// Starts over: drops the current connection (so pausing takes effect).
    pub fn restart(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(stream) = self.current.lock().unwrap().take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn set_status(&self, status: Status) {
        *self.status.lock().unwrap() = status;
        app::repaint();
    }
}

pub fn start(cfg: &Config) -> Arc<Shared> {
    #[cfg(windows)]
    dpi_aware(); // before any window exists
    let shared = Arc::new(Shared {
        paused: Arc::default(),
        settings: Mutex::new(Settings::from(cfg)),
        generation: AtomicU64::new(0),
        current: Mutex::new(None),
        status: Mutex::new(Status::Searching),
        found: Mutex::default(),
    });
    {
        let shared = shared.clone();
        thread::spawn(move || browse(&shared));
    }
    {
        let shared = shared.clone();
        thread::spawn(move || run(&shared));
    }
    shared
}

/// Keeps `found` up to date with the servers advertised on the LAN. mDNS is
/// link-local multicast, so this never leaves the LAN.
fn browse(shared: &Shared) {
    let events = match ServiceDaemon::new().and_then(|mdns| {
        let rx = mdns.browse(proto::SERVICE)?;
        Ok((mdns, rx))
    }) {
        Ok((mdns, rx)) => {
            std::mem::forget(mdns); // browse for as long as we run
            rx
        }
        Err(e) => {
            app::set_problem(
                "mdns",
                Some(app::Problem {
                    title: "Can't look for servers on the network".into(),
                    detail: format!("{e}. Enter the server's address instead."),
                    commands: None,
                }),
            );
            return;
        }
    };
    while let Ok(event) = events.recv() {
        let mut found = shared.found.lock().unwrap();
        match event {
            ServiceEvent::ServiceResolved(s) => {
                let addrs: Vec<SocketAddr> = s
                    .get_addresses_v4()
                    .into_iter()
                    .map(|ip| SocketAddr::from((ip, s.port)))
                    // Loopback only reaches a server on this same computer.
                    .filter(|addr| proto::is_lan(addr.ip()) && !addr.ip().is_loopback())
                    .take(4) // a real server has a few; don't let one advert stall us
                    .collect();
                let name = s
                    .fullname
                    .strip_suffix(&format!(".{}", proto::SERVICE))
                    .unwrap_or(&s.fullname)
                    .to_string();
                let server = Found {
                    fullname: s.fullname.clone(),
                    name,
                    addrs,
                };
                match found.iter_mut().find(|f| f.fullname == server.fullname) {
                    Some(f) => *f = server,
                    None => {
                        app::info(format!("found {} on the network", server.name));
                        found.push(server);
                    }
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                found.retain(|f| f.fullname != fullname);
            }
            _ => continue,
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        drop(found);
        app::repaint();
    }
}

/// Waits up to `d`, ending early if the settings change.
fn wait(shared: &Shared, generation: u64, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end && shared.generation.load(Ordering::Relaxed) == generation {
        thread::sleep(Duration::from_millis(100));
    }
}

/// Connects, replays, reconnects; forever.
fn run(shared: &Shared) {
    // Servers that failed the password check recently: skipped by discovery,
    // so an impostor answering mDNS first can't lock us out of the real one.
    let mut failed = HashMap::<SocketAddr, Instant>::new();
    let mut last = 0;
    loop {
        let generation = shared.generation.load(Ordering::Relaxed);
        if generation != last {
            failed.clear(); // new settings (a new password, say): try again
            last = generation;
        }
        let settings = shared.settings.lock().unwrap().clone();
        if shared.paused.load(Ordering::Relaxed) {
            shared.set_status(Status::Paused);
            wait(shared, generation, Duration::from_millis(300));
            continue;
        }
        if settings.password.is_empty() {
            shared.set_status(Status::NeedsPassword);
            wait(shared, generation, Duration::from_secs(1));
            continue;
        }
        failed.retain(|_, when| when.elapsed() < Duration::from_secs(60));

        let candidates: Vec<(String, SocketAddr)> = match settings.choice {
            Choice::Manual => settings
                .manual
                .map(|addr| (addr.ip().to_string(), addr))
                .into_iter()
                .filter(|(_, addr)| !failed.contains_key(addr))
                .collect(),
            choice => shared
                .found()
                .into_iter()
                .filter(|f| choice == Choice::Auto || f.fullname == settings.pinned)
                .flat_map(|f| f.addrs.into_iter().map(move |a| (f.name.clone(), a)))
                .filter(|(_, addr)| !failed.contains_key(addr))
                .collect(),
        };
        if candidates.is_empty() {
            if !matches!(shared.status(), Status::Rejected { .. }) {
                shared.set_status(Status::Searching);
            }
            wait(shared, generation, Duration::from_millis(500));
            continue;
        }

        let mut connected = None;
        for (name, addr) in candidates {
            if shared.generation.load(Ordering::Relaxed) != generation {
                break;
            }
            shared.set_status(Status::Connecting(name.clone()));
            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(stream) => {
                    connected = Some((name, addr, stream));
                    break;
                }
                Err(e) if settings.choice == Choice::Manual => {
                    shared.set_status(Status::Rejected {
                        name,
                        why: format!("can't reach {addr}: {e}"),
                    });
                }
                Err(_) => {}
            }
        }
        let Some((name, addr, stream)) = connected else {
            wait(shared, generation, Duration::from_secs(2));
            continue;
        };
        match handshake(&stream, &settings.password) {
            Ok((reader, session, size)) => {
                app::info(format!("connected to {name} ({addr})"));
                *shared.current.lock().unwrap() = stream.try_clone().ok();
                if shared.generation.load(Ordering::Relaxed) != generation {
                    continue; // the settings changed while we connected
                }
                shared.set_status(Status::Connected {
                    name: name.clone(),
                    addr,
                    since: Instant::now(),
                    size,
                });
                match replay(reader, session) {
                    Ok(()) => app::info(format!("{name} closed the connection")),
                    Err(_) if shared.generation.load(Ordering::Relaxed) != generation => {}
                    Err(e) => app::warn(format!("connection to {name} ended: {e}")),
                }
                shared.current.lock().unwrap().take();
                shared.set_status(Status::Searching);
            }
            Err(e) => {
                app::warn(format!("{name} ({addr}) refused: {e}"));
                shared.set_status(Status::Rejected {
                    name,
                    why: e.to_string(),
                });
                failed.insert(addr, Instant::now());
            }
        }
        wait(shared, generation, Duration::from_secs(2));
    }
}

/// Mutual password check (see proto.rs). Returns the reader positioned at the
/// first event line, the session that verifies those lines, and the screen
/// size sent.
fn handshake<'a>(
    stream: &'a TcpStream,
    password: &str,
) -> Result<(BufReader<&'a TcpStream>, proto::Session, (u64, u64))> {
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
        return Err("it hung up: the passwords don't match".into());
    }
    let (server_nonce, server_proof) = line.split_once(' ').ok_or("bad reply from server")?;
    let hello = proto::bound_hello(stream.peer_addr()?.ip(), &hello);
    if !proto::verify(password, "server", &hello, server_nonce, server_proof) {
        return Err("the passwords don't match, so it isn't trusted".into());
    }
    let proof = proto::proof(password, "client", &hello, server_nonce);
    writer.write_all(format!("{proof}\n").as_bytes())?;
    Ok((
        reader,
        proto::Session::new(password, &hello, server_nonce),
        (w, h),
    ))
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
            .ok_or("an event failed to decrypt: dropping the connection")?;
        if json.is_empty() {
            continue; // heartbeat
        }
        let ev = match serde_json::from_str::<EventType>(&json).map(native) {
            Ok(Some(ev)) => ev,
            Ok(None) => continue, // no equivalent on this platform
            Err(_) => {
                if !std::mem::replace(&mut warned, true) {
                    app::warn("can't read an event from the server (different versions?)");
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
            app::warn("this computer refused an input event (locked?)");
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
pub fn screen_size() -> (u64, u64) {
    use winapi::um::winuser::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
    let m = |i| unsafe { GetSystemMetrics(i) }.max(1) as u64;
    (m(SM_CXVIRTUALSCREEN), m(SM_CYVIRTUALSCREEN))
}

#[cfg(not(windows))]
pub fn screen_size() -> (u64, u64) {
    rdev::display_size().unwrap_or((1920, 1080))
}
