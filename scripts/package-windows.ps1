# Package the Windows release: portable ZIP + Inno Setup installer.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1 [-Version 0.1.0]
param(
    [string]$Version = '0.1.0',
    [string]$BuildDir = 'build\desktop\Release',
    [string]$DistDir = 'dist',
    [switch]$SkipInstaller
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$build = Join-Path $root $BuildDir
foreach ($required in @('fragd.exe', 'fragd_core.dll', 'web\index.html')) {
    if (-not (Test-Path (Join-Path $build $required))) {
        throw "Missing $required in $build. Build the desktop app first."
    }
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

# Portable ZIP: exe + core DLL + web assets.
$portableRoot = Join-Path $root 'build\portable'
$portableApp = Join-Path $portableRoot 'FRAGD'
if (Test-Path $portableRoot) { Remove-Item -Recurse -Force $portableRoot }
New-Item -ItemType Directory -Force -Path $portableApp | Out-Null
Copy-Item (Join-Path $build 'fragd.exe') $portableApp
Copy-Item (Join-Path $build 'fragd_core.dll') $portableApp
Copy-Item (Join-Path $build 'web') (Join-Path $portableApp 'web') -Recurse
$portableZip = Join-Path $DistDir "fragd-$Version-windows-portable-x64.zip"
if (Test-Path $portableZip) { Remove-Item -Force $portableZip }
Compress-Archive -Path $portableApp -DestinationPath $portableZip -CompressionLevel Optimal
Write-Host "Portable: $(Join-Path $root $portableZip)"

if ($SkipInstaller) { exit 0 }

$isccCandidates = @()
if ($env:ISCC_EXE) { $isccCandidates += $env:ISCC_EXE }
$isccCandidates += @(
    'C:\Program Files (x86)\Inno Setup 7\ISCC.exe',
    'C:\Program Files\Inno Setup 7\ISCC.exe',
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe',
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 7\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
)
$iscc = $isccCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    $cmd = Get-Command iscc.exe -ErrorAction SilentlyContinue
    if ($cmd) { $iscc = $cmd.Source }
}
if (-not $iscc) {
    Write-Warning 'Inno Setup 6 (ISCC.exe) was not found; skipping the installer.'
    exit 0
}

$iss = Join-Path $root 'packaging\windows\fragd.iss'
$sourceAbs = (Resolve-Path $build).Path
$distAbs = (Join-Path $root $DistDir)
& $iscc "/DMyAppVersion=$Version" "/DSourceDir=$sourceAbs" "/DOutputDir=$distAbs" $iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
Write-Host "Installer: $(Join-Path $root (Join-Path $DistDir "fragd-$Version-windows-setup-x64.exe"))"
