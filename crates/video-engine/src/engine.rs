//! Engine thread: owns scenes + decoder, emits a fixed-size frame at a fixed cadence.

use crate::{
    camera::{CameraState, VirtualCamera},
    decoder::{self, Decoder, Frame},
    scene::{EndMode, SceneManager, VideoScene},
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use shared_memory::{SharedFrames, rgba_to_nv12};
use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

// The camera's negotiated format; scene switches never change it.
pub const OUT_W: u32 = shared_memory::WIDTH;
pub const OUT_H: u32 = shared_memory::HEIGHT;
pub const OUT_FPS: u32 = shared_memory::FPS;

#[derive(Clone, Debug)]
pub enum EngineCommand {
    SetScenes(Vec<VideoScene>),
    SwitchScene(u64),
    NextScene,
    PreviousScene,
    TogglePause,
    Restart,
    Seek(Duration),
    StartCamera,
    StopCamera,
    ToggleCamera,
    Shutdown,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub active: Option<u64>,
    pub position: Duration,
    pub duration: Duration,
    pub paused: bool,
    /// Output ticks emitted; also the monotonic output timeline (ticks / OUT_FPS).
    pub ticks: u64,
    pub dropped_frames: u64,
    pub output_fps: f32,
    pub error: Option<String>,
    pub camera: CameraState,
    /// The camera source DLL is currently pulling frames (some app has the camera open).
    pub camera_in_use: bool,
}

/// Latest composed OUT_W x OUT_H RGBA frame. `seq` changes when the content does.
pub struct OutputFrame {
    pub seq: u64,
    pub rgba: Vec<u8>,
}

pub struct Engine {
    tx: Sender<EngineCommand>,
    pub frame: Arc<Mutex<OutputFrame>>,
    pub status: Arc<Mutex<Status>>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start() -> Self {
        let (tx, rx) = unbounded();
        let frame = Arc::new(Mutex::new(OutputFrame { seq: 0, rgba: slate() }));
        let status = Arc::new(Mutex::new(Status::default()));
        let (f, s) = (frame.clone(), status.clone());
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || run(rx, f, s))
            .expect("spawn engine thread");
        Self { tx, frame, status, thread: Some(thread) }
    }

    pub fn sender(&self) -> Sender<EngineCommand> {
        self.tx.clone()
    }

    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCommand::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn slate() -> Vec<u8> {
    [20, 20, 24, 255].repeat((OUT_W * OUT_H) as usize)
}

/// Aspect-preserving letterbox into a black OUT_W x OUT_H buffer.
// shortcut: nearest-neighbour CPU scaling, fine for 720p preview; upgrade to MF/D3D scaling in Phase 3.
pub fn letterbox(src: &Frame, out: &mut [u8], ow: u32, oh: u32) {
    out.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0, 0, 0, 255]));
    if src.width == 0 || src.height == 0 {
        return;
    }
    let scale = (ow as f64 / src.width as f64).min(oh as f64 / src.height as f64);
    let (dw, dh) = ((src.width as f64 * scale).round() as u32, (src.height as f64 * scale).round() as u32);
    let (dw, dh) = (dw.clamp(1, ow), dh.clamp(1, oh));
    let (ox, oy) = ((ow - dw) / 2, (oh - dh) / 2);
    let xmap: Vec<usize> = (0..dw).map(|x| ((x as u64 * src.width as u64 / dw as u64) as usize) * 4).collect();
    for y in 0..dh {
        let sy = (y as u64 * src.height as u64 / dh as u64) as usize;
        let srow = &src.rgba[sy * src.width as usize * 4..];
        let drow = &mut out[(((oy + y) * ow + ox) * 4) as usize..];
        for (x, &sx) in xmap.iter().enumerate() {
            drow[x * 4..x * 4 + 4].copy_from_slice(&srow[sx..sx + 4]);
        }
    }
}

struct Player {
    scenes: SceneManager,
    decoder: Option<Decoder>,
    current: Option<Frame>,
    pending: Option<Frame>,
    playhead: Duration,
    paused: bool,
    error: Option<String>,
    dirty: bool,
}

impl Player {
    /// Returns false on shutdown.
    fn handle(&mut self, cmd: EngineCommand) -> bool {
        match cmd {
            EngineCommand::SetScenes(v) => {
                self.scenes.set_scenes(v);
                if self.scenes.active.is_none() && self.decoder.is_some() {
                    (self.decoder, self.current, self.pending) = (None, None, None);
                    self.dirty = true;
                }
            }
            EngineCommand::SwitchScene(id) => self.activate(id),
            EngineCommand::NextScene => self.step(1),
            EngineCommand::PreviousScene => self.step(-1),
            EngineCommand::TogglePause => self.paused = !self.paused,
            EngineCommand::Restart => {
                self.paused = false;
                self.seek(Duration::ZERO);
            }
            EngineCommand::Seek(pos) => self.seek(pos),
            // Handled by the run loop, which owns the camera.
            EngineCommand::StartCamera | EngineCommand::StopCamera | EngineCommand::ToggleCamera => {}
            EngineCommand::Shutdown => return false,
        }
        true
    }

    fn step(&mut self, dir: isize) {
        if let Some(id) = self.scenes.neighbor(dir) {
            self.activate(id);
        }
    }

    fn activate(&mut self, id: u64) {
        let Some(scene) = self.scenes.get(id).cloned() else { return };
        let start = self.scenes.start_position(id).unwrap_or_default();
        // shortcut: opens on the scheduler thread (one-off dropped ticks per switch); preload in Phase 3.
        match Decoder::open(&scene.path) {
            Err(e) => {
                // Keep the previous scene and frame on screen.
                tracing::warn!("open {:?}: {e}", scene.path);
                self.error = Some(format!("{}: {}", scene.name, e.message()));
            }
            Ok(d) => {
                if let Some(prev) = self.scenes.active {
                    self.scenes.set_position(prev, self.playhead);
                }
                self.scenes.active = Some(id);
                self.decoder = Some(d);
                self.paused = false;
                self.error = None;
                self.seek(start);
            }
        }
    }

    fn seek(&mut self, pos: Duration) {
        let Some(d) = &mut self.decoder else { return };
        let pos = pos.min(d.duration);
        if let Err(e) = d.seek(pos) {
            self.error = Some(format!("seek: {}", e.message()));
        }
        self.playhead = pos;
        self.pending = None;
        // Show something immediately (the keyframe), then decode forward to the target.
        match self.read() {
            Some(f) => {
                self.current = Some(f);
                self.dirty = true;
                self.catch_up();
            }
            None => self.error = Some("no decodable frames".into()),
        }
    }

    fn read(&mut self) -> Option<Frame> {
        let d = self.decoder.as_mut()?;
        match d.read_frame() {
            Ok(f) => f,
            Err(e) => {
                self.error = Some(format!("decode: {}", e.message()));
                None
            }
        }
    }

    /// Promote decoded frames up to the playhead. Returns false at end of stream.
    fn catch_up(&mut self) -> bool {
        loop {
            if self.pending.is_none() {
                self.pending = self.read();
                if self.pending.is_none() {
                    return false;
                }
            }
            if self.pending.as_ref().is_some_and(|f| f.pts <= self.playhead) {
                self.current = self.pending.take();
                self.dirty = true;
            } else {
                return true;
            }
        }
    }

    fn advance(&mut self, dt: Duration) {
        if self.paused || self.decoder.is_none() {
            return;
        }
        self.playhead += dt;
        if self.catch_up() {
            return;
        }
        let end_mode = self.scenes.active.and_then(|id| self.scenes.get(id)).map(|s| s.end_mode);
        match end_mode {
            Some(EndMode::Loop) if self.error.is_none() => self.seek(Duration::ZERO),
            // Hold (or a broken file): keep emitting the last frame.
            _ => self.paused = true,
        }
    }
}

fn run(rx: Receiver<EngineCommand>, frame: Arc<Mutex<OutputFrame>>, status: Arc<Mutex<Status>>) {
    if let Err(e) = decoder::init_thread() {
        status.lock().unwrap().error = Some(format!("Media Foundation init failed: {e}"));
        return;
    }
    let mut p = Player {
        scenes: SceneManager::default(),
        decoder: None,
        current: None,
        pending: None,
        playhead: Duration::ZERO,
        paused: false,
        error: None,
        dirty: false,
    };
    let interval = Duration::from_secs(1) / OUT_FPS;
    let start = Instant::now();
    let (mut tick, mut dropped, mut seq) = (0u64, 0u64, 0u64);
    let mut fps_window = (Instant::now(), 0u32, 0f32);
    let mut out = slate();
    let mut camera = VirtualCamera::default();
    let mut shared: Option<SharedFrames> = None;
    let mut last_open_try: Option<Instant> = None;
    let mut nv12 = vec![0u8; shared_memory::FRAME_LEN];
    let mut ticks_due = 1u32; // >1 after a stall, so playback keeps wall-clock pace

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                EngineCommand::StartCamera => camera.start(),
                EngineCommand::StopCamera => camera.stop(),
                EngineCommand::ToggleCamera if camera.is_running() => camera.stop(),
                EngineCommand::ToggleCamera => camera.start(),
                cmd => {
                    if !p.handle(cmd) {
                        return; // camera drops here: stopped and removed
                    }
                }
            }
        }
        p.advance(interval * ticks_due);
        ticks_due = 1;

        // The camera DLL creates the mapping once a consumer opens the camera; look for it.
        let mut fresh_mapping = false;
        if shared.is_none() && last_open_try.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            last_open_try = Some(Instant::now());
            if let Ok(s) = SharedFrames::open() {
                tracing::info!("camera frame mapping opened: {}", s.name);
                shared = Some(s);
                fresh_mapping = true;
            }
        }

        if p.dirty {
            p.dirty = false;
            match &p.current {
                Some(f) => letterbox(f, &mut out, OUT_W, OUT_H),
                None => out = slate(),
            }
            seq += 1;
            let mut fr = frame.lock().unwrap();
            fr.seq = seq;
            fr.rgba.copy_from_slice(&out);
            fresh_mapping = true;
        }
        if let Some(s) = &shared {
            if fresh_mapping {
                rgba_to_nv12(&out, OUT_W as usize, OUT_H as usize, &mut nv12);
                s.publish(&nv12);
            } else {
                s.heartbeat(); // unchanged picture (paused / held): camera repeats it
            }
        }

        // Deadlines come from the start instant, so rounding never accumulates.
        tick += 1;
        fps_window.1 += 1;
        let now = Instant::now();
        if now.duration_since(fps_window.0) >= Duration::from_secs(1) {
            fps_window = (now, 0, fps_window.1 as f32 / now.duration_since(fps_window.0).as_secs_f32());
        }
        let deadline = start + interval * tick as u32;
        if now < deadline {
            std::thread::sleep(deadline - now);
        } else {
            let behind = (now - start).as_nanos() / interval.as_nanos();
            if behind as u64 > tick {
                dropped += behind as u64 - tick;
                ticks_due += (behind as u64 - tick) as u32;
                tick = behind as u64;
            }
        }

        *status.lock().unwrap() = Status {
            active: p.scenes.active,
            position: p.playhead,
            duration: p.decoder.as_ref().map_or(Duration::ZERO, |d| d.duration),
            paused: p.paused,
            ticks: tick,
            dropped_frames: dropped,
            output_fps: fps_window.2,
            error: p.error.clone(),
            camera: camera.state(),
            camera_in_use: shared.as_ref().is_some_and(|s| s.consumer_alive()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_publishes_into_camera_mapping() {
        // Stand in for the camera DLL: create the mapping the engine looks for.
        let Ok(consumer) = shared_memory::SharedFrames::create_named("Local\\RustVirtualCameraFrames") else {
            return; // a real camera session owns it; nothing to test against
        };
        let e = Engine::start();
        let mut buf = vec![0u8; shared_memory::FRAME_LEN];
        let deadline = Instant::now() + Duration::from_secs(3);
        let got = loop {
            match consumer.read(0, &mut buf) {
                shared_memory::Read::New(_) => break true,
                _ if Instant::now() > deadline => break false,
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        assert!(got, "engine never published a frame");
        std::thread::sleep(Duration::from_millis(100));
        assert!(e.status.lock().unwrap().camera_in_use);
    }

    #[test]
    fn letterbox_centres_wide_source() {
        // 4x1 white source into 4x4: one row band in the middle, black elsewhere.
        let src = Frame { width: 4, height: 1, rgba: [255u8; 16].to_vec(), pts: Duration::ZERO };
        let mut out = vec![9u8; 4 * 4 * 4];
        letterbox(&src, &mut out, 4, 4);
        let px = |x: usize, y: usize| out[(y * 4 + x) * 4];
        assert_eq!(px(0, 0), 0);
        assert_eq!(px(0, 3), 0);
        assert_eq!(px(0, 1) + px(0, 2), 255, "exactly one white row near the centre");
    }

    #[test]
    fn engine_plays_and_switches() {
        let clip = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test_clip.mp4");
        let scene = |id| VideoScene {
            id,
            name: format!("s{id}"),
            path: clip.clone(),
            hotkey: String::new(),
            activation: Default::default(),
            end_mode: EndMode::Loop,
            position: Duration::ZERO,
        };
        let e = Engine::start();
        e.send(EngineCommand::SetScenes(vec![scene(1), scene(2)]));
        e.send(EngineCommand::SwitchScene(1));
        std::thread::sleep(Duration::from_millis(500));
        let s = e.status.lock().unwrap().clone();
        assert_eq!(s.active, Some(1));
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(s.position > Duration::from_millis(200));
        assert!(e.frame.lock().unwrap().seq > 1, "frames are being published");

        e.send(EngineCommand::NextScene);
        let deadline = Instant::now() + Duration::from_secs(3);
        while e.status.lock().unwrap().active != Some(2) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let active = e.status.lock().unwrap().active;
        assert_eq!(active, Some(2));
    }
}
