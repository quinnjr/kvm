//! Windows server implementation. See main.rs for an overview.

use crate::config::{Config, Edge};
use crate::proto::{self, SERVICE, Session};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use rdev::{Event, EventType, Key, grab};
use std::cell::RefCell;
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use winapi::shared::windef::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, POINT};
use winapi::um::winuser::{
    GetAsyncKeyState, GetMonitorInfoW, GetSystemMetrics, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos, SetProcessDpiAwarenessContext, VK_LBUTTON,
    VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};

/// The connected client: (connection number, screen size), or None.
type Client = Arc<Mutex<Option<(u64, (f64, f64))>>>;

/// Everything the network thread reacts to.
enum Msg {
    /// From the input hook: forward to the client.
    Event(EventType),
    /// From a handshake thread: a client proved the password.
    Connected(TcpStream, Session, (f64, f64)),
    /// From a connection's reader thread: that connection closed.
    Closed(u64),
}

/// Prints from a thread of its own. A console paused by a text selection
/// (QuickEdit) blocks whoever writes to it; this way that is only the log
/// thread, never the network threads.
fn log(msg: String) {
    static LOG: OnceLock<Sender<String>> = OnceLock::new();
    let log = LOG.get_or_init(|| {
        let (tx, rx) = channel::<String>();
        thread::spawn(move || rx.into_iter().for_each(|msg| println!("{msg}")));
        tx
    });
    let _ = log.send(msg);
}

/// A screen area in physical pixels.
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// The whole Windows desktop (all monitors).
fn desktop() -> Rect {
    let m = |i| unsafe { GetSystemMetrics(i) } as f64;
    Rect {
        x: m(SM_XVIRTUALSCREEN),
        y: m(SM_YVIRTUALSCREEN),
        w: m(SM_CXVIRTUALSCREEN),
        h: m(SM_CYVIRTUALSCREEN),
    }
}

/// The monitor at (or nearest to) a point.
fn monitor_at(x: f64, y: f64) -> Rect {
    let point = POINT {
        x: x as i32,
        y: y as i32,
    };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) };
    let r = info.rcMonitor;
    Rect {
        x: r.left as f64,
        y: r.top as f64,
        w: (r.right - r.left).max(1) as f64,
        h: (r.bottom - r.top).max(1) as f64,
    }
}

fn set_cursor(x: f64, y: f64) {
    unsafe { SetCursorPos(x as i32, y as i32) };
}

/// Centre of the primary monitor (which always starts at 0,0).
fn primary_center() -> (f64, f64) {
    let m = |i| unsafe { GetSystemMetrics(i) } as f64;
    (m(SM_CXSCREEN) / 2.0, m(SM_CYSCREEN) / 2.0)
}

/// True while any mouse button is physically down (e.g. mid-drag).
fn button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(|vk| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
}

struct State {
    tx: Sender<Msg>, // to the network thread
    client: Client,
    conn: u64, // connection we crossed over to
    edge: Edge,
    local: Rect,          // whole desktop
    crossed: Rect,        // the monitor we crossed over from
    remote: (f64, f64),   // client screen size
    active: bool,         // true = input goes to the client
    center: (f64, f64),   // local cursor is parked here while active
    pos: (f64, f64),      // virtual cursor position on the client
    held: Vec<EventType>, // presses sent to the client and not yet released
    /// Last key pressed on this machine and when: Windows auto-repeats only
    /// that key, and its repeats must not leak to the client after crossing.
    last_local: Option<(Key, Instant)>,
}

impl State {
    fn send(&self, ev: EventType) {
        let _ = self.tx.send(Msg::Event(ev)); // the network thread lives as long as we do
    }

    fn on_event(&mut self, ev: Event) -> Option<Event> {
        let client = *self.client.lock().unwrap();
        match client {
            Some((id, size)) if !self.active => (self.conn, self.remote) = (id, size),
            Some((id, _)) if id == self.conn => {}
            _ if self.active => {
                // The client we were controlling went away (or was replaced).
                self.leave();
                // Only releases belong here: a click or key meant for the
                // client must not land on whatever sits at the edge.
                return match ev.event_type {
                    EventType::KeyRelease(_) | EventType::ButtonRelease(_) => Some(ev),
                    _ => None,
                };
            }
            _ => return Some(ev), // nobody connected
        }

        if !self.active {
            match ev.event_type {
                EventType::KeyPress(k) => self.last_local = Some((k, Instant::now())),
                EventType::KeyRelease(k) if self.last_local.is_some_and(|(l, _)| l == k) => {
                    self.last_local = None;
                }
                EventType::MouseMove { x, y } => {
                    self.local = desktop(); // monitors may have changed
                    let hit = match self.edge {
                        Edge::Right => x >= self.local.x + self.local.w - 1.0,
                        Edge::Left => x <= self.local.x,
                    };
                    // Never cross mid-drag: the drop would land here, at the
                    // parked cursor position.
                    if hit && !button_down() {
                        self.enter(x, y);
                        return None;
                    }
                }
                _ => {}
            }
            return Some(ev); // pass through locally
        }

        let out = match ev.event_type {
            EventType::KeyPress(Key::ScrollLock) => {
                self.leave();
                return None;
            }
            EventType::MouseMove { x, y } => {
                // The cursor is parked at `center` and every move is swallowed,
                // so each event's offset from center is exactly this move's delta.
                let nx = self.pos.0 + (x - self.center.0);
                let ny = self.pos.1 + (y - self.center.1);
                let back = match self.edge {
                    Edge::Right => nx < 0.0,
                    Edge::Left => nx > self.remote.0 - 1.0,
                };
                if back {
                    self.leave();
                    return None;
                }
                self.pos = (
                    nx.clamp(0.0, self.remote.0 - 1.0),
                    ny.clamp(0.0, self.remote.1 - 1.0),
                );
                EventType::MouseMove {
                    x: self.pos.0,
                    y: self.pos.1,
                }
            }
            // Auto-repeat of a key held down since before crossing: swallow it.
            // (Repeats come at most ~1 s apart, so a key whose release we
            // missed, e.g. on the lock screen, is only matched briefly.)
            EventType::KeyPress(k)
                if self
                    .last_local
                    .is_some_and(|(l, t)| l == k && t.elapsed() < Duration::from_millis(1100)) =>
            {
                self.last_local = Some((k, Instant::now()));
                return None;
            }
            press @ (EventType::KeyPress(_) | EventType::ButtonPress(_)) => {
                self.last_local = None; // a new key stops the old one repeating
                if !self.held.contains(&press) {
                    self.held.push(press);
                }
                press
            }
            // A release for something pressed before crossing over (or held
            // across it) belongs to this machine, or it would stay stuck here.
            EventType::KeyRelease(k) if !self.release(EventType::KeyPress(k)) => {
                if self.last_local.is_some_and(|(l, _)| l == k) {
                    self.last_local = None;
                }
                return Some(ev);
            }
            EventType::ButtonRelease(b) if !self.release(EventType::ButtonPress(b)) => {
                return Some(ev);
            }
            other => other,
        };
        self.send(out);
        None // swallow locally
    }

    /// Forgets a held press; false if it wasn't sent to the client.
    fn release(&mut self, press: EventType) -> bool {
        let found = self.held.iter().position(|p| *p == press);
        found.map(|i| self.held.swap_remove(i)).is_some()
    }

    fn enter(&mut self, x: f64, y: f64) {
        self.active = true;
        let rx = match self.edge {
            Edge::Right => 0.0,
            Edge::Left => self.remote.0 - 1.0,
        };
        // Map height against the monitor we left from: it may be shorter
        // than the whole desktop (e.g. a laptop beside a bigger monitor).
        self.crossed = monitor_at(x, y);
        let m = &self.crossed;
        let ry = (y - m.y) / m.h * self.remote.1;
        self.pos = (rx, ry.clamp(0.0, self.remote.1 - 1.0));
        // Park the cursor away from any edge so deltas are never clipped.
        self.center = primary_center();
        set_cursor(self.center.0, self.center.1);
        self.send(EventType::MouseMove {
            x: self.pos.0,
            y: self.pos.1,
        });
        // No printing in here: a blocked console would stall the hook.
    }

    fn leave(&mut self) {
        self.active = false;
        // Don't leave keys or buttons stuck down on the client.
        for press in std::mem::take(&mut self.held) {
            match press {
                EventType::KeyPress(k) => self.send(EventType::KeyRelease(k)),
                EventType::ButtonPress(b) => self.send(EventType::ButtonRelease(b)),
                _ => {}
            }
        }
        // Put the cursor back just inside the edge it left through.
        let m = &self.crossed;
        let x = match self.edge {
            Edge::Right => m.x + m.w - 2.0,
            Edge::Left => m.x + 1.0,
        };
        set_cursor(x, m.y + self.pos.1 / self.remote.1 * m.h);
    }
}

pub fn run() {
    let cfg = Config::load().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    if cfg.password.is_empty() {
        println!("No password set yet -- opening settings.");
        if crate::settings::run() {
            // Start afresh: the settings window's event loop must not share
            // a thread with the input hook (a message for it would end grab).
            let exe = std::env::current_exe().expect("current exe");
            std::process::Command::new(exe).spawn().expect("restart");
            std::process::exit(0);
        }
        return;
    }

    // Physical pixels everywhere, so hook coordinates match screen metrics
    // even with display scaling (125%, 150%, ...).
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    crate::tray::spawn();

    let listener = bind(cfg.port);

    // Advertise ourselves so clients can find us without an address. mDNS is
    // link-local multicast, so this never leaves the LAN.
    // `_mdns` must stay alive for as long as we want to be discoverable.
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "kvm-server".into());
    let _mdns = ServiceDaemon::new().expect("start mDNS");
    let info = ServiceInfo::new(
        SERVICE,
        &name,
        &format!("{name}.local."),
        "",
        cfg.port,
        None,
    )
    .expect("build mDNS service info")
    .enable_addr_auto();
    _mdns.register(info).expect("register mDNS service");
    println!(
        "listening on port {} as {name}; client screen is on the {:?}",
        cfg.port, cfg.edge
    );

    // Network I/O happens off the hook thread: Windows silently removes a
    // low-level hook whose callback is too slow.
    let client = Client::default();
    let (tx, rx) = channel::<Msg>();
    {
        let (tx, client) = (tx.clone(), client.clone());
        thread::spawn(move || forward(rx, tx, client));
    }
    {
        let (tx, password) = (tx.clone(), cfg.password.clone());
        thread::spawn(move || accept(listener, password, tx));
    }

    let state = RefCell::new(State {
        tx,
        client,
        conn: 0,
        edge: cfg.edge,
        local: desktop(),
        crossed: desktop(),
        remote: (1.0, 1.0),
        active: false,
        center: primary_center(),
        pos: (0.0, 0.0),
        held: Vec::new(),
        last_local: None,
    });
    // The hooks run on this thread only, so a RefCell is enough.
    if let Err(e) = grab(move |ev| state.borrow_mut().on_event(ev)) {
        eprintln!("grab failed: {e:?}");
    }
}

/// Listens on all interfaces; `accept` drops anyone not on the private LAN.
/// Retries for a few seconds because after a settings restart the previous
/// process may still be holding the port.
fn bind(port: u16) -> TcpListener {
    for _ in 0..20 {
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) {
            return listener;
        }
        thread::sleep(Duration::from_millis(250));
    }
    TcpListener::bind(("0.0.0.0", port)).expect("bind listen port")
}

/// Accepts LAN connections and checks each one's password on its own thread,
/// so a slow or hostile peer can't hold up the real client.
fn accept(listener: TcpListener, password: String, tx: Sender<Msg>) {
    let password: Arc<str> = password.into();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        if !proto::is_lan(peer.ip()) {
            log(format!("rejected {peer}: not a private LAN address"));
            continue;
        }
        let (tx, password) = (tx.clone(), password.clone());
        thread::spawn(move || match handshake(&stream, &password) {
            Ok((session, size)) => {
                log(format!("client {peer} connected ({}x{})", size.0, size.1));
                let _ = tx.send(Msg::Connected(stream, session, size));
            }
            Err(e) => log(format!("rejected {peer}: {e}")),
        });
    }
}

/// Mutual password check (see proto.rs), all within 5 seconds.
/// Returns the connection's signing session and the client's screen size.
fn handshake(stream: &TcpStream, password: &str) -> Result<(Session, (f64, f64)), String> {
    let _deadline = proto::deadline(stream, 5).map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut writer = stream;
    let mut hello = String::new();
    let mut reply = String::new();

    if !proto::read_line(&mut reader, &mut hello).map_err(|e| e.to_string())? {
        return Err("hung up".into());
    }
    let parts: Vec<&str> = hello.split(' ').collect();
    let [w, h, _client_nonce] = parts[..] else {
        return Err("bad hello".into());
    };
    let size = (dimension(w)?, dimension(h)?);
    // Bind the proofs to the address the client dialled (see proto.rs).
    let local_ip = stream.local_addr().map_err(|e| e.to_string())?.ip();
    let hello = proto::bound_hello(local_ip, &hello);

    let server_nonce = proto::nonce();
    let proof = proto::proof(password, "server", &hello, &server_nonce);
    writer
        .write_all(format!("{server_nonce} {proof}\n").as_bytes())
        .map_err(|e| e.to_string())?;

    if !proto::read_line(&mut reader, &mut reply).map_err(|e| e.to_string())?
        || !proto::verify(password, "client", &hello, &server_nonce, &reply)
    {
        return Err("wrong password".into());
    }
    Ok((Session::new(password, &hello, &server_nonce), size))
}

fn dimension(s: &str) -> Result<f64, String> {
    match s.parse::<u32>() {
        Ok(v @ 1..=100_000) => Ok(v as f64),
        _ => Err(format!("bad screen size {s:?}")),
    }
}

/// Owns the client connection: forwards events to it, sends a heartbeat when
/// idle, and swaps in each newly authenticated client (newest wins, so a
/// restarted client never waits for the old connection to time out).
fn forward(rx: Receiver<Msg>, tx: Sender<Msg>, client: Client) {
    let mut conn: Option<(u64, TcpStream, Session)> = None;
    let mut next_id = 0;
    loop {
        let event = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Msg::Event(ev)) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None, // heartbeat
            Err(RecvTimeoutError::Disconnected) => return,
            Ok(Msg::Connected(stream, session, size)) => {
                if let Some((_, old, _)) = conn.take() {
                    // Two clients running against one server would keep
                    // replacing each other; this line makes that visible.
                    log("a new client replaced the previous one".into());
                    let _ = old.shutdown(Shutdown::Both);
                }
                next_id += 1;
                stream.set_nodelay(true).ok();
                // A client that stops reading must not stall us.
                stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                // The client sends nothing after the handshake, so a read
                // returning means it went away.
                let Ok(mut reader) = stream.try_clone() else {
                    log("could not watch the new connection; dropping it".into());
                    *client.lock().unwrap() = None; // the old one is gone too
                    continue;
                };
                let (closed, id) = (tx.clone(), next_id);
                thread::spawn(move || {
                    let _ = io::copy(&mut reader, &mut io::sink());
                    let _ = closed.send(Msg::Closed(id));
                });
                *client.lock().unwrap() = Some((next_id, size));
                conn = Some((next_id, stream, session));
                continue;
            }
            Ok(Msg::Closed(id)) => {
                if conn.as_ref().is_some_and(|(current, ..)| *current == id) {
                    conn = None;
                    *client.lock().unwrap() = None;
                    log("client disconnected".into());
                }
                continue;
            }
        };
        let Some((_, stream, session)) = &mut conn else {
            continue;
        };
        let json = event.map_or(String::new(), |ev| {
            serde_json::to_string(&ev).expect("serialize event")
        });
        if stream.write_all(session.seal(&json).as_bytes()).is_err() {
            // Ends the reader thread, which reports Closed.
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}
