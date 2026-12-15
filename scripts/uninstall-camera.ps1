#Requires -RunAsAdministrator
# Unregisters and removes the Rust Virtual Camera source DLL. Close the desktop app first
# (its session camera is removed automatically when the app exits).
$ErrorActionPreference = 'Stop'

$dest = Join-Path $env:ProgramFiles 'RustVirtualCamera'
$target = Join-Path $dest 'VirtualCameraSource.dll'
if (Test-Path $target) {
    $p = Start-Process regsvr32.exe -ArgumentList '/u', '/s', "`"$target`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { Write-Warning "regsvr32 /u exit code $($p.ExitCode)" }
    try {
        Remove-Item $dest -Recurse -Force
    } catch {
        'FrameServer', 'FrameServerMonitor' | ForEach-Object { Stop-Service $_ -Force -ErrorAction SilentlyContinue }
        Remove-Item $dest -Recurse -Force
    }
}
Remove-Item (Join-Path $env:ProgramData 'RustVirtualCamera') -Recurse -Force -ErrorAction SilentlyContinue
Write-Host 'Rust Virtual Camera source removed.'
