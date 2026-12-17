# Rust Virtual Camera Studio

Plays prerecorded videos into a native Windows 11 virtual camera ("HD Webcam"),
switching scenes with global hotkeys without disconnecting the camera.
Design: [rust-virtual-camera-studio.md](rust-virtual-camera-studio.md).
Support notes and limitations: [docs/notes.md](docs/notes.md).

## Install

Run `dist\RustVirtualCameraStudio-Setup-<version>.exe` (administrator; per-machine). It installs
the studio and the camera source to `C:\Program Files\RustVirtualCamera\`, registers the camera
source, and adds a Start-menu shortcut. Uninstall from Settings > Apps; your scenes in
`%APPDATA%\RustVirtualCamera` are kept unless you choose to delete them. Silent: `/S`.

## Build

```powershell
.\scripts\build-release.ps1
```

Runs the tests, builds release, and writes the installer to `dist\` (needs NSIS 3:
`winget install NSIS.NSIS`). For development without the installer:

```powershell
cargo build --release --workspace
.\scripts\install-camera.ps1     # as administrator: copies + registers the camera DLL only
.\target\release\VirtualCameraStudio.exe
```

Close the studio before reinstalling: it keeps the camera DLL loaded while the camera is on.

## Use

1. **+ Add Videos**, then **Start Camera** (or Ctrl+Alt+S). Pick "HD Webcam" in any app.
2. Switch scenes with their hotkeys (Ctrl+Alt+1..9 by default), Ctrl+Alt+Arrow for next/previous,
   or the Activate buttons. Hotkeys work while the studio is minimized or in the tray.
3. Per scene: on switch Restart / Resume / Continuous; at end Loop / Hold / Return to default /
   Play next; under "Picture & speed": mirror, rotate, crop, fit (letterbox, fill, stretch), speed.
4. Scene transition: Instant or Crossfade (100-1000 ms).
5. Output format: 1080p, 720p, 480p or 240p at 15-60 FPS. Changing it restarts the camera;
   apps using it must reopen it. Consumers can ask for NV12, I420, YUY2 or YV12.

The camera exists while the studio runs and is removed when it exits.

## Verify

```powershell
cargo test --workspace
cargo run --release -p video-engine --example capture_probe 300
cargo run --release -p video-engine --example decode_bench <video> [frames]
```

The probe opens the camera like a normal app and prints format, FPS and timestamp checks; set
`PROBE_SNAPSHOT=out.bmp` to save the last frame's luma. `decode_bench` measures decode, compose
and NV12 conversion cost per frame. The camera source logs to
`C:\ProgramData\RustVirtualCamera\camera.log`.

## Layout

| Path | Role |
| --- | --- |
| `crates/desktop-app` | `VirtualCameraStudio.exe`: egui UI, hotkeys, tray, profile (`%APPDATA%\RustVirtualCamera\profile.json`) |
| `crates/video-engine` | Media Foundation decoding, background loader + preload cache, compose/transitions, scheduler, camera registration |
| `crates/shared-memory` | Frame protocol v2: seqlock over a named file mapping, output modes, RGBA→NV12 |
| `crates/virtual-camera` | `VirtualCameraSource.dll`: IMFActivate → IMFMediaSourceEx → NV12 stream |
| `installer/studio.nsi` | NSIS installer |
