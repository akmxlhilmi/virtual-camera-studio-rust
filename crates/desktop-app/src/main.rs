#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotkeys;
mod settings;
mod tray;

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use hotkeys::{Binding, Hotkeys};
use settings::Profile;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tray::Tray;
use video_engine::{
    ActivationMode, CameraState, EndMode, Engine, EngineCommand, Fit, MODES, TransitionKind, VideoScene, lock,
};

/// App icon as raw 64x64 RGBA (from assets/icon.ico's source), for the window and the tray.
const ICON_RGBA: &[u8] = include_bytes!("../../../assets/icon_64.rgba");
const ICON_SIZE: u32 = 64;

fn main() -> eframe::Result {
    tracing_subscriber::fmt::init();
    let icon = egui::IconData { rgba: ICON_RGBA.to_vec(), width: ICON_SIZE, height: ICON_SIZE };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 860.0]).with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("Rust Virtual Camera Studio", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

struct App {
    engine: Engine,
    hotkeys: Option<Hotkeys>,
    profile: Profile,
    path: PathBuf,
    texture: Option<TextureHandle>,
    last_seq: u64,
    warning: Option<String>,
    hotkey_errors: Vec<String>,
    scenes_dirty: bool,
    hotkeys_dirty: bool,
    seek_drag: Option<f64>,
    tray: Option<Tray>,
    tray_engine: tray::EngineSlot,
    /// Set by the tray's Exit item.
    exiting: Arc<AtomicBool>,
}

enum Act {
    Activate(u64),
    Remove(usize),
    Move(usize, isize),
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let path = settings::default_path();
        let (profile, mut warning) = settings::load(&path);
        let engine = start_engine(&profile);
        let hotkeys = Hotkeys::new(engine.sender())
            .map_err(|e| warning = Some(format!("Global hotkeys unavailable: {e}")))
            .ok();
        Self {
            tray: None,
            tray_engine: Arc::new(Mutex::new(engine.sender())),
            exiting: Arc::new(AtomicBool::new(false)),
            engine,
            hotkeys,
            profile,
            path,
            texture: None,
            last_seq: 0,
            warning,
            hotkey_errors: vec![],
            scenes_dirty: false,
            hotkeys_dirty: true,
            seek_drag: None,
        }
        .with_tray(cc)
    }

    fn with_tray(mut self, cc: &eframe::CreationContext<'_>) -> Self {
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => return self,
        };
        match Tray::new(hwnd, cc.egui_ctx.clone(), self.tray_engine.clone(), self.exiting.clone()) {
            Ok(t) => self.tray = Some(t),
            Err(e) => self.warning = Some(format!("Tray icon unavailable: {e}")),
        }
        self
    }

    /// After an engine crash: fresh engine, hotkeys re-pointed at it.
    fn restart_engine(&mut self) {
        self.hotkeys = None; // unregister before the new set claims the same keys
        self.engine = start_engine(&self.profile);
        *self.tray_engine.lock().unwrap() = self.engine.sender();
        self.hotkeys = Hotkeys::new(self.engine.sender())
            .map_err(|e| self.warning = Some(format!("Global hotkeys unavailable: {e}")))
            .ok();
        self.hotkeys_dirty = true;
        self.last_seq = u64::MAX;
    }

    fn bindings(&self) -> Vec<Binding> {
        let p = &self.profile;
        let mut b: Vec<Binding> = p
            .scenes
            .iter()
            .map(|s| Binding { label: format!("Scene '{}'", s.name), keys: s.hotkey.clone(), cmd: EngineCommand::SwitchScene(s.id) })
            .collect();
        for (label, keys, cmd) in [
            ("Next scene", &p.hotkeys.next, EngineCommand::NextScene),
            ("Previous scene", &p.hotkeys.previous, EngineCommand::PreviousScene),
            ("Pause/resume", &p.hotkeys.pause, EngineCommand::TogglePause),
            ("Restart", &p.hotkeys.restart, EngineCommand::Restart),
            ("Start/stop camera", &p.hotkeys.camera, EngineCommand::ToggleCamera),
            ("Reset camera", &p.hotkeys.reset_camera, EngineCommand::ResetCamera),
        ] {
            b.push(Binding { label: label.into(), keys: keys.clone(), cmd });
        }
        b
    }

    fn add_videos(&mut self) {
        let Some(files) = rfd::FileDialog::new()
            .add_filter("Video", &["mp4", "m4v", "mov", "avi", "mkv", "wmv"])
            .pick_files()
        else {
            return;
        };
        for path in files {
            let id = self.profile.scenes.iter().map(|s| s.id).max().unwrap_or(0) + 1;
            let hotkey = (1..=9)
                .map(|n| format!("Ctrl+Alt+{n}"))
                .find(|k| !self.profile.scenes.iter().any(|s| &s.hotkey == k))
                .unwrap_or_default();
            let name = path.file_stem().map_or("Video".into(), |s| s.to_string_lossy().into_owned());
            self.profile.scenes.push(VideoScene { hotkey, ..VideoScene::new(id, name, path) });
            self.profile.default_scene_id.get_or_insert(id);
        }
        self.scenes_dirty = true;
        self.hotkeys_dirty = true;
    }

    fn sync(&mut self) {
        // A camera reset (button, tray or shortcut) changes the identity; keep it in the profile.
        let identity = lock(&self.engine.status).camera_identity;
        if identity != self.profile.camera.identity {
            self.profile.camera.identity = identity;
            self.scenes_dirty = true;
        }
        if self.scenes_dirty {
            self.scenes_dirty = false;
            self.engine.send(EngineCommand::SetScenes(self.profile.scenes.clone(), self.profile.default_scene_id));
            self.engine.send(EngineCommand::SetTransition(self.profile.transition));
            if let Err(e) = settings::save(&self.path, &self.profile) {
                self.warning = Some(format!("Could not save profile: {e}"));
            }
        }
        if self.hotkeys_dirty {
            self.hotkeys_dirty = false;
            let bindings = self.bindings();
            if let Some(h) = &mut self.hotkeys {
                self.hotkey_errors = h.apply(&bindings);
            }
        }
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        let frame = lock(&self.engine.frame);
        if self.texture.is_some() && frame.seq == self.last_seq {
            return;
        }
        self.last_seq = frame.seq;
        // Copy out and unlock before converting: the engine thread needs this lock every frame.
        let (size, rgba) = ([frame.width as usize, frame.height as usize], frame.rgba.clone());
        drop(frame);
        let img = ColorImage::from_rgba_unmultiplied(size, &rgba);
        match &mut self.texture {
            Some(t) => t.set(img, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", img, TextureOptions::LINEAR)),
        }
    }
}

fn start_engine(profile: &Profile) -> Engine {
    let engine = Engine::start();
    engine.send(EngineCommand::SetOutputMode(profile.camera.mode()));
    engine.send(EngineCommand::SetCameraIdentity(profile.camera.identity));
    engine.send(EngineCommand::SetScenes(profile.scenes.clone(), profile.default_scene_id));
    engine.send(EngineCommand::SetTransition(profile.transition));
    if let Some(id) = profile.default_scene_id {
        engine.send(EngineCommand::SwitchScene(id));
    }
    engine
}

/// Per-scene picture and speed controls. Returns true if anything changed.
fn scene_picture_ui(ui: &mut egui::Ui, s: &mut VideoScene) -> bool {
    let before = (s.transform, s.speed);
    let t = &mut s.transform;
    ui.horizontal(|ui| {
        ui.checkbox(&mut t.mirror, "Mirror");
        egui::ComboBox::from_id_salt(("rot", s.id)).selected_text(format!("Rotate {}°", t.rotate)).show_ui(ui, |ui| {
            for r in [0, 90, 180, 270] {
                ui.selectable_value(&mut t.rotate, r, format!("{r}°"));
            }
        });
    });
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(("fit", s.id)).selected_text(format!("Fit: {:?}", t.fit)).show_ui(ui, |ui| {
            ui.selectable_value(&mut t.fit, Fit::Letterbox, "Letterbox");
            ui.selectable_value(&mut t.fit, Fit::Fill, "Fill (crop overflow)");
            ui.selectable_value(&mut t.fit, Fit::Stretch, "Stretch");
        });
        ui.add(egui::DragValue::new(&mut s.speed).range(0.25..=4.0).speed(0.01).suffix("x"));
    });
    ui.horizontal(|ui| {
        ui.label("Crop %");
        for (v, side) in t.crop.iter_mut().zip(["L", "T", "R", "B"]) {
            let mut pct = *v * 100.0;
            if ui.add(egui::DragValue::new(&mut pct).range(0.0..=45.0).speed(0.2).prefix(side)).changed() {
                *v = pct / 100.0;
            }
        }
    });
    before != (s.transform, s.speed)
}

fn mmss(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}", s / 60, s % 60)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.sync();
        let ctx = ui.ctx().clone();
        if self.exiting.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.update_texture(&ctx);
        ctx.request_repaint_after(Duration::from_millis(15));
        let status = lock(&self.engine.status).clone();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Rust Virtual Camera Studio");
                    if let Some(t) = &self.tray
                        && ui.button("Minimize to tray").on_hover_text("Keeps running; hotkeys still work").clicked()
                    {
                        t.hide_window();
                    }
                });
                if let Some(w) = &self.warning {
                    ui.colored_label(Color32::LIGHT_RED, w);
                }

                // Output preview
                let w = ui.available_width().min(800.0);
                if let Some(t) = &self.texture {
                    let [tw, th] = t.resolution();
                    ui.image((t.id(), egui::vec2(w, w * th as f32 / tw as f32)));
                }

                ui.horizontal(|ui| {
                    ui.label(format!("{} / {}", mmss(status.position), mmss(status.duration)));
                    if ui.button("Restart").clicked() {
                        self.engine.send(EngineCommand::Restart);
                    }
                    if ui.button(if status.paused { "Resume" } else { "Pause" }).clicked() {
                        self.engine.send(EngineCommand::TogglePause);
                    }
                    let dur = status.duration.as_secs_f64().max(0.001);
                    let mut pos = self.seek_drag.unwrap_or(status.position.as_secs_f64());
                    ui.spacing_mut().slider_width = 400.0;
                    let r = ui.add(egui::Slider::new(&mut pos, 0.0..=dur).show_value(false));
                    if r.dragged() {
                        self.seek_drag = Some(pos);
                    }
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        self.engine.send(EngineCommand::Seek(Duration::from_secs_f64(pos)));
                        self.seek_drag = None;
                    }
                });
                ui.label(format!(
                    "{} x {} | {} FPS target, {:.1} actual | Compose {:.1} ms | Dropped frames: {} | Output time {}",
                    status.mode.width,
                    status.mode.height,
                    status.mode.fps,
                    status.output_fps,
                    status.compose_ms,
                    status.dropped_frames,
                    mmss(status.output_time),
                ));
                if let Some(id) = status.loading {
                    let name = self.profile.scenes.iter().find(|s| s.id == id).map_or("", |s| &s.name);
                    ui.label(format!("Loading '{name}'..."));
                }
                if let Some(e) = &status.error {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::LIGHT_RED, e);
                        if status.crashed && ui.button("Restart engine").clicked() {
                            self.restart_engine();
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let tr = &mut self.profile.transition;
                    let before = *tr;
                    ui.label("Scene transition");
                    ui.selectable_value(&mut tr.kind, TransitionKind::Instant, "Instant");
                    ui.selectable_value(&mut tr.kind, TransitionKind::Crossfade, "Crossfade");
                    if tr.kind == TransitionKind::Crossfade {
                        ui.add(egui::Slider::new(&mut tr.duration_ms, 100..=1000).suffix(" ms"));
                    }
                    if *tr != before {
                        self.scenes_dirty = true;
                    }
                });

                ui.horizontal(|ui| {
                    let (text, colour) = match &status.camera {
                        CameraState::On if status.camera_in_use => {
                            (format!("Camera: ACTIVE (in use, {:.1} FPS to apps)", status.camera_fps), Color32::LIGHT_GREEN)
                        }
                        CameraState::On => ("Camera: ACTIVE (waiting for an app to open it)".to_string(), Color32::LIGHT_GREEN),
                        CameraState::Starting => ("Camera: starting...".to_string(), Color32::YELLOW),
                        CameraState::Off => ("Camera: OFF".to_string(), Color32::GRAY),
                        CameraState::Error(e) => (format!("Camera: {e}"), Color32::LIGHT_RED),
                    };
                    let running = matches!(status.camera, CameraState::On | CameraState::Starting);
                    if ui.add_enabled(!running, egui::Button::new("Start Camera")).clicked() {
                        self.engine.send(EngineCommand::StartCamera);
                    }
                    if ui.add_enabled(running, egui::Button::new("Stop Camera")).clicked() {
                        self.engine.send(EngineCommand::StopCamera);
                    }
                    if ui
                        .button("Reset camera")
                        .on_hover_text("Restarts under a new device name; the next app you open sees a different camera")
                        .clicked()
                    {
                        self.engine.send(EngineCommand::ResetCamera);
                    }
                    ui.label(format!("'{}'", status.camera_name));
                    let current = self.profile.camera.mode();
                    let label = |m: video_engine::Mode| format!("{}p{}", m.height, m.fps);
                    egui::ComboBox::from_id_salt("mode").selected_text(label(current)).show_ui(ui, |ui| {
                        for m in MODES {
                            if ui.selectable_label(m == current, label(m)).clicked() && m != current {
                                self.profile.camera = m.into();
                                self.engine.send(EngineCommand::SetOutputMode(m));
                                self.scenes_dirty = true; // saves the profile
                            }
                        }
                    })
                    .response
                    .on_hover_text("Changing the format restarts the camera; apps using it must reopen it.");
                    ui.colored_label(colour, text);
                });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.heading("Video scenes");
                    if ui.button("+ Add Videos").clicked() {
                        self.add_videos();
                    }
                });

                let mut act = None;
                let default_id = self.profile.default_scene_id;
                let n = self.profile.scenes.len();
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in self.profile.scenes.iter_mut().enumerate() {
                        let active = status.active == Some(s.id);
                        let stroke = if active { egui::Stroke::new(2.0, Color32::LIGHT_GREEN) } else { ui.visuals().window_stroke };
                        egui::Frame::group(ui.style()).stroke(stroke).show(ui, |ui| {
                            ui.set_width(230.0);
                            ui.vertical(|ui| {
                                if ui.text_edit_singleline(&mut s.name).lost_focus() {
                                    self.scenes_dirty = true;
                                    self.hotkeys_dirty = true; // labels in error messages
                                }
                                let file = s.path.file_name().map_or_else(String::new, |f| f.to_string_lossy().into_owned());
                                if s.path.exists() {
                                    ui.label(file).on_hover_text(s.path.display().to_string());
                                } else {
                                    ui.colored_label(Color32::LIGHT_RED, format!("Missing: {file}"));
                                }
                                ui.horizontal(|ui| {
                                    ui.label("Hotkey");
                                    let r = ui.add(egui::TextEdit::singleline(&mut s.hotkey).hint_text("none").desired_width(140.0));
                                    if r.lost_focus() {
                                        self.scenes_dirty = true;
                                        self.hotkeys_dirty = true;
                                    }
                                });
                                let before = (s.activation, s.end_mode);
                                egui::ComboBox::from_id_salt(("act", s.id))
                                    .selected_text(format!("On switch: {:?}", s.activation))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut s.activation, ActivationMode::Restart, "Restart");
                                        ui.selectable_value(&mut s.activation, ActivationMode::Resume, "Resume");
                                        ui.selectable_value(&mut s.activation, ActivationMode::Continuous, "Continuous (keeps running)");
                                    });
                                egui::ComboBox::from_id_salt(("end", s.id))
                                    .selected_text(format!("At end: {:?}", s.end_mode))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut s.end_mode, EndMode::Loop, "Loop");
                                        ui.selectable_value(&mut s.end_mode, EndMode::HoldLastFrame, "Hold last frame");
                                        ui.selectable_value(&mut s.end_mode, EndMode::ReturnToDefault, "Return to default");
                                        ui.selectable_value(&mut s.end_mode, EndMode::NextScene, "Play next scene");
                                    });
                                if before != (s.activation, s.end_mode) {
                                    self.scenes_dirty = true;
                                }
                                egui::CollapsingHeader::new(egui::RichText::new("Picture & speed").small()).id_salt(("pic", s.id)).show(ui, |ui| {
                                    if scene_picture_ui(ui, s) {
                                        self.scenes_dirty = true;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    if ui.button(if active { "ACTIVE" } else { "Activate" }).clicked() {
                                        act = Some(Act::Activate(s.id));
                                    }
                                    if ui.selectable_label(default_id == Some(s.id), "Default").clicked() {
                                        self.profile.default_scene_id = Some(s.id);
                                        self.scenes_dirty = true;
                                    }
                                    if i > 0 && ui.small_button("<").clicked() {
                                        act = Some(Act::Move(i, -1));
                                    }
                                    if i + 1 < n && ui.small_button(">").clicked() {
                                        act = Some(Act::Move(i, 1));
                                    }
                                    if ui.small_button("Remove").clicked() {
                                        act = Some(Act::Remove(i));
                                    }
                                });
                            });
                        });
                    }
                });
                match act {
                    Some(Act::Activate(id)) => self.engine.send(EngineCommand::SwitchScene(id)),
                    Some(Act::Remove(i)) => {
                        let s = self.profile.scenes.remove(i);
                        if self.profile.default_scene_id == Some(s.id) {
                            self.profile.default_scene_id = self.profile.scenes.first().map(|s| s.id);
                        }
                        self.scenes_dirty = true;
                        self.hotkeys_dirty = true;
                    }
                    Some(Act::Move(i, d)) => {
                        self.profile.scenes.swap(i, (i as isize + d) as usize);
                        self.scenes_dirty = true;
                    }
                    None => {}
                }

                ui.separator();
                ui.heading("Global shortcuts");
                let keys = &mut self.profile.hotkeys;
                egui::Grid::new("keys").show(ui, |ui| {
                    for (label, k) in [
                        ("Next scene", &mut keys.next),
                        ("Previous scene", &mut keys.previous),
                        ("Pause / resume", &mut keys.pause),
                        ("Restart video", &mut keys.restart),
                        ("Start / stop camera", &mut keys.camera),
                        ("Reset camera", &mut keys.reset_camera),
                    ] {
                        ui.label(label);
                        // Grid cells ignore desired_width; size explicitly.
                        if ui.add_sized([200.0, 20.0], egui::TextEdit::singleline(k).hint_text("none")).lost_focus() {
                            self.scenes_dirty = true;
                            self.hotkeys_dirty = true;
                        }
                        ui.end_row();
                    }
                });
                ui.small("Format: Ctrl+Alt+1, F1, Ctrl+Alt+ArrowRight. Shortcuts work while minimized.");
                for e in &self.hotkey_errors {
                    ui.colored_label(Color32::LIGHT_RED, e);
                }
            });
        });
    }
}
