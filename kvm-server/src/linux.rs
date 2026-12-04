//! Linux input: keyboards and mice are read straight from /dev/input (evdev)
//! and taken over exclusively, so every event comes here first. Whatever
//! isn't forwarded is passed on to the desktop through a virtual twin of each
//! device (/dev/uinput), with the same ids and properties so the desktop
//! treats it the same (e.g. touchpad disable-while-typing, TrackPoint
//! scrolling). This works the same under X11 and Wayland.
//!
//! The kernel reports how far the mouse moved, not where the cursor is, so the
//! cursor position is estimated by adding up the movement, clamped to the
//! screen. Pointer acceleration makes the estimate drift; pushing against the
//! edge brings the two back in line, so crossing over may take a little more
//! push than expected. Touchpads and tablets aren't taken over: they keep
//! working here but aren't forwarded. Keys rdev has no name for (media keys,
//! F13 and up) work here but aren't forwarded. Keyboard lights (Caps Lock)
//! no longer follow this machine's state while kvm-server runs.
//!
//! Taking devices over puts us ahead of the lock screen, which Windows' hooks
//! never are, so input is only forwarded while logind says the session in
//! front of this machine's screen (seat0) is ours, graphical and unlocked.
//! Locked, switched to a text console or another user, or unable to tell:
//! nothing is forwarded and control comes back here. This
//! relies on the lock screen telling logind (GNOME, KDE and Cinnamon do;
//! plain i3lock, slock and swaylock don't, so don't rely on those while
//! kvm-server runs). X started with startx/xinit registers as a text console,
//! so it never forwards: log in through a display manager.

use crate::server::{Rect, State};
use evdev::uinput::VirtualDevice;
use evdev::{
    Device, EventType as Ev, InputEvent, KeyCode as K, RelativeAxisCode as Rel, SynchronizationCode,
};
use rdev::{Button, EventType, Key};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Our virtual devices' names start with this, so we never take them over.
const PREFIX: &str = "kvm-server: ";

/// What to run so kvm-server may read /dev/input and write /dev/uinput.
/// (The .deb and .rpm packages already install the udev rule and load
/// uinput: only the usermod step is left.)
const SETUP: &str = "\
sudo usermod -aG input $USER
echo 'KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\", OPTIONS+=\"static_node=uinput\"' \\
  | sudo tee /etc/udev/rules.d/60-kvm-uinput.rules
sudo modprobe uinput && sudo udevadm control --reload && sudo udevadm trigger";

/// Shown while no keyboard or mouse could be taken over.
fn setup_problem(why: &str) -> crate::app::Problem {
    crate::app::Problem {
        title: "Needs access to the keyboard and mouse".into(),
        detail: format!(
            "{why}. Run these once, then sign out and back in. (Members of the input \
             group can read every keystroke, so only add users you trust. If you \
             installed the .deb or .rpm, only the first line is needed.)"
        ),
        commands: Some(SETUP.into()),
    }
}

/// Why input isn't forwarded right now (locked, another session...), if so.
static NOT_FORWARDING: Mutex<Option<String>> = Mutex::new(None);

pub fn not_forwarding() -> Option<String> {
    NOT_FORWARDING.lock().unwrap().clone()
}

/// Mouse buttons physically down, one bit per BTN_LEFT.. code.
static BUTTONS: AtomicU8 = AtomicU8::new(0);

type Open = Arc<Mutex<HashSet<PathBuf>>>;

/// Devices that couldn't be taken over, and when.
static FAILED: LazyLock<Mutex<HashMap<PathBuf, Instant>>> = LazyLock::new(Default::default);

/// A virtual device standing in for a taken-over one.
struct Twin {
    out: VirtualDevice,
    /// Has REL_Y, so it can nudge the cursor (see keep_awake).
    mouse: bool,
}

/// From the device threads to the input thread.
enum Msg {
    /// A device was taken over; its events go back out through this twin.
    Added(usize, Twin),
    /// One or more complete reports from a device.
    Events(usize, Vec<InputEvent>),
    /// The device went away.
    Gone(usize),
}

/// True while the graphical session is active and unlocked (see the top of
/// the file), as last seen at UNLOCKED_AT (ms since START).
static UNLOCKED: AtomicBool = AtomicBool::new(false);
static UNLOCKED_AT: AtomicU64 = AtomicU64::new(0);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_ms() -> u64 {
    START.elapsed().as_millis() as u64
}

pub fn init() {
    // Suspended (Ctrl+Z in its terminal), we'd hold the keyboard and mouse
    // without passing anything on: no way to type `fg` again. Same for a
    // background job stopped for writing to the terminal.
    unsafe {
        libc::signal(libc::SIGTSTP, libc::SIG_IGN);
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
    }
    // Ask logind off the input thread, so a slow D-Bus never stalls input.
    let mut last = None;
    watch_session(&mut last);
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(500));
            watch_session(&mut last);
        }
    });
}

/// May input be forwarded to the client right now? Only on a fresh answer:
/// a hung D-Bus must not leave an old "unlocked" standing.
pub fn may_forward() -> bool {
    let age = now_ms().saturating_sub(UNLOCKED_AT.load(Ordering::Relaxed));
    UNLOCKED.load(Ordering::Relaxed) && age < 2000
}

/// Updates UNLOCKED, logging when the answer (or the reason) changes.
fn watch_session(last: &mut Option<Result<bool, String>>) {
    let now = session_unlocked().map_err(|e| e.to_string());
    UNLOCKED.store(now == Ok(true), Ordering::Relaxed);
    UNLOCKED_AT.store(now_ms(), Ordering::Relaxed);
    if last.as_ref() != Some(&now) {
        let why = match &now {
            Ok(true) => None,
            Ok(false) => Some("this computer is locked".to_string()),
            Err(e) => Some(e.clone()),
        };
        match &why {
            Some(why) => crate::app::info(format!("not sharing: {why}")),
            None if last.is_some() => crate::app::info("sharing again: session unlocked"),
            None => {}
        }
        *NOT_FORWARDING.lock().unwrap() = why;
        crate::app::repaint();
        *last = Some(now);
    }
}

/// Is the session in front of the physical seat (whose keyboard and mouse
/// we hold) ours, graphical and unlocked? Remote sessions (SSH, xrdp) and
/// other users' sessions don't count, whichever one started us.
fn session_unlocked() -> zbus::Result<bool> {
    use zbus::zvariant::{OwnedObjectPath, OwnedValue};
    const SESSION: &str = "org.freedesktop.login1.Session";
    let bus = zbus::blocking::connection::Builder::system()?
        .method_timeout(Duration::from_secs(1))
        .build()?;
    let get = |path: &str, iface: &str, name: &str| -> zbus::Result<OwnedValue> {
        let reply = bus.call_method(
            Some("org.freedesktop.login1"),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )?;
        reply.body().deserialize()
    };
    let no = |why: &str| Err(zbus::Error::Failure(why.into()));

    let seat = "/org/freedesktop/login1/seat/seat0";
    let active = get(seat, "org.freedesktop.login1.Seat", "ActiveSession")?;
    let (id, session) = <(String, OwnedObjectPath)>::try_from(active)?;
    if id.is_empty() {
        return no("no session at the screen");
    }
    let session = session.as_str();
    let (uid, _) = <(u32, OwnedObjectPath)>::try_from(get(session, SESSION, "User")?)?;
    if uid != unsafe { libc::getuid() } {
        return no("someone else's session is at the screen");
    }
    let kind = String::try_from(get(session, SESSION, "Type")?)?;
    if kind != "x11" && kind != "wayland" {
        return no("the screen isn't showing a graphical session");
    }
    Ok(!bool::try_from(get(session, SESSION, "LockedHint")?)?)
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "kvm-server".into())
}

/// The X11 (or XWayland) screen, which spans all monitors. Asked at most every
/// 2 s: each ask opens an X connection, and this is called for every move.
pub fn desktop() -> Rect {
    thread_local!(static CACHE: Cell<Option<(Instant, Rect)>> = const { Cell::new(None) });
    CACHE.with(|cache| {
        if let Some((when, rect)) = cache.get()
            && when.elapsed() < Duration::from_secs(2)
        {
            return rect;
        }
        let rect = match (rdev::display_size(), cache.get()) {
            (Ok((w, h)), _) => Rect {
                x: 0.0,
                y: 0.0,
                w: w.max(1) as f64,
                h: h.max(1) as f64,
            },
            (Err(_), Some((_, last))) => last,
            // Reported by the device scan (this may be the input thread,
            // which must never wait on anything); asked again in 2 s.
            (Err(_), None) => Rect {
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
            },
        };
        cache.set(Some((Instant::now(), rect)));
        rect
    })
}

/// Monitors aren't told apart: the whole screen counts as one.
pub fn monitor_at(_x: f64, _y: f64) -> Rect {
    desktop()
}

/// Nothing to do: input is swallowed while forwarding, so the real cursor
/// stays where it crossed over and comes back from there.
pub fn set_cursor(_x: f64, _y: f64) {}

pub fn primary_center() -> (f64, f64) {
    let d = desktop();
    (d.x + d.w / 2.0, d.y + d.h / 2.0)
}

pub fn button_down() -> bool {
    BUTTONS.load(Ordering::Relaxed) != 0
}

/// Takes over the keyboards and mice and feeds their events to `state` on
/// this thread, until the process exits. Exiting (or crashing) gives the
/// devices back: the kernel drops the takeover when their files close.
pub fn capture(state: State) {
    let (tx, rx) = channel();
    let open = Open::default();
    // Pick up devices plugged in later (e.g. a Bluetooth mouse waking up),
    // and those we may use once the setup is done.
    thread::spawn(move || {
        loop {
            scan(&tx, &open);
            if open.lock().unwrap().is_empty() {
                let why = match std::fs::read_dir("/dev/input") {
                    Err(e) => format!("can't read /dev/input: {e}"),
                    Ok(_) => "found no keyboard or mouse it may take over".into(),
                };
                crate::app::set_problem("devices", Some(setup_problem(&why)));
            } else {
                crate::app::set_problem("devices", None);
            }
            let display = rdev::display_size().err().map(|e| crate::app::Problem {
                title: "Can't read the screen size".into(),
                detail: format!(
                    "{e:?}. KVM Server needs an X11 or XWayland display; until then it \
                     assumes 1920x1080."
                ),
                commands: None,
            });
            crate::app::set_problem("display", display);
            thread::sleep(Duration::from_secs(2));
        }
    });

    let mut input = Input {
        state,
        twins: HashMap::new(),
        cursor: primary_center(),
        nudged: Instant::now(),
        forwarded: Instant::now(),
    };
    loop {
        let result = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Msg::Added(id, twin)) => {
                input.twins.insert(id, twin);
                Ok(())
            }
            Ok(Msg::Events(id, events)) => input.handle(id, events),
            Ok(Msg::Gone(id)) => {
                input.twins.remove(&id);
                Ok(())
            }
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Err(e) = result.and_then(|()| input.keep_awake()) {
            // Input would stop reaching this desktop: give the devices back
            // (their files close on exec) and start afresh, saying why.
            restart(&format!(
                "a virtual input device failed ({e}), so KVM Server restarted"
            ));
        }
    }
}

/// Replaces this process with a fresh copy of itself, which shows `why`.
fn restart(why: &str) -> ! {
    use std::os::unix::process::CommandExt;
    eprintln!("{why}");
    let exe = std::env::current_exe();
    let err = match exe {
        Ok(exe) => std::process::Command::new(exe)
            .env("KVM_RESTARTED_BECAUSE", why)
            .exec(),
        Err(e) => e,
    };
    eprintln!("restart failed: {err}");
    std::process::exit(1)
}

/// A virtual device that looks like `dev` to the desktop.
fn twin(dev: &Device) -> std::io::Result<Twin> {
    let mut name = format!("{PREFIX}{}", dev.name().unwrap_or("input"));
    // The kernel allows 80 bytes including the terminating NUL.
    while name.len() > 78 {
        name.pop();
    }
    let mut twin = VirtualDevice::builder()?
        .name(&name)
        .input_id(dev.input_id())
        .with_properties(dev.properties())?;
    if let Some(keys) = dev.supported_keys() {
        twin = twin.with_keys(keys)?;
    }
    let axes = dev.supported_relative_axes();
    if let Some(axes) = axes {
        twin = twin.with_relative_axes(axes)?;
    }
    Ok(Twin {
        out: twin.build()?,
        mouse: axes.is_some_and(|a| a.contains(Rel::REL_Y)),
    })
}

/// Takes over every keyboard and mouse not taken over yet; returns how many
/// were.
fn scan(tx: &Sender<Msg>, open: &Open) -> usize {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let Ok(dir) = std::fs::read_dir("/dev/input") else {
        return 0;
    };
    let mut taken = 0;
    for path in dir.flatten().map(|entry| entry.path()) {
        let is_event = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("event"));
        if !is_event || open.lock().unwrap().contains(&path) {
            continue;
        }
        let Ok(probe) = Device::open(&path) else {
            continue;
        };
        if !wanted(&probe) {
            continue;
        }
        // A device that couldn't be taken over (another program holds it,
        // say) is only retried once a minute.
        if FAILED
            .lock()
            .unwrap()
            .get(&path)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            continue;
        }
        // Make the way back out first, so the desktop has picked it up by
        // the time input starts arriving through it.
        let twin = match twin(&probe) {
            Ok(twin) => twin,
            Err(e) => {
                crate::app::warn(format!("can't create a virtual input device: {e}"));
                FAILED.lock().unwrap().insert(path, Instant::now());
                continue;
            }
        };
        // A key held while we take over (say, the Enter that started us)
        // would have its release go to the twin, which never pressed it, and
        // stay stuck down for the desktop. Wait it out.
        let held = |dev: &Device| {
            dev.get_key_state()
                .is_ok_and(|keys| keys.iter().next().is_some())
        };
        let start = Instant::now();
        while held(&probe) && start.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(20));
        }
        if held(&probe) {
            continue; // still held: try again on the next scan
        }
        // A fresh handle, grabbed at once: the probe's queue filled up while
        // we waited (and may have overflowed), this one's holds next to
        // nothing.
        drop(probe);
        let Ok(mut dev) = Device::open(&path) else {
            continue;
        };
        if let Err(e) = dev.grab() {
            crate::app::warn(format!("can't take over {}: {e}", path.display()));
            FAILED.lock().unwrap().insert(path, Instant::now());
            continue;
        }
        // The desktop already saw whatever queued up before the grab: drop it
        // rather than pass it on a second time.
        if dev.set_nonblocking(true).is_ok() {
            // (Events only leave evdev's buffer once iterated.)
            for _ in 0..1000 {
                match dev.fetch_events() {
                    Ok(events) => events.for_each(drop),
                    Err(_) => break, // drained
                }
            }
            let _ = dev.set_nonblocking(false);
        }
        crate::app::info(format!("using {}", dev.name().unwrap_or("?")));
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let _ = tx.send(Msg::Added(id, twin));
        open.lock().unwrap().insert(path.clone());
        let (tx, open) = (tx.clone(), open.clone());
        thread::spawn(move || {
            // Each fetch is one or more complete reports.
            while let Ok(events) = dev.fetch_events() {
                if tx.send(Msg::Events(id, events.collect())).is_err() {
                    return;
                }
            }
            // Unplugged. Whatever it still held down never gets a release
            // from the kernel: release it ourselves, wherever it went.
            let held = dev.cached_state().key_vals();
            let releases = held.iter().flat_map(|keys| keys.iter());
            let releases = releases.map(|k| InputEvent::new(Ev::KEY.0, k.0, 0));
            let _ = tx.send(Msg::Events(id, releases.collect()));
            let _ = tx.send(Msg::Gone(id));
            open.lock().unwrap().remove(&path);
        });
        taken += 1;
    }
    taken
}

/// Keyboards and mice, not touchpads, tablets, power buttons or our twins.
fn wanted(dev: &Device) -> bool {
    let keyboard = dev
        .supported_keys()
        .is_some_and(|k| k.contains(K::KEY_A) && k.contains(K::KEY_SPACE));
    let mouse = dev
        .supported_relative_axes()
        .is_some_and(|r| r.contains(Rel::REL_X) && r.contains(Rel::REL_Y));
    !dev.name().unwrap_or("").starts_with(PREFIX) && (keyboard || mouse)
}

struct Input {
    state: State,
    /// Each taken-over device's virtual twin, by device id.
    twins: HashMap<usize, Twin>,
    /// Estimated cursor position while this machine has control.
    cursor: (f64, f64),
    /// Last keep_awake nudge.
    nudged: Instant,
    /// Last time input went to the client.
    forwarded: Instant,
}

impl Input {
    fn handle(&mut self, id: usize, events: Vec<InputEvent>) -> std::io::Result<()> {
        let mut report = Vec::new();
        for ev in events {
            if ev.event_type() != Ev::SYNCHRONIZATION {
                report.push(ev);
            } else if ev.code() == SynchronizationCode::SYN_REPORT.0 {
                self.report(id, &report)?;
                report.clear();
            }
        }
        self.report(id, &report)
    }

    /// One report: everything a device saw at one moment.
    fn report(&mut self, id: usize, events: &[InputEvent]) -> std::io::Result<()> {
        let mut pass = Vec::new();
        let mut motion = Vec::new();
        let (mut dx, mut dy) = (0.0, 0.0);
        for &ev in events {
            let value = ev.value();
            let rdev = match (ev.event_type(), ev.code()) {
                (Ev::KEY, code) => key_event(K(code), value),
                (Ev::RELATIVE, code) if code == Rel::REL_X.0 => {
                    dx += value as f64;
                    motion.push(ev);
                    continue;
                }
                (Ev::RELATIVE, code) if code == Rel::REL_Y.0 => {
                    dy += value as f64;
                    motion.push(ev);
                    continue;
                }
                (Ev::RELATIVE, code) if code == Rel::REL_WHEEL.0 => Some(EventType::Wheel {
                    delta_x: 0,
                    delta_y: value.into(),
                }),
                (Ev::RELATIVE, code) if code == Rel::REL_HWHEEL.0 => Some(EventType::Wheel {
                    delta_x: value.into(),
                    delta_y: 0,
                }),
                _ => None,
            };
            let keep = match rdev {
                Some(rdev) => self.state.on_event(rdev),
                // Smooth-scroll steps, unnamed keys, scan codes: they go
                // wherever input is going, but only this machine can use them.
                // Releases always pass, for keys held since before crossing
                // (the kernel ignores a release for a key that isn't down).
                None => !self.state.active || (ev.event_type() == Ev::KEY && value == 0),
            };
            if keep {
                pass.push(ev);
            }
        }
        // X and Y of one report make one move, so diagonals stay diagonal.
        if !motion.is_empty() && self.mouse_move(dx, dy) {
            pass.extend(motion);
        }
        if self.state.active {
            self.forwarded = Instant::now();
        }
        match self.twins.get_mut(&id) {
            Some(twin) if !pass.is_empty() => twin.out.emit(&pass),
            _ => Ok(()),
        }
    }

    /// While forwarding, the desktop here sees no input at all, so it would
    /// blank, lock (which ends forwarding) or suspend. Every 30 s, nudge the
    /// cursor a pixel and back, which counts as activity everywhere. Only
    /// while someone is actually using the client: walk away (or lose the
    /// client) and this machine idles out and locks as usual.
    fn keep_awake(&mut self) -> std::io::Result<()> {
        let in_use = self.state.active && self.forwarded.elapsed() < Duration::from_secs(60);
        if !in_use || self.nudged.elapsed() < Duration::from_secs(30) {
            return Ok(());
        }
        self.nudged = Instant::now();
        let Some(mouse) = self.twins.values_mut().find(|twin| twin.mouse) else {
            return Ok(()); // no mouse taken over
        };
        let y = |v| InputEvent::new(Ev::RELATIVE.0, Rel::REL_Y.0, v);
        mouse.out.emit(&[y(-1)])?;
        mouse.out.emit(&[y(1)])
    }

    /// Feeds a move to the state machine in the coordinates it expects.
    fn mouse_move(&mut self, dx: f64, dy: f64) -> bool {
        if self.state.active {
            // As if the cursor were parked at the centre (see State::enter).
            let (cx, cy) = self.state.center;
            return self.state.on_event(EventType::MouseMove {
                x: cx + dx,
                y: cy + dy,
            });
        }
        let d = desktop();
        let x = (self.cursor.0 + dx).clamp(d.x, d.x + d.w - 1.0);
        let y = (self.cursor.1 + dy).clamp(d.y, d.y + d.h - 1.0);
        let keep = self.state.on_event(EventType::MouseMove { x, y });
        if keep {
            self.cursor = (x, y);
        }
        keep
    }
}

/// A key or button event as rdev names it (value 0 = up, 1 = down, 2 = auto-
/// repeat); None if rdev has no name for it.
fn key_event(code: K, value: i32) -> Option<EventType> {
    let down = value != 0;
    if let Some(button) = button(code) {
        let bit = 1 << (code.0 - K::BTN_LEFT.0);
        if down {
            BUTTONS.fetch_or(bit, Ordering::Relaxed);
        } else {
            BUTTONS.fetch_and(!bit, Ordering::Relaxed);
        }
        return Some(match down {
            true => EventType::ButtonPress(button),
            false => EventType::ButtonRelease(button),
        });
    }
    let key = key(code)?;
    Some(match down {
        true => EventType::KeyPress(key),
        false => EventType::KeyRelease(key),
    })
}

/// Side buttons are numbered as Windows does (back = 1, forward = 2): that's
/// what the client expects, whichever OS the server runs on.
fn button(code: K) -> Option<Button> {
    Some(match code {
        K::BTN_LEFT => Button::Left,
        K::BTN_RIGHT => Button::Right,
        K::BTN_MIDDLE => Button::Middle,
        K::BTN_SIDE => Button::Unknown(1),
        K::BTN_EXTRA => Button::Unknown(2),
        _ => return None,
    })
}

fn key(code: K) -> Option<Key> {
    use Key::*;
    Some(match code {
        K::KEY_ESC => Escape,
        K::KEY_1 => Num1,
        K::KEY_2 => Num2,
        K::KEY_3 => Num3,
        K::KEY_4 => Num4,
        K::KEY_5 => Num5,
        K::KEY_6 => Num6,
        K::KEY_7 => Num7,
        K::KEY_8 => Num8,
        K::KEY_9 => Num9,
        K::KEY_0 => Num0,
        K::KEY_MINUS => Minus,
        K::KEY_EQUAL => Equal,
        K::KEY_BACKSPACE => Backspace,
        K::KEY_TAB => Tab,
        K::KEY_Q => KeyQ,
        K::KEY_W => KeyW,
        K::KEY_E => KeyE,
        K::KEY_R => KeyR,
        K::KEY_T => KeyT,
        K::KEY_Y => KeyY,
        K::KEY_U => KeyU,
        K::KEY_I => KeyI,
        K::KEY_O => KeyO,
        K::KEY_P => KeyP,
        K::KEY_LEFTBRACE => LeftBracket,
        K::KEY_RIGHTBRACE => RightBracket,
        K::KEY_ENTER => Return,
        K::KEY_LEFTCTRL => ControlLeft,
        K::KEY_A => KeyA,
        K::KEY_S => KeyS,
        K::KEY_D => KeyD,
        K::KEY_F => KeyF,
        K::KEY_G => KeyG,
        K::KEY_H => KeyH,
        K::KEY_J => KeyJ,
        K::KEY_K => KeyK,
        K::KEY_L => KeyL,
        K::KEY_SEMICOLON => SemiColon,
        K::KEY_APOSTROPHE => Quote,
        K::KEY_GRAVE => BackQuote,
        K::KEY_LEFTSHIFT => ShiftLeft,
        K::KEY_BACKSLASH => BackSlash,
        K::KEY_Z => KeyZ,
        K::KEY_X => KeyX,
        K::KEY_C => KeyC,
        K::KEY_V => KeyV,
        K::KEY_B => KeyB,
        K::KEY_N => KeyN,
        K::KEY_M => KeyM,
        K::KEY_COMMA => Comma,
        K::KEY_DOT => Dot,
        K::KEY_SLASH => Slash,
        K::KEY_RIGHTSHIFT => ShiftRight,
        K::KEY_KPASTERISK => KpMultiply,
        K::KEY_LEFTALT => Alt,
        K::KEY_SPACE => Space,
        K::KEY_CAPSLOCK => CapsLock,
        K::KEY_F1 => F1,
        K::KEY_F2 => F2,
        K::KEY_F3 => F3,
        K::KEY_F4 => F4,
        K::KEY_F5 => F5,
        K::KEY_F6 => F6,
        K::KEY_F7 => F7,
        K::KEY_F8 => F8,
        K::KEY_F9 => F9,
        K::KEY_F10 => F10,
        K::KEY_F11 => F11,
        K::KEY_F12 => F12,
        K::KEY_NUMLOCK => NumLock,
        K::KEY_SCROLLLOCK => ScrollLock,
        K::KEY_KP7 => Kp7,
        K::KEY_KP8 => Kp8,
        K::KEY_KP9 => Kp9,
        K::KEY_KPMINUS => KpMinus,
        K::KEY_KP4 => Kp4,
        K::KEY_KP5 => Kp5,
        K::KEY_KP6 => Kp6,
        K::KEY_KPPLUS => KpPlus,
        K::KEY_KP1 => Kp1,
        K::KEY_KP2 => Kp2,
        K::KEY_KP3 => Kp3,
        K::KEY_KP0 => Kp0,
        K::KEY_KPDOT => KpDelete,
        K::KEY_102ND => IntlBackslash,
        K::KEY_KPENTER => Return, // rdev can't type KpReturn on Windows
        K::KEY_RIGHTCTRL => ControlRight,
        K::KEY_KPSLASH => KpDivide,
        K::KEY_RIGHTALT => AltGr,
        K::KEY_HOME => Home,
        K::KEY_UP => UpArrow,
        K::KEY_PAGEUP => PageUp,
        K::KEY_LEFT => LeftArrow,
        K::KEY_RIGHT => RightArrow,
        K::KEY_END => End,
        K::KEY_DOWN => DownArrow,
        K::KEY_PAGEDOWN => PageDown,
        K::KEY_INSERT => Insert,
        K::KEY_DELETE => Delete,
        K::KEY_PAUSE => Pause,
        K::KEY_LEFTMETA => MetaLeft,
        K::KEY_RIGHTMETA => MetaLeft, // nor MetaRight anywhere
        K::KEY_SYSRQ | K::KEY_PRINT => PrintScreen,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_buttons() {
        assert_eq!(key_event(K::KEY_A, 1), Some(EventType::KeyPress(Key::KeyA)));
        assert_eq!(key_event(K::KEY_A, 2), Some(EventType::KeyPress(Key::KeyA)));
        assert_eq!(
            key_event(K::KEY_A, 0),
            Some(EventType::KeyRelease(Key::KeyA))
        );
        assert_eq!(
            key_event(K::KEY_SYSRQ, 1),
            Some(EventType::KeyPress(Key::PrintScreen))
        );
        assert_eq!(key_event(K::KEY_F13, 1), None);

        assert!(!button_down());
        let side = key_event(K::BTN_SIDE, 1);
        assert_eq!(side, Some(EventType::ButtonPress(Button::Unknown(1))));
        assert!(button_down());
        key_event(K::BTN_SIDE, 0);
        assert!(!button_down());
    }
}
