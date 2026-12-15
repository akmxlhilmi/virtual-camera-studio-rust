#Requires -RunAsAdministrator
# Installs and registers the Rust Virtual Camera source DLL (machine-wide; Frame Server runs as
# LocalService and can only load COM classes from HKLM and files it can read).
# Build first:  cargo build --release -p virtual-camera
param([string]$Dll = (Join-Path $PSScriptRoot '..\target\release\virtual_camera_source.dll'))
$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Dll)) { throw "Not found: $Dll. Run: cargo build --release -p virtual-camera" }
$dest = Join-Path $env:ProgramFiles 'RustVirtualCamera'
$target = Join-Path $dest 'VirtualCameraSource.dll'
New-Item -ItemType Directory -Force $dest | Out-Null

try {
    Copy-Item $Dll $target -Force
} catch {
    # Frame Server, and the studio app itself once it has started the camera, keep the DLL loaded.
    Write-Host 'DLL in use; stopping camera services...'
    'FrameServer', 'FrameServerMonitor' | ForEach-Object { Stop-Service $_ -Force -ErrorAction SilentlyContinue }
    try {
        Copy-Item $Dll $target -Force
    } catch {
        throw "Still in use. Close Rust Virtual Camera Studio (and camera apps), then rerun. Holders: $(tasklist /m VirtualCameraSource.dll | Out-String)"
    }
}

# Diagnostics log the camera source writes to, as LocalService (S-1-5-19) or a user (S-1-5-32-545).
$log = Join-Path $env:ProgramData 'RustVirtualCamera'
New-Item -ItemType Directory -Force $log | Out-Null
icacls $log /grant '*S-1-5-19:(OI)(CI)M' '*S-1-5-32-545:(OI)(CI)M' | Out-Null

$p = Start-Process regsvr32.exe -ArgumentList '/s', "`"$target`"" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "regsvr32 failed with exit code $($p.ExitCode)" }
Write-Host "Installed and registered $target"
Write-Host "Log: $log\camera.log"
