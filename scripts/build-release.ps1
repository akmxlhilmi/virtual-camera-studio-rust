# Tests, release build, and the NSIS installer in dist\.
# Needs NSIS 3 (winget install NSIS.NSIS).
# No $ErrorActionPreference = 'Stop': PowerShell 5.1 treats cargo's stderr progress as errors.
# Exit codes are checked instead.
$root = Split-Path $PSScriptRoot -Parent
Push-Location $root
try {
    cargo test --workspace
    if ($LASTEXITCODE) { throw 'tests failed' }
    cargo build --release --workspace
    if ($LASTEXITCODE) { throw 'build failed' }

    $version = (cargo pkgid -p desktop-app) -replace '.*[@#]', ''
    $makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
    if (-not $makensis) { $makensis = Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe' }
    if (-not (Test-Path $makensis)) { throw 'makensis not found: winget install NSIS.NSIS' }

    New-Item -ItemType Directory -Force (Join-Path $root 'dist') | Out-Null
    $out = Join-Path $root "dist\RustVirtualCameraStudio-Setup-$version.exe"
    & $makensis /V2 "/DVERSION=$version" "/DSRC=$root\target\release" "/DOUT=$out" (Join-Path $root 'installer\studio.nsi')
    if ($LASTEXITCODE) { throw 'makensis failed' }
    Write-Host "Installer: $out"
} finally {
    Pop-Location
}
