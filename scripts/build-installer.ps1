# Builds the Windows installer (NSIS setup .exe) for Limedrop.
#
#   powershell -ExecutionPolicy Bypass -File scripts/build-installer.ps1
#
# Output: target\release\bundle\nsis\Limedrop_<version>_x64-setup.exe
#
# The browser extension pairs with the app through tool53-native-host.exe, which
# must sit next to the main executable. It is built first and handed to Tauri as
# an "external binary". That setting lives in src-tauri/tauri.bundle.conf.json
# and is only used here, so normal `cargo run` / `cargo test` don't need it.

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$triple = ((rustc -vV | Select-String "^host:").ToString() -replace "^host:\s*", "").Trim()
Write-Host "Target: $triple"

Write-Host "Building the native messaging host..."
cargo build --release -p server --bin tool53-native-host
if ($LASTEXITCODE -ne 0) { throw "native host build failed" }

$binDir = Join-Path $root "src-tauri\binaries"
New-Item -ItemType Directory -Force $binDir | Out-Null
Copy-Item -Force (Join-Path $root "target\release\tool53-native-host.exe") (Join-Path $binDir "tool53-native-host-$triple.exe")

Write-Host "Building the installer..."
npx tauri build --config src-tauri/tauri.bundle.conf.json
if ($LASTEXITCODE -ne 0) { throw "tauri build failed" }

$out = Get-ChildItem (Join-Path $root "target\release\bundle\nsis") -Filter "*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
Write-Host ""
Write-Host "Installer ready: $($out.FullName)"
