<#
.SYNOPSIS
  Assemble the files the Tauri NSIS bundle ships next to the app: benchd.exe, pawnio\, cb-bridge\ and layouts\.

.DESCRIPTION
  Copies (never builds, never installs, never elevates):
    target\<Profile>\benchd.exe          -> <Out>\benchd.exe
    packaging\pawnio-modules\*           -> <Out>\pawnio\
    <BridgeDir>\*  (no .pdb)             -> <Out>\cb-bridge\
    <RepoRoot>\layouts\*.json            -> <Out>\layouts\
  and writes <Out>\MANIFEST.txt with the SHA-256 of every staged file.
  packaging\tauri-bundle.json points Tauri's bundle.resources at <Out> (default: target\installer-stage); the same entries
  are in app\src-tauri\tauri.conf.json. benchd looks for the BIOS layouts in <folder of benchd.exe>\layouts\ first, so the
  installer must put them there (without them it falls back to the two copies compiled into cb-bios and logs a warning).

  Build first:   cargo build --release -p benchd        (benchd.exe)
                 bridge\build.ps1                       (bridge\bin\cb-bridge.exe and its DLLs)

.EXAMPLE
  pwsh packaging\stage.ps1
  pwsh packaging\stage.ps1 -Profile debug -Out $env:TEMP\cb-stage
#>
param(
  [ValidateSet('release', 'debug')][string]$Profile = 'release',
  [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
  [string]$BridgeDir,
  [string]$Out
)
$ErrorActionPreference = 'Stop'
if (-not $BridgeDir) { $BridgeDir = Join-Path $RepoRoot 'bridge\bin' }
if (-not $Out) { $Out = Join-Path $RepoRoot 'target\installer-stage' }
$LayoutsDir = Join-Path $RepoRoot 'layouts'

$benchd = Join-Path $RepoRoot "target\$Profile\benchd.exe"
if (-not (Test-Path -LiteralPath $benchd)) { throw "benchd.exe not found at $benchd. Run: cargo build --release -p benchd" }
if (-not (Test-Path -LiteralPath (Join-Path $BridgeDir 'cb-bridge.exe'))) { throw "cb-bridge.exe not found in $BridgeDir. Run bridge\build.ps1 first." }
$layoutFiles = @(Get-ChildItem -LiteralPath $LayoutsDir -Filter '*.json' -File -ErrorAction SilentlyContinue)
if ($layoutFiles.Count -eq 0) { throw "no BIOS layout files (*.json) in $LayoutsDir" }

if (Test-Path -LiteralPath $Out) { Remove-Item -LiteralPath $Out -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $Out 'cb-bridge') -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $Out 'layouts') -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $Out 'pawnio') -Force | Out-Null
$mods = Join-Path $RepoRoot 'packaging\pawnio-modules'
Copy-Item (Join-Path $mods '*') (Join-Path $Out 'pawnio')
Copy-Item -LiteralPath $benchd -Destination (Join-Path $Out 'benchd.exe')
Get-ChildItem -LiteralPath $BridgeDir -File | Where-Object { $_.Extension -ne '.pdb' } |
  Copy-Item -Destination (Join-Path $Out 'cb-bridge')
$layoutFiles | Copy-Item -Destination (Join-Path $Out 'layouts')

$lines = Get-ChildItem -LiteralPath $Out -Recurse -File | Where-Object { $_.Name -ne 'MANIFEST.txt' } | ForEach-Object {
  $rel = $_.FullName.Substring($Out.Length).TrimStart('\')
  '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLower(), $rel
}
$lines | Set-Content -LiteralPath (Join-Path $Out 'MANIFEST.txt') -Encoding ascii
Write-Host "staged $($lines.Count) files in $Out"
$lines | ForEach-Object { Write-Host "  $_" }
