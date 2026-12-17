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

Not yet tested: Zoom, Teams, Discord, OBS. They use the same Frame Server path, so they are
expected to work; report the app and `camera.log` if one does not.

### Browsers (Chrome / Edge, WebRTC)

Chrome captures through Media Foundation on Windows. It accepts NV12, I420, YUY2 and YV12 from
the camera, but WebRTC pipelines prefer I420, so the camera offers all four and converts from
its internal NV12. `camera.log` records the subtype the page selected ("consumer selected ...")
and every power-of-two sample count, which is the first thing to check when a site shows no
picture.

Sites can reject a camera for reasons outside the driver: a virtual-camera policy (ome.tv's
rules prohibit webcam emulators), missing 480p modes, or a device label they filter. The
camera therefore advertises 640x480/320x240 at 15/30 FPS besides 720p/1080p, and registers
under a hardware-style identity ("HD Webcam", Generic USB device with VID/PID).

## Reset camera

`Reset camera` (button, tray menu, or the `Reset camera` shortcut, default Ctrl+Alt+D) moves
to the next identity: "HD Webcam", then "HD Webcam 2", "HD Webcam 3", ... If the camera is
running it restarts under the new name; if it is off, the next start uses it. Apps reopened
after a reset see a different device. The position is saved in the profile, so a restart of
the studio keeps it.

Chrome derives `deviceId` from the camera's symbolic link
(`\\?\swd#vcamdevapi#<hash>#{e5323777-...}\{fcebba03-...}`), which comes from the camera name,
and it groups by label. Verified in Chromium: after a reset `enumerateDevices` reports
`HD Webcam 2 (Windows Virtual Camera)` with a new `deviceId`, and `getUserMedia` still
returns 1280x720@30. No administrator reinstall is needed per reset: the session camera
accepts any name, and the source class stays registered.

## Limitations

- One mode per camera session: the selected resolution and FPS, converted to whichever of
  NV12/I420/YUY2/YV12 the consumer selects. Apps that require MJPEG or RGB will not see a
  usable format.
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
