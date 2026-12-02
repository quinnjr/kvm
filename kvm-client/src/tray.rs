//! Windows tray icon with "Settings…" and "Quit".

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use winapi::um::winuser::{DispatchMessageW, GetMessageW, MSG, TranslateMessage};

/// Shows the tray icon. It lives on its own thread because it needs a
/// Windows message loop to receive clicks.
pub fn spawn() {
    std::thread::spawn(|| {
        let menu = Menu::new();
        let settings = MenuItem::new("Settings…", true, None);
        let quit = MenuItem::new("Quit kvm-client", true, None);
        menu.append(&settings).expect("build tray menu");
        menu.append(&quit).expect("build tray menu");
        let (settings_id, quit_id) = (settings.id().clone(), quit.id().clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            if e.id == quit_id {
                std::process::exit(0); // also releases any input hooks
            } else if e.id == settings_id {
                open_settings();
            }
        })));

        let _tray = TrayIconBuilder::new()
            .with_tooltip("kvm-client")
            .with_icon(icon())
            .with_menu(Box::new(menu))
            .build()
            .expect("create tray icon");

        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

/// Runs `<this exe> --settings` as a separate process (a process can only
/// ever create one GUI event loop). If the user saves, restart to apply.
fn open_settings() {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(true, Ordering::SeqCst) {
        return; // already showing
    }
    std::thread::spawn(|| {
        let exe = std::env::current_exe().expect("current exe");
        let saved = Command::new(&exe)
            .arg("--settings")
            .status()
            .is_ok_and(|s| s.success());
        if saved {
            Command::new(&exe).spawn().expect("restart");
            std::process::exit(0);
        }
        OPEN.store(false, Ordering::SeqCst);
    });
}

/// A filled circle drawn in code, so there's no image file to ship.
fn icon() -> Icon {
    const N: u32 = 32;
    const RGB: [u8; 3] = [0x2e, 0xb8, 0x72]; // green
    let mut px = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let alpha = if dx * dx + dy * dy <= 15.0 * 15.0 {
                255
            } else {
                0
            };
            px.extend_from_slice(&[RGB[0], RGB[1], RGB[2], alpha]);
        }
    }
    Icon::from_rgba(px, N, N).expect("tray icon image")
}
