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
        let reset = MenuItem::new("Reset camera", true, None);
        let exit = MenuItem::new("Exit", true, None);
        menu.append_items(&[&show, &camera, &reset, &PredefinedMenuItem::separator(), &exit])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(video_engine::CAMERA_NAME)
            .with_icon(icon())
            .build()?;

        let (show_id, camera_id, reset_id, exit_id) = (show.id().clone(), camera.id().clone(), reset.id().clone(), exit.id().clone());
        let c = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            if e.id == show_id {
                show_window(hwnd, &c);
            } else if e.id == camera_id {
                let _ = engine.lock().unwrap().send(EngineCommand::ToggleCamera);
            } else if e.id == reset_id {
                let _ = engine.lock().unwrap().send(EngineCommand::ResetCamera);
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

fn icon() -> Icon {
    Icon::from_rgba(crate::ICON_RGBA.to_vec(), crate::ICON_SIZE, crate::ICON_SIZE).expect("valid icon")
}
