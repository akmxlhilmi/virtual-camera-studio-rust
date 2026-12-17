//! Engine thread: owns scenes + decoder, emits a fixed-size frame at a fixed cadence.
//! Files are opened on the loader thread, so switching never stalls the output.

use crate::{
    camera::{CameraState, VirtualCamera},
    compose::{blend, compose, slate},
    decoder::{self, Decoder, Frame},
    loader::{Loaded, Loader, Prepared, Purpose, Request},
    scene::{EndMode, SceneManager, StartSpec, Transition, TransitionKind, VideoScene},
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use shared_memory::{Mode, SharedFrames, rgba_to_nv12};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// How long a switch may wait for its file before giving up and staying on the old scene.
const LOAD_TIMEOUT: Duration = Duration::from_secs(3);
/// Preloaded decoders kept ready for instant switches.
const CACHE_SIZE: usize = 3;
/// A cached decoder is used if the wanted start is at most this far past where it was prepared.
const CACHE_SLACK: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub enum EngineCommand {
    /// Scene list and the default scene (target of `EndMode::ReturnToDefault`).
    SetScenes(Vec<VideoScene>, Option<u64>),
    SetTransition(Transition),
    /// Output size and rate. Restarts the camera if it is on (apps must reopen it).
    SetOutputMode(Mode),
    SwitchScene(u64),
    NextScene,
    PreviousScene,
    TogglePause,
    Restart,
    Seek(Duration),
    StartCamera,
    StopCamera,
    ToggleCamera,
    /// Restart the camera under the next identity (new name), so apps see a new device.
    ResetCamera,
    /// Start the identity rotation at this index (restored from the saved profile).
    SetCameraIdentity(u32),
    Shutdown,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub active: Option<u64>,
    /// Scene whose file is being opened for a switch.
    pub loading: Option<u64>,
    pub position: Duration,
    pub duration: Duration,
    pub paused: bool,
    pub mode: Mode,
    /// Monotonic output timeline: one frame interval per tick, skipped ticks included.
    pub output_time: Duration,
    pub dropped_frames: u64,
    pub output_fps: f32,
    /// Average time to compose and convert one output frame.
    pub compose_ms: f32,
    /// Samples per second the camera delivers to apps (0 when nobody has it open).
    pub camera_fps: f32,
    pub error: Option<String>,
    /// The engine thread panicked; create a new Engine to recover.
    pub crashed: bool,
    pub camera: CameraState,
    /// Friendly name of the camera identity in use (rotates on reset).
    pub camera_name: String,
    /// Position in the identity rotation (persisted by the app).
    pub camera_identity: u32,
    /// The camera source DLL is currently pulling frames (some app has the camera open).
    pub camera_in_use: bool,
}

/// Latest composed RGBA frame in the output mode. `seq` changes when the content does.
pub struct OutputFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Engine {
    tx: Sender<EngineCommand>,
    pub frame: Arc<Mutex<OutputFrame>>,
    pub status: Arc<Mutex<Status>>,
    thread: Option<JoinHandle<()>>,
}

/// Lock that survives a panic on the other side (the engine reports crashes through it).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Engine {
    pub fn start() -> Self {
        let (tx, rx) = unbounded();
        let frame = Arc::new(Mutex::new(OutputFrame { seq: 0, width: Mode::DEFAULT.width, height: Mode::DEFAULT.height, rgba: slate(Mode::DEFAULT.width, Mode::DEFAULT.height) }));
        let status = Arc::new(Mutex::new(Status::default()));
        let (f, s) = (frame.clone(), status.clone());
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || {
                if let Err(p) = catch_unwind(AssertUnwindSafe(|| run(rx, f, s.clone()))) {
                    let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned());
                    let mut st = lock(&s);
                    st.crashed = true;
                    st.error = Some(format!("engine crashed: {}", msg.unwrap_or_default()));
                }
            })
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

struct Cached {
    id: u64,
    path: PathBuf,
    prepared: Prepared,
}

/// A switch waiting for the loader.
struct Wanted {
    id: u64,
    token: u64,
    since: Instant,
    /// Reopening the active scene after a decode error: no transition, no new preloads.
    recover: bool,
}

enum Step {
    Playing,
    End,
    Failed(String),
}

struct Player {
    mode: Mode,
    scenes: SceneManager,
    loader: Loader,
    cache: Vec<Cached>,
    in_flight: Vec<u64>,
    wanted: Option<Wanted>,
    next_token: u64,
    decoder: Option<Decoder>,
    current: Option<Frame>,
    pending: Option<Frame>,
    playhead: Duration,
    paused: bool,
    error: Option<String>,
    /// One reopen per activation, so a broken file cannot loop.
    recovered: bool,
    transition: Transition,
    /// Outgoing picture and when the crossfade started.
    fade: Option<(Vec<u8>, Instant)>,
    /// Active scene composed into the output size; `out` is what goes to the camera.
    scene_out: Vec<u8>,
    out: Vec<u8>,
    dirty: bool,
}

impl Player {
    fn new() -> Self {
        Self {
            mode: Mode::DEFAULT,
            scenes: SceneManager::default(),
            loader: Loader::spawn(),
            cache: Vec::new(),
            in_flight: Vec::new(),
            wanted: None,
            next_token: 1,
            decoder: None,
            current: None,
            pending: None,
            playhead: Duration::ZERO,
            paused: false,
            error: None,
            recovered: false,
            transition: Transition::default(),
            fade: None,
            scene_out: slate(Mode::DEFAULT.width, Mode::DEFAULT.height),
            out: slate(Mode::DEFAULT.width, Mode::DEFAULT.height),
            dirty: false,
        }
    }

    /// Returns false on shutdown.
    fn handle(&mut self, cmd: EngineCommand) -> bool {
        match cmd {
            EngineCommand::SetScenes(v, default_id) => {
                self.scenes.set_scenes(v, default_id);
                let scenes = &self.scenes;
                self.cache.retain(|c| scenes.get(c.id).is_some_and(|s| s.path == c.path));
                if self.scenes.active.is_none() && self.decoder.is_some() {
                    (self.decoder, self.current, self.pending) = (None, None, None);
                }
                self.dirty = true; // transform may have changed
                self.preload();
            }
            EngineCommand::SetTransition(t) => self.transition = t,
            EngineCommand::SetOutputMode(m) => self.set_mode(m),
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
            EngineCommand::StartCamera
            | EngineCommand::StopCamera
            | EngineCommand::ToggleCamera
            | EngineCommand::ResetCamera
            | EngineCommand::SetCameraIdentity(_) => {}
            EngineCommand::Shutdown => return false,
        }
        true
    }

    fn step(&mut self, dir: isize) {
        if let Some(id) = self.scenes.neighbor(dir) {
            self.activate(id);
        }
    }

    fn token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }

    /// Switch now from the cache, or ask the loader and keep the current picture meanwhile.
    fn activate(&mut self, id: u64) {
        let Some(scene) = self.scenes.get(id).cloned() else { return };
        let spec = self.scenes.start_spec(id).unwrap_or(StartSpec::ZERO);
        let now = Instant::now();
        if let Some(i) = self.cache.iter().position(|c| c.id == id && c.path == scene.path) {
            let c = self.cache.remove(i);
            let want = spec.resolve(now, c.prepared.decoder.duration);
            if want >= c.prepared.start && want - c.prepared.start <= CACHE_SLACK {
                self.wanted = None;
                self.install(id, c.prepared, want, false);
                return;
            }
        }
        let token = self.token();
        self.wanted = Some(Wanted { id, token, since: now, recover: false });
        self.loader.request(Request { id, path: scene.path, start: spec, purpose: Purpose::Activate, token });
    }

    fn install(&mut self, id: u64, p: Prepared, playhead: Duration, recover: bool) {
        let now = Instant::now();
        if !recover {
            if let Some(prev) = self.scenes.active {
                self.scenes.deactivate(prev, self.playhead, now);
            }
            if self.transition.kind == TransitionKind::Crossfade && self.current.is_some() {
                self.fade = Some((self.out.clone(), now));
            }
            self.recovered = false;
        }
        self.scenes.active = Some(id);
        self.decoder = Some(p.decoder);
        self.current = Some(p.first);
        self.pending = p.pending;
        self.playhead = playhead.max(p.start);
        self.paused = false;
        self.error = None;
        self.dirty = true;
        if let Step::Failed(e) = self.catch_up() {
            self.decode_failed(e);
        }
        if !recover {
            self.preload();
        }
    }

    /// Warm the cache with the scenes most likely to come next.
    fn preload(&mut self) {
        let mut ids = vec![self.scenes.neighbor(1), self.scenes.neighbor(-1), self.scenes.default_id];
        ids.dedup();
        for id in ids.into_iter().flatten() {
            if Some(id) == self.scenes.active || self.in_flight.contains(&id) || self.cache.iter().any(|c| c.id == id) {
                continue;
            }
            let (Some(s), Some(spec)) = (self.scenes.get(id), self.scenes.start_spec(id)) else { continue };
            let req = Request { id, path: s.path.clone(), start: spec, purpose: Purpose::Preload, token: 0 };
            self.in_flight.push(id);
            self.loader.request(req);
        }
    }

    fn loaded(&mut self, msg: Loaded) {
        if msg.purpose == Purpose::Preload {
            self.in_flight.retain(|&id| id != msg.id);
        }
        let ours = self.wanted.as_ref().is_some_and(|w| w.token == msg.token && msg.purpose != Purpose::Preload);
        match (msg.result, ours) {
            (Ok(p), true) => {
                let recover = self.wanted.take().is_some_and(|w| w.recover);
                // Continuous scenes kept running while the file opened.
                let start = p.start;
                self.install(msg.id, p, start, recover);
            }
            (Err(e), true) => {
                let w = self.wanted.take().unwrap();
                let name = self.scenes.get(w.id).map_or(String::new(), |s| s.name.clone());
                tracing::warn!("load {:?}: {e}", msg.path);
                self.error = Some(format!("{name}: {e}"));
                if w.recover {
                    self.paused = true; // hold the last good frame
                }
            }
            (Ok(p), false) if msg.purpose == Purpose::Preload && Some(msg.id) != self.scenes.active => {
                if self.scenes.get(msg.id).is_some_and(|s| s.path == msg.path) {
                    self.cache.retain(|c| c.id != msg.id);
                    if self.cache.len() >= CACHE_SIZE {
                        self.cache.remove(0);
                    }
                    self.cache.push(Cached { id: msg.id, path: msg.path, prepared: p });
                }
            }
            // Superseded switch, or a preload that failed: the error shows when it is activated.
            _ => {}
        }
    }

    fn check_timeout(&mut self) {
        if self.wanted.as_ref().is_some_and(|w| w.since.elapsed() > LOAD_TIMEOUT) {
            let w = self.wanted.take().unwrap();
            let name = self.scenes.get(w.id).map_or(String::new(), |s| s.name.clone());
            self.error = Some(format!("{name}: timed out opening the file"));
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
            Ok(Some(f)) => {
                self.current = Some(f);
                self.dirty = true;
                if let Step::Failed(e) = self.catch_up() {
                    self.decode_failed(e);
                }
            }
            Ok(None) => self.error = Some("no decodable frames".into()),
            Err(e) => self.decode_failed(e),
        }
    }

    fn read(&mut self) -> Result<Option<Frame>, String> {
        let Some(d) = self.decoder.as_mut() else { return Ok(None) };
        d.read_frame().map_err(|e| e.message().to_string())
    }

    /// Promote decoded frames up to the playhead.
    fn catch_up(&mut self) -> Step {
        loop {
            if self.pending.is_none() {
                match self.read() {
                    Ok(Some(f)) => self.pending = Some(f),
                    Ok(None) => return Step::End,
                    Err(e) => return Step::Failed(e),
                }
            }
            if self.pending.as_ref().is_some_and(|f| f.pts <= self.playhead) {
                self.current = self.pending.take();
                self.dirty = true;
            } else {
                return Step::Playing;
            }
        }
    }

    /// Reopen once at the current position; after that, hold the last frame.
    fn decode_failed(&mut self, e: String) {
        tracing::warn!("decode error: {e}");
        self.error = Some(format!("decode: {e}"));
        self.paused = true;
        let Some(id) = self.scenes.active else { return };
        if self.recovered || self.wanted.is_some() {
            return;
        }
        let Some(path) = self.scenes.get(id).map(|s| s.path.clone()) else { return };
        self.recovered = true;
        let token = self.token();
        self.wanted = Some(Wanted { id, token, since: Instant::now(), recover: true });
        self.loader.request(Request { id, path, start: StartSpec::at(self.playhead), purpose: Purpose::Recover, token });
    }

    fn advance(&mut self, dt: Duration) {
        if self.paused || self.decoder.is_none() {
            return;
        }
        let speed = self.scenes.active_scene().map_or(1.0, |s| s.speed.clamp(0.25, 4.0));
        self.playhead += dt.mul_f32(speed);
        match self.catch_up() {
            Step::Playing => {}
            Step::Failed(e) => self.decode_failed(e),
            Step::End => self.ended(),
        }
    }

    fn ended(&mut self) {
        let Some(scene) = self.scenes.active_scene().cloned() else { return };
        // Hold the last frame until something else shows.
        self.paused = true;
        let next = match scene.end_mode {
            EndMode::Loop => {
                self.paused = false;
                self.seek(Duration::ZERO);
                return;
            }
            EndMode::HoldLastFrame => return,
            EndMode::ReturnToDefault => self.scenes.default_id.filter(|&d| d != scene.id),
            EndMode::NextScene => self.scenes.neighbor(1),
        };
        if let Some(id) = next {
            // Played to the end: a Resume scene starts over next time.
            self.playhead = Duration::ZERO;
            self.activate(id);
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if m == self.mode || !m.is_supported() {
            return;
        }
        self.mode = m;
        self.scene_out = slate(m.width, m.height);
        self.out = slate(m.width, m.height);
        self.fade = None;
        self.dirty = true;
    }

    /// Updates `out`; returns whether it changed.
    fn compose(&mut self) -> bool {
        if self.dirty {
            self.dirty = false;
            let (w, h) = (self.mode.width, self.mode.height);
            match (&self.current, self.scenes.active_scene()) {
                (Some(f), Some(s)) => compose(f, &s.transform, &mut self.scene_out, w, h),
                (Some(f), None) => compose(f, &Default::default(), &mut self.scene_out, w, h),
                (None, _) => self.scene_out.copy_from_slice(&slate(w, h)),
            }
            if self.fade.is_none() {
                self.out.copy_from_slice(&self.scene_out);
                return true;
            }
        }
        let Some((from, started)) = &self.fade else { return false };
        let t = started.elapsed().as_millis() as u32 * 256 / self.transition.duration_ms.clamp(1, 5000);
        if t >= 256 {
            self.fade = None;
            self.out.copy_from_slice(&self.scene_out);
        } else {
            blend(from, &self.scene_out, t, &mut self.out);
        }
        true
    }
}

/// Once-a-second rates for the status line.
struct Meter {
    since: Instant,
    ticks: u32,
    compose: Duration,
    camera_frames: Option<u64>,
    output_fps: f32,
    compose_ms: f32,
    camera_fps: f32,
}

impl Meter {
    fn new() -> Self {
        Self { since: Instant::now(), ticks: 0, compose: Duration::ZERO, camera_frames: None, output_fps: 0.0, compose_ms: 0.0, camera_fps: 0.0 }
    }

    fn tick(&mut self, now: Instant, compose: Duration, camera_frames: Option<u64>) {
        self.ticks += 1;
        self.compose += compose;
        let secs = now.duration_since(self.since).as_secs_f32();
        if secs < 1.0 {
            return;
        }
        self.output_fps = self.ticks as f32 / secs;
        self.compose_ms = self.compose.as_secs_f32() * 1000.0 / self.ticks as f32;
        self.camera_fps = match (self.camera_frames, camera_frames) {
            (Some(a), Some(b)) => b.saturating_sub(a) as f32 / secs,
            _ => 0.0,
        };
        (self.since, self.ticks, self.compose, self.camera_frames) = (now, 0, Duration::ZERO, camera_frames);
    }
}

fn run(rx: Receiver<EngineCommand>, frame: Arc<Mutex<OutputFrame>>, status: Arc<Mutex<Status>>) {
    if let Err(e) = decoder::init_thread() {
        lock(&status).error = Some(format!("Media Foundation init failed: {e}"));
        return;
    }
    let mut p = Player::new();
    let mut interval = Duration::from_secs(1) / p.mode.fps;
    let mut start = Instant::now();
    let (mut tick, mut dropped, mut seq) = (0u64, 0u64, 0u64);
    let mut output_time = Duration::ZERO;
    let mut meter = Meter::new();
    let mut camera = VirtualCamera::default();
    let mut shared: Option<SharedFrames> = None;
    let mut last_open_try: Option<Instant> = None;
    let mut nv12 = vec![0u8; p.mode.frame_len()];
    let mut ticks_due = 1u32; // >1 after a stall, so playback keeps wall-clock pace

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                EngineCommand::StartCamera => camera.start(p.mode),
                EngineCommand::StopCamera => camera.stop(),
                EngineCommand::ToggleCamera if camera.is_running() => camera.stop(),
                EngineCommand::ToggleCamera => camera.start(p.mode),
                EngineCommand::ResetCamera => camera.reset(p.mode),
                EngineCommand::SetCameraIdentity(n) => camera.set_identity(n),
                EngineCommand::SetOutputMode(m) if m != p.mode && m.is_supported() => {
                    p.handle(EngineCommand::SetOutputMode(m));
                    nv12 = vec![0u8; m.frame_len()];
                    // New cadence: restart the deadline schedule.
                    (interval, start, tick) = (Duration::from_secs(1) / m.fps, Instant::now(), 0);
                    // The camera's media type is fixed per session; consumers must reopen it.
                    if camera.is_running() {
                        camera.stop();
                        camera.start(m);
                    }
                }
                cmd => {
                    if !p.handle(cmd) {
                        return; // camera drops here: stopped and removed
                    }
                }
            }
        }
        while let Ok(msg) = p.loader.done.try_recv() {
            p.loaded(msg);
        }
        p.check_timeout();
        p.advance(interval * ticks_due);
        output_time += interval * ticks_due;
        ticks_due = 1;

        // The camera DLL creates the mapping once a consumer opens the camera; look for it.
        let mut publish = false;
        if shared.is_none() && last_open_try.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            last_open_try = Some(Instant::now());
            if let Ok(s) = SharedFrames::open() {
                tracing::info!("camera frame mapping opened: {}", s.name);
                shared = Some(s);
                publish = true;
            }
        }

        let work = Instant::now();
        let changed = p.compose();
        let mut busy = work.elapsed(); // compose + convert, not waits on the preview lock
        if changed {
            seq += 1;
            let mut fr = lock(&frame);
            (fr.seq, fr.width, fr.height) = (seq, p.mode.width, p.mode.height);
            fr.rgba.clone_from(&p.out);
            publish = true;
        }
        if let Some(s) = &shared {
            if publish {
                let t = Instant::now();
                rgba_to_nv12(&p.out, p.mode.width as usize, p.mode.height as usize, &mut nv12);
                s.publish(p.mode, &nv12);
                busy += t.elapsed();
            } else {
                s.heartbeat(); // unchanged picture (paused / held): camera repeats it
            }
        }
        let now = Instant::now();
        meter.tick(now, busy, shared.as_ref().map(|s| s.consumer_frames()));

        // Deadlines come from the start instant, so rounding never accumulates.
        tick += 1;
        let deadline = start + interval * tick as u32;
        if now < deadline {
            std::thread::sleep(deadline - now);
        } else {
            let behind = (now - start).as_nanos() / interval.as_nanos();
            if behind as u64 > tick {
                dropped += behind as u64 - tick;
                // Catch up at most 4 frames per tick: under sustained overload, decoding every
                // skipped frame would make the next tick later still (a spiral). Playback slows instead.
                ticks_due = (ticks_due + (behind as u64 - tick) as u32).min(4);
                tick = behind as u64;
            }
        }

        *lock(&status) = Status {
            active: p.scenes.active,
            loading: p.wanted.as_ref().filter(|w| !w.recover).map(|w| w.id),
            position: p.playhead,
            duration: p.decoder.as_ref().map_or(Duration::ZERO, |d| d.duration),
            paused: p.paused,
            mode: p.mode,
            output_time,
            dropped_frames: dropped,
            output_fps: meter.output_fps,
            compose_ms: meter.compose_ms,
            camera_fps: meter.camera_fps,
            error: p.error.clone(),
            crashed: false,
            camera: camera.state(),
            camera_name: camera.identity().name,
            camera_identity: camera.identity_index(),
            camera_in_use: shared.as_ref().is_some_and(|s| s.consumer_alive()),
        };
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test_clip.mp4")
    }

    fn wait_for(e: &Engine, what: &str, f: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = lock(&e.status).clone();
            if f(&s) {
                return s;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn engine_publishes_into_camera_mapping() {
        // Stand in for the camera DLL: create the mapping the engine looks for.
        let Ok(consumer) = shared_memory::SharedFrames::create_named("Local\\RustVirtualCameraFrames") else {
            return; // a real camera session owns it; nothing to test against
        };
        let e = Engine::start();
        let got = |mode: Mode| {
            let mut buf = vec![0u8; mode.frame_len()];
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match consumer.read(mode, 0, &mut buf) {
                    shared_memory::Read::New(_) => break true,
                    _ if Instant::now() > deadline => break false,
                    _ => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        };
        assert!(got(Mode::DEFAULT), "engine never published a frame");
        std::thread::sleep(Duration::from_millis(100));
        assert!(lock(&e.status).camera_in_use);

        // Parallel tests publish 720p frames into the same mapping: keep ours changing every tick.
        let big = Mode { width: 1920, height: 1080, fps: 60 };
        e.send(EngineCommand::SetScenes(vec![VideoScene::new(1, "a", clip())], None));
        e.send(EngineCommand::SwitchScene(1));
        e.send(EngineCommand::SetOutputMode(big));
        assert!(got(big), "engine never published in the new mode");
        let s = wait_for(&e, "60 fps cadence", |s| s.output_fps > 55.0);
        println!("1080p60: compose {:.2} ms/frame, {:.1} fps", s.compose_ms, s.output_fps);
        assert_eq!(s.mode, big);
        assert_eq!(lock(&e.frame).rgba.len(), 1920 * 1080 * 4);
    }

    #[test]
    fn engine_plays_and_switches() {
        let e = Engine::start();
        e.send(EngineCommand::SetScenes(vec![VideoScene::new(1, "a", clip()), VideoScene::new(2, "b", clip())], None));
        e.send(EngineCommand::SwitchScene(1));
        let s = wait_for(&e, "scene 1 playing", |s| s.active == Some(1) && s.position > Duration::from_millis(200));
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(lock(&e.frame).seq > 1, "frames are being published");

        e.send(EngineCommand::NextScene);
        wait_for(&e, "scene 2", |s| s.active == Some(2));
    }

    #[test]
    fn missing_file_keeps_previous_scene() {
        let e = Engine::start();
        e.send(EngineCommand::SetScenes(vec![VideoScene::new(1, "a", clip()), VideoScene::new(2, "gone", "Z:/missing.mp4")], None));
        e.send(EngineCommand::SwitchScene(1));
        wait_for(&e, "scene 1", |s| s.active == Some(1));
        e.send(EngineCommand::SwitchScene(2));
        let s = wait_for(&e, "load error", |s| s.error.is_some());
        assert_eq!(s.active, Some(1));
        assert!(s.error.unwrap().starts_with("gone:"));
    }

    #[test]
    fn end_modes_move_on() {
        // 2 s clip at 4x speed ends in ~0.5 s, then returns to the default scene.
        let fast = VideoScene { speed: 4.0, end_mode: EndMode::ReturnToDefault, ..VideoScene::new(2, "fast", clip()) };
        let e = Engine::start();
        e.send(EngineCommand::SetScenes(vec![VideoScene::new(1, "home", clip()), fast], Some(1)));
        e.send(EngineCommand::SwitchScene(2));
        wait_for(&e, "scene 2", |s| s.active == Some(2));
        wait_for(&e, "return to default", |s| s.active == Some(1));
    }
}
