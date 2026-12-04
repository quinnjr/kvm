//! Platform-independent server: the edge-crossing state machine and the
//! network side. Input capture and screen geometry live in `platform`
//! (win.rs or linux.rs); the window in gui.rs. See main.rs for an overview.

use crate::app::{self, Problem};
use crate::config::Edge;
use crate::platform::{self, button_down, desktop, monitor_at, primary_center, set_cursor};
use crate::proto::{self, SERVICE, Session};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use rdev::{EventType, Key};
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The connected client: (connection number, screen size), or None.
type Client = Arc<Mutex<Option<(u64, (f64, f64))>>>;

/// Everything the network thread reacts to.
enum Msg {
    /// From the input hook: forward to the client.
    Event(EventType),
    /// From a handshake thread: a client proved the password to the
    /// listener with this number.
    Connected(u64, TcpStream, Session, (f64, f64)),
    /// From a connection's reader thread: that connection closed.
    Closed(u64),
    /// The settings changed: drop the client (it reconnects under them),
    /// and accept only clients of the listener with this number from now on.
    Drop(u64),
}

fn log(msg: String) {
    app::info(msg);
}

/// Shared between the input thread, the network threads and the window.
/// The input thread only touches atomics and the `client` lock (held for
/// moments), never anything the window could hold for long.
pub struct Shared {
    client: Client,
    /// Which side the client's screen is on: false = left, true = right.
    right: AtomicBool,
    /// Sharing paused: nothing crosses over.
    pub paused: Arc<AtomicBool>,
    /// The window asked to hand control over now (at the next mouse move).
    switch_now: AtomicBool,
    /// Input currently goes to the client.
    active: AtomicBool,
    pub status: Mutex<Status>,
}

/// What the window shows about the network side.
#[derive(Default, Clone)]
pub struct Status {
    /// The port, while listening.
    pub listening: Option<u16>,
    pub client: Option<ClientInfo>,
}

#[derive(Clone)]
pub struct ClientInfo {
    pub addr: SocketAddr,
    pub size: (f64, f64),
    pub since: Instant,
}

impl Shared {
    pub fn edge(&self) -> Edge {
        if self.right.load(Ordering::Relaxed) {
            Edge::Right
        } else {
            Edge::Left
        }
    }

    pub fn set_edge(&self, edge: Edge) {
        self.right.store(edge == Edge::Right, Ordering::Relaxed);
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn switch_now(&self) {
        self.switch_now.store(true, Ordering::Relaxed);
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

/// A screen area in pixels.
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// The edge-crossing state machine, fed every local input event.
pub struct State {
    tx: Sender<Msg>, // to the network thread
    shared: Arc<Shared>,
    client: Client,
    conn: u64, // connection we crossed over to
    edge: Edge,
    local: Rect,            // whole desktop
    crossed: Rect,          // the monitor we crossed over from
    remote: (f64, f64),     // client screen size
    pub active: bool,       // true = input goes to the client
    pub center: (f64, f64), // local cursor is parked here while active
    pos: (f64, f64),        // virtual cursor position on the client
    held: Vec<EventType>,   // presses sent to the client and not yet released
    /// Last key pressed on this machine and when: Windows auto-repeats only
    /// that key, and its repeats must not leak to the client after crossing.
    last_local: Option<(Key, Instant)>,
}

impl State {
    fn send(&self, ev: EventType) {
        let _ = self.tx.send(Msg::Event(ev)); // the network thread lives as long as we do
    }

    /// Handles one local input event; true = let it through locally, false =
    /// swallow it (it was forwarded, or is part of a crossing).
    pub fn on_event(&mut self, ev: EventType) -> bool {
        let client = *self.client.lock().unwrap();
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let allowed = platform::may_forward() && !paused;
        match client {
            Some((id, size)) if !self.active => (self.conn, self.remote) = (id, size),
            Some((id, _)) if id == self.conn && allowed => {}
            _ if self.active => {
                // The client we were controlling went away (or was replaced),
                // or this machine got locked.
                self.leave();
                // Only releases belong here: a click or key meant for the
                // client must not land on whatever sits at the edge.
                return matches!(ev, EventType::KeyRelease(_) | EventType::ButtonRelease(_));
            }
            _ => {
                // Nobody connected: nothing to switch to either.
                self.shared.switch_now.store(false, Ordering::Relaxed);
                return true;
            }
        }

        if !self.active {
            self.edge = self.shared.edge(); // the window may have changed it
            let switch = self.shared.switch_now.load(Ordering::Relaxed);
            if switch && !allowed {
                self.shared.switch_now.store(false, Ordering::Relaxed);
            }
            match ev {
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
                    if (hit || switch) && !button_down() && allowed {
                        self.shared.switch_now.store(false, Ordering::Relaxed);
                        self.enter(x, y);
                        return false;
                    }
                }
                _ => {}
            }
            return true; // pass through locally
        }

        let out = match ev {
            EventType::KeyPress(Key::ScrollLock) => {
                self.leave();
                return false;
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
                    return false;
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
                return false;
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
                return true;
            }
            EventType::ButtonRelease(b) if !self.release(EventType::ButtonPress(b)) => {
                return true;
            }
            other => other,
        };
        self.send(out);
        false // swallow locally
    }

    /// Forgets a held press; false if it wasn't sent to the client.
    fn release(&mut self, press: EventType) -> bool {
        let found = self.held.iter().position(|p| *p == press);
        found.map(|i| self.held.swap_remove(i)).is_some()
    }

    fn enter(&mut self, x: f64, y: f64) {
        self.active = true;
        // Only an atomic: the window notices on its own (see `start`), since
        // anything that can block here would get the Windows hook removed.
        self.shared.active.store(true, Ordering::Relaxed);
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
        // No printing in here: a blocked console would stall input.
    }

    fn leave(&mut self) {
        self.active = false;
        self.shared.active.store(false, Ordering::Relaxed);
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

/// Starts input capture and the network side; returns what the window
/// needs to show and steer them.
pub fn start(edge: Edge) -> (Arc<Shared>, Net) {
    platform::init();
    let shared = Arc::new(Shared {
        client: Client::default(),
        right: AtomicBool::new(edge == Edge::Right),
        paused: Arc::default(),
        switch_now: AtomicBool::new(false),
        active: AtomicBool::new(false),
        status: Mutex::default(),
    });

    // Network I/O happens off the input thread: Windows silently removes a
    // low-level hook whose callback is too slow, and a stalled Linux input
    // thread would freeze this machine's keyboard and mouse.
    let (tx, rx) = channel::<Msg>();
    {
        let (tx, shared) = (tx.clone(), shared.clone());
        thread::spawn(move || forward(rx, tx, shared));
    }

    let state = State {
        tx: tx.clone(),
        shared: shared.clone(),
        client: shared.client.clone(),
        conn: 0,
        edge,
        local: desktop(),
        crossed: desktop(),
        remote: (1.0, 1.0),
        active: false,
        center: primary_center(),
        pos: (0.0, 0.0),
        held: Vec::new(),
        last_local: None,
    };
    thread::Builder::new()
        .name("input".into())
        .spawn(move || platform::capture(state))
        .expect("start the input thread");

    // Redraw the window when control changes hands (the input thread itself
    // must never wait on the window).
    {
        let shared = shared.clone();
        thread::spawn(move || {
            let mut was = false;
            loop {
                thread::sleep(Duration::from_millis(100));
                let now = shared.active();
                if now != was {
                    was = now;
                    app::repaint();
                }
            }
        });
    }

    let net = Net::new(tx, shared.clone());
    (shared, net)
}

/// The listening side: (re)started with the port and password whenever the
/// settings change, on a thread of its own so the window never waits.
pub struct Net {
    cmds: Sender<(u16, String)>,
}

impl Net {
    fn new(tx: Sender<Msg>, shared: Arc<Shared>) -> Self {
        let (cmds, rx) = channel::<(u16, String)>();
        thread::spawn(move || {
            let mut running: Option<(Arc<AtomicBool>, ServiceDaemon)> = None;
            let mut listener = 0;
            for (port, password) in rx {
                listener += 1;
                if let Some((stop, mdns)) = running.take() {
                    stop.store(true, Ordering::Relaxed);
                    let _ = mdns.shutdown();
                }
                // Handshakes the old listener started may still finish (under
                // the old password): this makes them count for nothing.
                let _ = tx.send(Msg::Drop(listener));
                shared.status.lock().unwrap().listening = None;
                app::repaint();
                if password.is_empty() {
                    continue; // nothing to listen for until there's a password
                }
                match listen(listener, port, password, &tx) {
                    Ok(started) => {
                        app::set_problem("port", None);
                        shared.status.lock().unwrap().listening = Some(port);
                        running = Some(started);
                    }
                    Err(e) => app::set_problem(
                        "port",
                        Some(Problem {
                            title: format!("Can't listen on port {port}"),
                            detail: format!(
                                "{e}. Another program, or another copy of KVM Server, may be \
                                 using it: choose a different port below."
                            ),
                            commands: None,
                        }),
                    ),
                }
                app::repaint();
            }
        });
        Self { cmds }
    }

    pub fn restart(&self, port: u16, password: &str) {
        let _ = self.cmds.send((port, password.to_string()));
    }
}

/// Binds the port, advertises it over mDNS and accepts clients until the
/// returned flag is set.
fn listen(
    id: u64,
    port: u16,
    password: String,
    tx: &Sender<Msg>,
) -> Result<(Arc<AtomicBool>, ServiceDaemon), String> {
    let listener = bind(port).map_err(|e| e.to_string())?;
    // Advertise ourselves so clients can find us without an address. mDNS is
    // link-local multicast, so this never leaves the LAN.
    let name = platform::hostname();
    let mdns = ServiceDaemon::new().map_err(|e| format!("mDNS: {e}"))?;
    let info = ServiceInfo::new(SERVICE, &name, &format!("{name}.local."), "", port, None)
        .map_err(|e| format!("mDNS: {e}"))?
        .enable_addr_auto();
    mdns.register(info).map_err(|e| format!("mDNS: {e}"))?;
    log(format!("listening on port {port} as {name}"));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, flag) = (tx.clone(), stop.clone());
    thread::spawn(move || accept(id, listener, password, tx, flag));
    Ok((stop, mdns))
}

/// Listens on all interfaces; `accept` drops anyone not on the private LAN.
/// Retries for a moment: after a settings change the previous listener may
/// still be closing.
fn bind(port: u16) -> io::Result<TcpListener> {
    for _ in 0..10 {
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) {
            return Ok(listener);
        }
        thread::sleep(Duration::from_millis(150));
    }
    TcpListener::bind(("0.0.0.0", port))
}

/// Accepts LAN connections and checks each one's password on its own thread,
/// so a slow or hostile peer can't hold up the real client.
fn accept(
    id: u64,
    listener: TcpListener,
    password: String,
    tx: Sender<Msg>,
    stop: Arc<AtomicBool>,
) {
    let password: Arc<str> = password.into();
    // Polled, so a settings change can stop it.
    if let Err(e) = listener.set_nonblocking(true) {
        app::error(format!("can't accept clients: {e}"));
        return;
    }
    while !stop.load(Ordering::Relaxed) {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(_) => continue,
        };
        // Accepted sockets may inherit non-blocking mode.
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        if !proto::is_lan(peer.ip()) {
            app::warn(format!("rejected {}: not a private LAN address", peer.ip()));
            continue;
        }
        let (tx, password) = (tx.clone(), password.clone());
        thread::spawn(move || match handshake(&stream, &password) {
            Ok((session, size)) => {
                log(format!(
                    "client {} connected ({}x{})",
                    peer.ip(),
                    size.0,
                    size.1
                ));
                let _ = tx.send(Msg::Connected(id, stream, session, size));
            }
            Err(e) => app::warn(format!("rejected {}: {e}", peer.ip())),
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
fn forward(rx: Receiver<Msg>, tx: Sender<Msg>, shared: Arc<Shared>) {
    let client = &shared.client;
    let set_status = |info: Option<ClientInfo>| {
        shared.status.lock().unwrap().client = info;
        app::repaint();
    };
    let mut conn: Option<(u64, TcpStream, Session)> = None;
    let mut next_id = 0;
    let mut listening = 0; // the listener whose clients count
    loop {
        let event = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Msg::Event(ev)) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None, // heartbeat
            Err(RecvTimeoutError::Disconnected) => return,
            Ok(Msg::Connected(from, stream, session, size)) => {
                if from != listening {
                    // Proved a password that's no longer the one.
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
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
                    set_status(None);
                    continue;
                };
                let (closed, id) = (tx.clone(), next_id);
                thread::spawn(move || {
                    let _ = io::copy(&mut reader, &mut io::sink());
                    let _ = closed.send(Msg::Closed(id));
                });
                *client.lock().unwrap() = Some((next_id, size));
                set_status(stream.peer_addr().ok().map(|addr| ClientInfo {
                    addr,
                    size,
                    since: Instant::now(),
                }));
                conn = Some((next_id, stream, session));
                continue;
            }
            Ok(Msg::Closed(id)) => {
                if conn.as_ref().is_some_and(|(current, ..)| *current == id) {
                    conn = None;
                    *client.lock().unwrap() = None;
                    set_status(None);
                    log("client disconnected".into());
                }
                continue;
            }
            Ok(Msg::Drop(listener)) => {
                listening = listener;
                if let Some((_, old, _)) = conn.take() {
                    let _ = old.shutdown(Shutdown::Both);
                    *client.lock().unwrap() = None;
                    set_status(None);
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
