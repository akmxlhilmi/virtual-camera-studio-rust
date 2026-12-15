# Rust Virtual Camera Studio

Plays prerecorded videos into a native Windows 11 virtual camera ("Rust Virtual Camera"),
switching scenes with global hotkeys without disconnecting the camera.
Design: [rust-virtual-camera-studio.md](rust-virtual-camera-studio.md).

## Build

```powershell
cargo build --release --workspace
```

## Install the camera source (once, as administrator)

```powershell
.\scripts\install-camera.ps1
```

Copies `virtual_camera_source.dll` to `C:\Program Files\RustVirtualCamera\` and registers it
machine-wide (Frame Server runs as LocalService and only sees HKLM COM classes).
Close the studio app before re-installing. Remove with `.\scripts\uninstall-camera.ps1`.

## Use

```powershell
.\target\release\desktop-app.exe
```

Add videos, then **Start Camera** (or Ctrl+Alt+S). Select "Rust Virtual Camera" in any camera
app. The camera exists while the studio runs and is removed when it exits.

## Verify

```powershell
cargo test --workspace
cargo run --release -p video-engine --example capture_probe 300
```

The probe opens the camera like a normal app and checks resolution, NV12 format, 30 FPS
pacing and monotonic timestamps. Set `PROBE_SNAPSHOT=out.bmp` to save the last frame's luma.
The camera source logs to `C:\ProgramData\RustVirtualCamera\camera.log`.

## Layout

| Crate | Role |
| --- | --- |
| `desktop-app` | egui UI, global hotkeys, profile (`%APPDATA%\RustVirtualCamera\profile.json`) |
| `video-engine` | Media Foundation decoding, scenes, 30 FPS scheduler, camera registration |
| `shared-memory` | Frame protocol: seqlock over a named file mapping, RGBA→NV12 |
| `virtual-camera` | COM DLL: IMFActivate → IMFMediaSourceEx → NV12 stream |
