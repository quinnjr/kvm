//! Windows input and screen: low-level hooks (rdev's grab) see and swallow
//! input; Win32 gives the monitor layout and moves the cursor.

use crate::server::{Rect, State};
use std::cell::RefCell;
use winapi::shared::windef::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, POINT};
use winapi::um::winuser::{
    GetAsyncKeyState, GetMonitorInfoW, GetSystemMetrics, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos, SetProcessDpiAwarenessContext, VK_LBUTTON,
    VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};

pub fn init() {
    // Physical pixels everywhere, so hook coordinates match screen metrics
    // even with display scaling (125%, 150%, ...).
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The hooks see nothing while Windows is locked, so there's nothing to check.
pub fn may_forward() -> bool {
    true
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "kvm-server".into())
}

/// Runs the input hooks on this thread until the process exits.
pub fn capture(state: State) {
    // The hooks run on this thread only, so a RefCell is enough.
    let state = RefCell::new(state);
    let hook = move |ev: rdev::Event| state.borrow_mut().on_event(ev.event_type).then_some(ev);
    if let Err(e) = rdev::grab(hook) {
        crate::app::set_problem(
            "capture",
            Some(crate::app::Problem {
                title: "Can't watch the keyboard and mouse".into(),
                detail: format!("Windows refused the input hooks ({e:?}). Restart KVM Server."),
                commands: None,
            }),
        );
    }
}

/// The whole Windows desktop (all monitors).
pub fn desktop() -> Rect {
    let m = |i| unsafe { GetSystemMetrics(i) } as f64;
    Rect {
        x: m(SM_XVIRTUALSCREEN),
        y: m(SM_YVIRTUALSCREEN),
        w: m(SM_CXVIRTUALSCREEN),
        h: m(SM_CYVIRTUALSCREEN),
    }
}

/// The monitor at (or nearest to) a point.
pub fn monitor_at(x: f64, y: f64) -> Rect {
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

pub fn set_cursor(x: f64, y: f64) {
    unsafe { SetCursorPos(x as i32, y as i32) };
}

/// Centre of the primary monitor (which always starts at 0,0).
pub fn primary_center() -> (f64, f64) {
    let m = |i| unsafe { GetSystemMetrics(i) } as f64;
    (m(SM_CXSCREEN) / 2.0, m(SM_CYSCREEN) / 2.0)
}

/// True while any mouse button is physically down (e.g. mid-drag).
pub fn button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(|vk| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
}

/// Windows' hooks see nothing while it's locked, so there's never a reason
/// to show.
pub fn not_forwarding() -> Option<String> {
    None
}
