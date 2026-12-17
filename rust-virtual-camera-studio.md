# Rust Virtual Camera Studio

> Project specification and implementation roadmap

**Target:** Windows 11 x64 (Windows 10 support is a future extension)  
**Language:** Rust  
**Project status:** Proposed design; not yet implemented or tested on Windows.

## 1. Project overview

Build a standalone Windows desktop application that plays prerecorded video files and delivers their frames to a native Windows virtual camera. Other compatible applications can select this virtual camera as their camera input.

The application must support multiple imported videos, with customizable global keyboard shortcuts that switch the active video even when the application is minimized or another application has focus. Video switching must not require restarting or reconnecting the virtual camera.

### Objectives

- Use Rust for the application and native camera source implementation.
- Run without OBS Studio, Python, FFmpeg, or a custom kernel-mode driver in the initial Windows 11 implementation.
- Support a custom virtual camera friendly name (subject to Windows naming rules).
- Provide a lightweight desktop interface with a live output preview.
- Support multiple video sources, per-video playback settings, and global hotkeys.
- Maintain a continuous camera output stream with consistent resolution, frame rate, and timestamps.
- Package the application and camera registration components in a Windows installer.

Use prerecorded camera feeds transparently and only in applications and situations where synthetic or prerecorded video is permitted.

## 2. Recommended technology stack

| Component | Technology |
| --- | --- |
| Programming language | Rust, stable toolchain |
| Desktop GUI | `egui` + `eframe` |
| Native Windows APIs | Microsoft `windows` crate (`windows-rs`) |
| Video decoding | Windows Media Foundation Source Reader |
| Virtual camera registration | `MFCreateVirtualCamera` / `IMFVirtualCamera` |
| Camera source | Rust COM DLL implementing Media Foundation interfaces |
| Frame transport | Win32 file mapping / shared memory |
| Keyboard shortcuts | `global-hotkey` or Win32 `RegisterHotKey` |
| Thread communication | `crossbeam-channel` or standard Rust channels |
| Configuration | `serde` + `serde_json` |
| GPU acceleration (optional) | Direct3D 11 / DXGI |
| Logging | `tracing` + `tracing-subscriber` |
| Installer | WiX or NSIS |
| Development tools | Cargo, Visual Studio Build Tools, Windows SDK |

Windows 11 is the initial target because the native software virtual camera API was introduced in Windows 11 build 22000. Windows 10 would require a separate, compatible backend, such as a DirectShow virtual capture filter. Camera API and application compatibility are not universal.

## 3. System architecture

```mermaid
flowchart TD
    A[Multiple imported video files] --> B[Scene Manager]
    H[Global Keyboard Hotkeys] --> B
    U[Desktop UI and Playback Controls] --> B
    B --> C[Video Decoder and Frame Cache]
    C --> D[Frame Conversion and Output Scheduler]
    D --> P[Live Output Preview]
    D --> E[Shared Memory Frame Buffer]
    E --> F[Native Rust Camera Source DLL]
    F --> G[Windows Camera Frame Server]
    G --> I[Compatible Camera Applications]
```

The desktop executable manages the videos and publishes normalized frames. A separate native COM DLL supplies those frames to Windows when the virtual camera is opened by a consumer. The camera registration and the active video selection are independent.

### Main deliverables

| Component | Responsibility |
| --- | --- |
| `VirtualCameraStudio.exe` | UI, scene management, hotkeys, video decoding, preview, configuration |
| `VirtualCameraSource.dll` | COM class factory, camera media source and streams, media type negotiation, sample delivery |
| Shared IPC protocol | Safe cross-process transfer of video frames and status |
| Windows installer | Deploy binaries, register source, configure camera, uninstall cleanly |

## 4. Functional requirements

### 4.1 Video library and scenes

- Import multiple files through a file picker or drag-and-drop.
- Initially support MP4/H.264; add MOV, AVI, MKV, and other codecs only when supported by the installed decoder or an explicitly bundled decoder.
- Add, rename, duplicate, remove, and reorder scenes.
- Generate video thumbnails and display filename, duration, and assigned hotkey.
- Allow a configurable number of scenes, constrained by available system resources rather than a fixed UI limit.
- Choose a default scene.
- Save and load scene profiles and remember playback settings between launches.
- Detect missing, unsupported, or corrupted files and display actionable errors.

### 4.2 Hotkey switching

- Assign a unique, configurable global shortcut to each scene.
- Switch scenes while minimized or running in the system tray.
- Provide next/previous scene actions.
- Detect conflicting shortcuts and let users reassign them.
- Avoid repeatedly triggering actions when a key is held down.
- Unregister shortcuts on shutdown.
- Keep the virtual camera connection alive when changing scenes.

Example key bindings (all editable):

| Shortcut | Action |
| --- | --- |
| F1 | Select video 1 |
| F2 | Select video 2 |
| F3 | Select video 3 |
| F4 | Select video 4 |
| F5 | Select video 5 |
| F6 | Select video 6 |
| Ctrl + Alt + Right | Next scene |
| Ctrl + Alt + Left | Previous scene |
| Ctrl + Alt + P | Pause / resume playback |
| Ctrl + Alt + R | Restart current video |
| Ctrl + Alt + S | Start / stop virtual camera |

Prefer modifier combinations such as Ctrl + Alt + 1 for production defaults to reduce conflicts with normal function keys. A shortcut registration may fail if it is reserved by Windows or another application.

### 4.3 Playback behavior

Separate scene activation behavior from end-of-file behavior so that each scene can independently configure both.

| Activation mode | Behavior |
| --- | --- |
| Restart | Begin from the first frame whenever activated |
| Resume | Continue from the last saved playback position |
| Continuous | Maintain a logical playback clock while inactive |

| End-of-file mode | Behavior |
| --- | --- |
| Loop | Return to the start automatically |
| Hold last frame | Continue transmitting the final frame |
| Return to default | Activate the default scene |
| Play next scene | Activate the next scene in the library |

Additional controls: pause, resume, restart, seek, playback speed, mirror, rotate, crop, and fit/fill scaling. A paused source must continue supplying its last frame at the output cadence.

### 4.4 Transitions

- Instant cut: switch to a ready frame from the new source at an output frame boundary.
- Crossfade: optional configurable duration (e.g. 100–1,000 ms), with both sources normalized to the output format.
- If the next source is not ready, keep the previous valid frame until it is ready or a timeout policy applies.
- Never intentionally disconnect the virtual camera to implement a scene transition.

### 4.5 Virtual camera output

| Setting | Initial default | Future options |
| --- | --- | --- |
| Resolution | 1280 × 720 | 1920 × 1080, 640 × 480, 320 × 240, 3840 × 2160 |
| Frame rate | 30 FPS | 15, 60 FPS |
| Pixel format | NV12 (converted on request) | I420, YUY2, YV12; RGB32 future |
| Friendly name | HD Webcam | User-configurable subject to Windows rules |
| Output fit | Preserve aspect ratio, letterbox | Crop/fill, stretch |
| No video available | Explicit idle slate | Configurable fallback image |

- Output format stays fixed during ordinary video switching.
- Keep output timestamps monotonic, independent of the source video's position or timestamp resets.
- Negotiate supported media types with camera consumers and reject unsupported modes cleanly.
- Support start/stop controls and show the actual registration and streaming status.
- Resolution and FPS changes may require renegotiation or camera restart; they are not ordinary scene switches.
- Audio is outside the initial scope. A virtual camera carries video; routing audio requires a separate virtual audio endpoint or supported audio routing solution.

### 4.6 Desktop application

- Dark-mode interface, output preview, scene grid/list, and playback controls.
- System tray operation while the window is minimized.
- Show active scene, resolution, output FPS, elapsed time, dropped frames, camera state, and errors.
- Save settings automatically and offer profile export/import.
- Provide a clear stop control and an exit action.

## 5. UI layout concept

```text
+------------------------------------------------------------------+
| Rust Virtual Camera Studio                           [Settings]  |
+------------------------------------------------------------------+
| OUTPUT PREVIEW                         Camera: ACTIVE            |
| +--------------------------------------------------------------+ |
| |                                                              | |
| |                    Current video frame                       | |
| |                                                              | |
| +--------------------------------------------------------------+ |
| 00:12 / 01:30           [Restart] [Pause] [Seek]                  |
| 1280 x 720 | 30 FPS | Dropped frames: 0                           |
+------------------------------------------------------------------+
| VIDEO SCENES                       [+ Add Videos] [Load Profile] |
| +----------------+ +----------------+ +----------------+         |
| | Scene 1 ACTIVE | | Scene 2        | | Scene 3        |         |
| | intro.mp4      | | video_02.mp4   | | video_03.mp4   |         |
| | F1             | | F2             | | F3             |         |
| +----------------+ +----------------+ +----------------+         |
| +----------------+ +----------------+ +----------------+         |
| | Scene 4        | | Scene 5        | | Scene 6        |         |
| | video_04.mp4   | | video_05.mp4   | | video_06.mp4   |         |
| | F4             | | F5             | | F6             |         |
| +----------------+ +----------------+ +----------------+         |
+------------------------------------------------------------------+
| [Loop] [Restart on switch]  Transition: Instant                  |
| Resolution: 720p   FPS: 30   Camera: Rust Virtual Camera         |
| [Start Camera] [Stop Camera]                    [Minimize to Tray]|
+------------------------------------------------------------------+
```

## 6. Cargo workspace structure

```text
rust-virtual-camera-studio/
├── Cargo.toml
├── Cargo.lock
├── README.md
├── crates/
│   ├── desktop-app/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs
│   │       ├── ui.rs
│   │       ├── hotkeys.rs
│   │       ├── tray.rs
│   │       └── settings.rs
│   ├── video-engine/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── decoder.rs
│   │       ├── player.rs
│   │       ├── scene.rs
│   │       ├── scene_manager.rs
│   │       ├── frame_cache.rs
│   │       ├── converter.rs
│   │       ├── transitions.rs
│   │       └── scheduler.rs
│   ├── virtual-camera/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── media_source.rs
│   │       ├── media_stream.rs
│   │       ├── class_factory.rs
│   │       └── registration.rs
│   └── shared-memory/
│       ├── Cargo.toml
│       └── src/
│           ├── lib.rs
│           ├── protocol.rs
│           └── frame_buffer.rs
├── installer/
├── assets/
├── tests/
└── docs/
```

Root `Cargo.toml` example:

```toml
[workspace]
resolver = "2"
members = [
    "crates/desktop-app",
    "crates/video-engine",
    "crates/virtual-camera",
    "crates/shared-memory",
]
```

The native camera crate must produce a DLL (`crate-type = ["cdylib"]`). Keep the COM ABI, GUIDs, exported functions, and registration logic in that crate. The tree above is a proposed layout, not an existing buildable workspace.

## 7. Implementation details

### 7.1 Scene model and manager

The scene manager is the single owner of active scene selection and playback state. UI actions and global hotkeys send commands to the engine rather than modifying the decoder directly.

The following is illustrative Rust code for the scene state model:

```rust
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationMode {
    Restart,
    Resume,
    Continuous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndMode {
    Loop,
    HoldLastFrame,
    ReturnToDefault,
    NextScene,
}

#[derive(Debug)]
pub struct VideoScene {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    pub hotkey: Option<String>,
    pub activation: ActivationMode,
    pub end_mode: EndMode,
    pub position: Duration,
}

#[derive(Default)]
pub struct SceneManager {
    pub scenes: Vec<VideoScene>,
    pub active_scene: Option<u64>,
}

impl SceneManager {
    pub fn switch_to(&mut self, id: u64) -> bool {
        let Some(scene) = self.scenes.iter_mut().find(|s| s.id == id) else {
            return false;
        };

        if scene.activation == ActivationMode::Restart {
            scene.position = Duration::ZERO;
        }

        self.active_scene = Some(id);
        true
    }
}

pub enum EngineCommand {
    SwitchScene(u64),
    NextScene,
    PreviousScene,
    Pause,
    Resume,
    Restart,
    Seek(Duration),
    StartCamera,
    StopCamera,
    Shutdown,
}
```

This example only models state and commands. A real engine must record outgoing playback position, maintain continuous-mode clocks, handle decoder seeks, validate incoming frames and commit switches when the new source is ready.

### 7.2 Global hotkeys

Use `global-hotkey` or the Win32 `RegisterHotKey` API. In the latter case, run a Windows message loop that processes `WM_HOTKEY` events. Map each registered hotkey ID to an `EngineCommand`, then dispatch it to the playback engine through a channel. Keep message-loop ownership and registration/unregistration on the appropriate thread.

### 7.3 Video decoding

Use Media Foundation Source Reader to open video files and request decoded video frames. Normalize decoded frames to the selected output geometry and pixel format. Use the source timestamps for playback and a separate monotonic clock for camera output.

Start with software-compatible decoding and conversion. Add hardware-accelerated decoding and GPU conversion after the basic pipeline is working. Validate codec availability rather than assuming all containers are playable.

### 7.4 Continuous frame scheduler

Run a dedicated scheduler at the configured output frame rate. At 30 FPS the nominal frame interval is approximately 33.33 ms. Calculate scheduled deadlines from a monotonic clock instead of accumulating rounded sleep intervals.

For each output tick:

1. Process pending engine commands.
2. Select a ready frame for the active scene and playback time.
3. Apply any transition and output conversion.
4. Publish the resulting frame to shared memory and the UI preview.
5. Advance the output timeline, regardless of source switches, seeks, loops or pauses.
6. Drop or repeat frames when appropriate to maintain cadence; do not let queues grow indefinitely.

For Media Foundation samples, use monotonic presentation timestamps and sample durations in 100-nanosecond units. Handle consumer requests and stream lifecycle according to the Media Foundation contracts; the scheduler alone is not a complete camera source.

### 7.5 Shared memory protocol

Use a versioned Win32 file mapping with an explicitly defined binary layout. The desktop application is the frame producer; the camera source reads a consistent snapshot. Start with a double buffer or bounded ring buffer and a cross-process synchronization strategy.

Suggested header fields:

| Field | Purpose |
| --- | --- |
| Magic + protocol version | Validate the mapping |
| Width, height, stride | Describe frame layout |
| Pixel format | Identify NV12, RGB32, etc. |
| Frame length | Validate buffer access |
| Sequence number | Detect fresh or missed frames |
| Timestamp | Track frame production time |
| Active buffer index | Identify published frame slot |
| Producer state / heartbeat | Detect stopped or stale producer |

Validate all lengths and offsets before reading. Avoid transmitting Rust references, pointers, `Vec` or other process-local objects. Define synchronization and publication ordering explicitly to prevent torn reads; a buffer index alone is insufficient. Configure file mapping permissions so the Windows camera host can access the intended producer's frames without broadly exposing them to unrelated processes or users. Test the actual host security context.

A tightly packed 1080p NV12 frame uses about 3.1 MB, or about 93 MB/s of raw frame data at 30 FPS, before alignment and extra copies. Keep caches bounded and avoid pre-decoding complete long videos into RAM.

### 7.6 Native Media Foundation camera source

Use Microsoft's virtual camera sample as the behavioral reference for a Rust implementation. The work includes:

- Initialize COM and Media Foundation appropriately for each participating process/thread.
- Define a stable COM CLSID and implement the class factory and required DLL exports.
- Implement the relevant media source and stream interfaces, including event queues, descriptors, sample requests, start/stop/shutdown behavior, and any additional interfaces required by the chosen virtual-camera source contract.
- Advertise supported media types and produce properly formatted `IMFSample` objects.
- Register the source CLSID so Windows can activate it from the camera host.
- Create and start the virtual camera through `MFCreateVirtualCamera` and `IMFVirtualCamera`.
- Implement session or persistent camera lifetime intentionally, including cleanup and explicit removal.
- Handle camera-host restarts, producer shutdown, mapping errors and multiple consumer requests safely.

`MFCreateVirtualCamera` registers a software camera; it does not decode videos or transmit frames by itself. The COM source implementation and registration are essential. Native interface signatures, SDK requirements, and permissions must be checked against the actual Windows SDK and selected `windows` crate version before coding. Do not treat registration snippets as a complete working camera.

### 7.7 Settings profile

Example `profile.json`:

```json
{
  "schema_version": 1,
  "camera": {
    "name": "Rust Virtual Camera",
    "width": 1280,
    "height": 720,
    "fps": 30,
    "pixel_format": "NV12",
    "fit": "letterbox"
  },
  "default_scene_id": 1,
  "transition": {
    "type": "instant",
    "duration_ms": 0
  },
  "scenes": [
    {
      "id": 1,
      "name": "Intro",
      "path": "C:/Videos/intro.mp4",
      "hotkey": "F1",
      "activation": "restart",
      "end_mode": "loop"
    },
    {
      "id": 2,
      "name": "Second video",
      "path": "C:/Videos/video_02.mp4",
      "hotkey": "F2",
      "activation": "resume",
      "end_mode": "hold_last_frame"
    }
  ]
}
```

Store user preferences in a per-user application-data directory. Use atomic settings writes where practical, handle invalid profiles and preserve backwards compatibility through schema versioning.

## 8. Performance and reliability targets

These are engineering goals, not measured benchmarks.

| Target | Initial goal |
| --- | --- |
| Output | 720p / 30 FPS |
| Preloaded scene switch | Under 100 ms on representative hardware |
| Camera connection | No disconnect during normal scene switches |
| Frame queues | Bounded with explicit backpressure/drop policy |
| UI responsiveness | No blocking decoding or camera I/O on UI thread |
| Idle resource use | Avoid decoding all inactive sources continuously |
| Producer crash | Detect stale frames; use explicit fallback slate |

Preload a small number of frames for likely next scenes. For continuous mode, maintain a logical clock and seek/pre-roll on activation where appropriate, rather than decoding every inactive video indefinitely. Crossfades may need two active decoders.

## 9. Development roadmap

### Phase 1 — Desktop player and scene library

- [ ] Set up Rust workspace and Windows development environment.
- [ ] Build the egui desktop interface.
- [ ] Import and decode one MP4 file with Media Foundation.
- [ ] Show decoded frames in a live preview.
- [ ] Implement scene library and scene selection.
- [ ] Add configurable global hotkeys.
- [ ] Implement restart, resume, looping, pause and seek.
- [ ] Save scene profiles.

### Phase 2 — Native virtual camera MVP

- [ ] Build a Rust COM DLL and register its class factory.
- [ ] Implement media source, stream, event queue and sample delivery.
- [ ] Output a simple test pattern through the native Windows virtual camera.
- [ ] Implement a versioned shared-memory protocol with safe synchronization.
- [ ] Deliver actual decoded video frames from desktop app to camera DLL.
- [ ] Keep output running while switching between scenes.
- [ ] Test Windows camera enumeration and application compatibility.

### Phase 3 — Performance and advanced playback

- [ ] Implement frame preloading and bounded caches.
- [ ] Add continuous activation mode and end-of-file actions.
- [ ] Add optional crossfade transitions.
- [ ] Add mirror, rotate, crop and playback speed.
- [ ] Add 1080p / 60 FPS modes after baseline testing.
- [ ] Investigate Direct3D hardware acceleration.
- [ ] Add system tray operation, metrics and robust recovery.

### Phase 4 — Distribution

- [ ] Build release binaries for x64.
- [ ] Package and register the COM DLL and application with a Windows installer.
- [ ] Test install, upgrade, removal and appropriate privilege requirements.
- [ ] Consider code signing for distribution.
- [ ] Verify operation on a clean Windows 11 machine.
- [ ] Document supported codecs, camera consumers and known limitations.
- [ ] Consider Windows 10 backend and virtual audio as separate future projects.

## 10. Test and acceptance criteria

| Test | Expected result |
| --- | --- |
| Import multiple videos | Each valid file appears as an individually selectable scene |
| Global shortcut | Activates the intended scene while another window has focus |
| Conflicting hotkey | User sees an error and can choose a different shortcut |
| Camera enumeration | Virtual camera appears in compatible Windows capture software |
| Rapid scene switches | No camera re-registration, deadlock or unbounded queue growth |
| Mixed source formats | Output maintains negotiated resolution, format and cadence |
| Loop, pause and seek | Camera keeps producing frames with monotonic timestamps |
| Missing/corrupt file | Error is visible; previous valid frame or fallback remains available |
| Decoder not ready | No unnecessary black flash; previous frame is retained until ready or fallback timeout |
| Multiple consumers | Supported concurrent use works or fails cleanly with a clear error |
| Producer stops unexpectedly | Camera source detects stale output and follows fallback policy |
| Long-running playback | No growing memory usage, handle leaks or cumulative timestamp drift |
| Install/uninstall | Application and camera registration are created and removed cleanly |

Use a local capture test harness first, then test real consumer applications such as a browser camera test, Windows Camera, Zoom, or Discord where prerecorded feeds are allowed. Compatibility must be measured, not assumed.

## 11. Technical references

- [Microsoft windows-rs](https://github.com/microsoft/windows-rs)
- [Microsoft: MFCreateVirtualCamera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera)
- [Microsoft Windows Camera samples](https://github.com/microsoft/Windows-Camera)
- [Media Foundation programming guide](https://learn.microsoft.com/en-us/windows/win32/medfound/media-foundation-programming-guide)
- [Win32 RegisterHotKey](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerhotkey)
- [egui](https://github.com/emilk/egui)
- [global-hotkey crate](https://crates.io/crates/global-hotkey)
- [serde](https://serde.rs/)

Select and pin dependency versions during implementation. Reference links are included as starting points; this specification does not claim to verify their current contents or build compatibility.

## 12. Definition of done (MVP)

On a supported Windows 11 x64 machine, the installed application can import at least three videos, preview them, assign and use global keyboard shortcuts, and deliver the selected video to a native registered virtual camera at 720p/30 FPS. Switching videos, pausing and looping do not disconnect an active camera consumer. The application runs without OBS or an external video player, handles basic failures visibly, and uninstalls its camera registration cleanly.

**Core design principle:** one persistent virtual camera, multiple independently managed video scenes, and a continuous output timeline.
