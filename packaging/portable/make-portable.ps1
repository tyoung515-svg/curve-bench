# Builds the portable (no installer) Curve Bench preview into dist\curve-bench-<version>-preview-win64.zip
# Run from anywhere in Windows PowerShell 5.1 or PowerShell 7. Needs: Rust (stable), Node 20+, .NET Framework 4.8 (in-box).
param([string]$Version = '0.1.0')
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$name = "curve-bench-$Version-preview-win64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name

# Keep build-machine paths (user name, checkout folder) out of the binaries.
$env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~ --remap-path-prefix=$root=."
$env:CB_RELEASE_NO_PDB = '1'

Push-Location (Join-Path $root 'app')
try {
  npm ci --no-audit --no-fund
  if ($LASTEXITCODE) { throw 'npm ci failed' }
  npx tauri build --no-bundle
  if ($LASTEXITCODE) { throw 'tauri build failed' }
} finally { Pop-Location }

Push-Location $root
try {
  cargo build --release -p benchd
  if ($LASTEXITCODE) { throw 'cargo build benchd failed' }
} finally { Pop-Location }

& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'bridge\build.ps1')
if ($LASTEXITCODE) { throw 'bridge build failed' }

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'cb-bridge'), (Join-Path $stage 'layouts') | Out-Null
Copy-Item (Join-Path $root 'target\release\curve-bench-app.exe') (Join-Path $stage 'Curve Bench.exe')
Copy-Item (Join-Path $root 'target\release\benchd.exe') $stage
Copy-Item (Join-Path $root 'bridge\bin\*') (Join-Path $stage 'cb-bridge') -Recurse -Exclude 'real-check', '*.pdb'
Copy-Item (Join-Path $root 'layouts\*.json') (Join-Path $stage 'layouts')
Copy-Item (Join-Path $PSScriptRoot 'start-helper.cmd') $stage
foreach ($f in 'LICENSE', 'README.md', 'THIRD_PARTY.md') { Copy-Item (Join-Path $root $f) $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'licenses') | Out-Null
Copy-Item (Join-Path $root 'app\licenses\*') (Join-Path $stage 'licenses')

$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $stage -DestinationPath $zip
$h = (Get-FileHash $zip -Algorithm SHA256).Hash
"$h  $name.zip" | Set-Content -Encoding ascii "$zip.sha256"
"built $zip"
"sha256 $h"
