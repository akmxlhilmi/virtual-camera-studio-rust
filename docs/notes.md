# Support notes

## Requirements

- Windows 11 (build 22000+), 64-bit. The camera uses `MFCreateVirtualCamera`, which Windows 10
  does not have.
- Administrator rights to install (the camera source is registered machine-wide, because the
  Windows Frame Server service only loads camera sources registered in HKLM).

## Video files

Anything Windows Media Foundation can decode on the machine: MP4/MOV/M4V (H.264, AAC audio
ignored), WMV, AVI with common codecs. HEVC/H.265 needs the "HEVC Video Extensions" from the
Microsoft Store; VP9/AV1 need their store extensions. MKV is supported when the installed
Media Foundation version has the MKV source (Windows 11 does). Audio is never played or sent.

Hardware decoding is used when the GPU driver offers it. Measured on the development machine
(`decode_bench`, 1080p60 H.264): decode 3.2 ms, compose 3.3 ms, NV12 conversion 3.2 ms per
frame, well inside the 16.7 ms a 60 FPS frame allows.

## Tested consumers

| App | Result |
| --- | --- |
| Windows Camera | Works: live switching, 720p30 |
| `capture_probe` (Media Foundation source reader, like most apps) | 720p30 (30.0 FPS) and 1080p60 (60.0 FPS), monotonic timestamps |

Not yet tested: browsers (getUserMedia), Zoom, Teams, Discord, OBS. They use the same Frame
Server path, so they are expected to work; report the app and `camera.log` if one does not.

## Limitations

- One format per camera session: NV12 at the selected mode. Apps that require MJPEG or RGB
  will not see a usable format.
- The camera exists only while the studio runs (session lifetime). Apps must reopen it after
  a restart of the studio or a change of output format.
- When the studio is not sending frames, the camera shows a dark idle pattern with a moving bar.
- Compose and colour conversion run on the CPU (multithreaded). A GPU (D3D11) path is future work.
- Code is unsigned: SmartScreen warns on first run of the installer ("Windows protected your
  PC" > More info > Run anyway).

## Code signing (for distribution)

Sign both binaries before building the installer, then the installer itself:

```powershell
signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a target\release\VirtualCameraStudio.exe target\release\virtual_camera_source.dll
# build the installer, then
signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a dist\RustVirtualCameraStudio-Setup-*.exe
```

`signtool` ships with the Windows SDK. An EV or OV code-signing certificate is required; an
EV certificate avoids the SmartScreen reputation warning immediately.

## Troubleshooting

- "Camera source DLL is not registered": reinstall (or run `scripts\install-camera.ps1`).
- Camera listed but black/idle pattern: the studio is not running or the camera was started
  with a different output format than the studio now sends; stop and start the camera.
- Reinstall fails with the DLL in use: exit the studio (tray > Exit). A copy still held by the
  Frame Server is renamed and removed at the next reboot.
- Logs: `C:\ProgramData\RustVirtualCamera\camera.log` (camera source, one line per event).

## Future work

- Windows 10 backend (DirectShow filter) for machines without `MFCreateVirtualCamera`.
- Virtual microphone carrying the video's audio track.
- D3D11 texture pipeline end to end (decode → compose → camera) to cut CPU use.
- Per-app compatibility testing listed above.
