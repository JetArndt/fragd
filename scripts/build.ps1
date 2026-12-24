# Build FRAGD on Windows: desktop app (C++/C/Rust core + web assets), server and headless client.
# Usage:  powershell -ExecutionPolicy Bypass -File scripts\build.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

Write-Host '==> Building desktop app (Release)'
cmake -S apps/desktop -B build/desktop -G 'Visual Studio 17 2022' -A x64
if ($LASTEXITCODE -ne 0) { throw 'CMake configure failed' }
cmake --build build/desktop --config Release --parallel
if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed' }

Write-Host '==> Building relay server and headless client (Release)'
cargo build --release -p fragd-server -p fragd-cli
if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed' }

Write-Host ''
Write-Host 'Build complete:'
Write-Host "  Desktop app : $root\build\desktop\Release\fragd.exe"
Write-Host "  Core DLL    : $root\build\desktop\Release\fragd_core.dll"
Write-Host "  Relay       : $root\target\release\fragd-server.exe"
Write-Host "  Headless CLI: $root\target\release\fragd.exe"
Write-Host ''
Write-Host 'Run:'
Write-Host "  $root\target\release\fragd-server.exe --bind 127.0.0.1:8787 --relay-bind 127.0.0.1:8788"
Write-Host "  $root\build\desktop\Release\fragd.exe"
