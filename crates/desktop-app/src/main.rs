#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotkeys;
mod settings;

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use hotkeys::{Binding, Hotkeys};
use settings::Profile;
use std::{path::PathBuf, time::Duration};
use video_engine::{ActivationMode, CameraState, EndMode, Engine, EngineCommand, OUT_FPS, OUT_H, OUT_W, VideoScene};

fn main() -> eframe::Result {
    tracing_subscriber::fmt::init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 860.0]),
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
        let engine = Engine::start();
        engine.send(EngineCommand::SetScenes(profile.scenes.clone()));
        if let Some(id) = profile.default_scene_id {
            engine.send(EngineCommand::SwitchScene(id));
        }
        let hotkeys = Hotkeys::new(engine.sender())
            .map_err(|e| warning = Some(format!("Global hotkeys unavailable: {e}")))
            .ok();
        Self {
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
            self.profile.scenes.push(VideoScene {
                id,
                name,
                path,
                hotkey,
                activation: ActivationMode::Restart,
                end_mode: EndMode::Loop,
                position: Duration::ZERO,
            });
            self.profile.default_scene_id.get_or_insert(id);
        }
        self.scenes_dirty = true;
        self.hotkeys_dirty = true;
    }

    fn sync(&mut self) {
        if self.scenes_dirty {
            self.scenes_dirty = false;
            self.engine.send(EngineCommand::SetScenes(self.profile.scenes.clone()));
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
        let frame = self.engine.frame.lock().unwrap();
        if self.texture.is_some() && frame.seq == self.last_seq {
            return;
        }
        self.last_seq = frame.seq;
        let img = ColorImage::from_rgba_unmultiplied([OUT_W as usize, OUT_H as usize], &frame.rgba);
        match &mut self.texture {
            Some(t) => t.set(img, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", img, TextureOptions::LINEAR)),
        }
    }
}

fn mmss(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}", s / 60, s % 60)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.sync();
        let ctx = ui.ctx().clone();
        self.update_texture(&ctx);
        ctx.request_repaint_after(Duration::from_millis(15));
        let status = self.engine.status.lock().unwrap().clone();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Rust Virtual Camera Studio");
                if let Some(w) = &self.warning {
                    ui.colored_label(Color32::LIGHT_RED, w);
                }

                // Output preview
                let w = ui.available_width().min(800.0);
                if let Some(t) = &self.texture {
                    ui.image((t.id(), egui::vec2(w, w * OUT_H as f32 / OUT_W as f32)));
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
                    "{OUT_W} x {OUT_H} | {OUT_FPS} FPS target, {:.1} actual | Dropped frames: {} | Output time {}",
                    status.output_fps,
                    status.dropped_frames,
                    mmss(Duration::from_secs(status.ticks / OUT_FPS as u64)),
                ));
                if let Some(e) = &status.error {
                    ui.colored_label(Color32::LIGHT_RED, e);
                }

                ui.horizontal(|ui| {
                    let (text, colour) = match &status.camera {
                        CameraState::On if status.camera_in_use => ("Camera: ACTIVE (in use)".to_string(), Color32::LIGHT_GREEN),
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
                    ui.label(format!("'{}'", video_engine::CAMERA_NAME));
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
                                    });
                                egui::ComboBox::from_id_salt(("end", s.id))
                                    .selected_text(format!("At end: {:?}", s.end_mode))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut s.end_mode, EndMode::Loop, "Loop");
                                        ui.selectable_value(&mut s.end_mode, EndMode::HoldLastFrame, "Hold last frame");
                                    });
                                if before != (s.activation, s.end_mode) {
                                    self.scenes_dirty = true;
                                }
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
