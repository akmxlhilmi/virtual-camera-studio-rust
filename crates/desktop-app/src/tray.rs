//! Notification-area icon: show/hide the window, start/stop the camera, exit.
//! Handlers run on the UI thread's message loop, which keeps running while the window is
//! hidden; the window is shown and hidden through its HWND because a hidden eframe window
//! does not process viewport commands until it repaints.

use crossbeam_channel::Sender;
use eframe::egui;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use video_engine::EngineCommand;
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow},
};

pub struct Tray {
    _icon: TrayIcon,
    hwnd: isize,
}

/// Engine the tray talks to; replaced when the engine is restarted.
pub type EngineSlot = Arc<Mutex<Sender<EngineCommand>>>;

impl Tray {
    /// Must be created on the UI thread (Windows delivers tray messages to it).
    pub fn new(hwnd: isize, ctx: egui::Context, engine: EngineSlot, exiting: Arc<AtomicBool>) -> Result<Self, Box<dyn std::error::Error>> {
        let menu = Menu::new();
        let show = MenuItem::new("Show studio", true, None);
        let camera = MenuItem::new("Start / stop camera", true, None);
        let exit = MenuItem::new("Exit", true, None);
        menu.append_items(&[&show, &camera, &PredefinedMenuItem::separator(), &exit])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(video_engine::CAMERA_NAME)
            .with_icon(icon())
            .build()?;

        let (show_id, camera_id, exit_id) = (show.id().clone(), camera.id().clone(), exit.id().clone());
        let c = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            if e.id == show_id {
                show_window(hwnd, &c);
            } else if e.id == camera_id {
                let _ = engine.lock().unwrap().send(EngineCommand::ToggleCamera);
            } else if e.id == exit_id {
                // ui() sees the flag on the next frame and closes the viewport.
                exiting.store(true, Ordering::Relaxed);
                show_window(hwnd, &c);
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                show_window(hwnd, &ctx);
            }
        }));
        Ok(Self { _icon: icon, hwnd })
    }

    pub fn hide_window(&self) {
        unsafe {
            let _ = ShowWindow(HWND(self.hwnd as _), SW_HIDE);
        }
    }
}

fn show_window(hwnd: isize, ctx: &egui::Context) {
    unsafe {
        let h = HWND(hwnd as _);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = SetForegroundWindow(h);
    }
    ctx.request_repaint();
}

/// 32x32 camera glyph: dark body, lens ring, red "live" dot.
fn icon() -> Icon {
    const N: i32 = 32;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let body = (3..29).contains(&x) && (8..26).contains(&y);
            let d2 = (x - 15) * (x - 15) + (y - 17) * (y - 17);
            let px = if (x - 24) * (x - 24) + (y - 11) * (y - 11) <= 4 {
                [230, 40, 40, 255]
            } else if body && d2 <= 16 {
                [120, 190, 255, 255]
            } else if body && d2 <= 36 {
                [20, 20, 24, 255]
            } else if body {
                [70, 80, 95, 255]
            } else {
                [0, 0, 0, 0]
            };
            rgba.extend_from_slice(&px);
        }
    }
    Icon::from_rgba(rgba, N as u32, N as u32).expect("valid icon")
}
