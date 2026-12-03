# Builds the portable (no installer) Curve Bench preview into dist\curve-bench-<version>-preview-win64.zip
# Run from anywhere in Windows PowerShell 5.1 or PowerShell 7. Needs: Rust (stable), Node 20+, and for the optional
# plug-in .NET Framework 4.8 (in-box on Windows 10/11).
#
# Layout of the zip:
#   Curve Bench.exe, benchd.exe, start-helper.cmd     the app and the helper
#   pawnio\                                          PawnIO module blobs benchd loads (LGPL-2.1, with their source)
#   cb-bridge\                                       OPTIONAL plug-in (LibreHardwareMonitor / HWiNFO): fans and board sensors
#                                                    the native bridge has no profile for yet. Delete the folder to run
#                                                    without it. -NoPlugin leaves it out of the zip.
#   layouts\, licenses\, LICENSE, README.md, THIRD_PARTY.md
#
# -SkipBuild packages what is already built (target\release, bridge\bin). The finished zip is scanned for the build
# machine's user name, computer name and profile path (plus any words in $env:CB_RELEASE_SCAN_WORDS, separated by ';')
# in ASCII and UTF-16; any hit stops the script, except those listed in $env:CB_RELEASE_SCAN_ALLOW as
# '<path in the zip>:<word>' (';'-separated), for third-party files that carry their author's own details.
param(
  [string]$Version = '0.3.0',
  [switch]$NoPlugin,
  [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$suffix = if ($NoPlugin) { '-native-only' } else { '' }
$name = "curve-bench-$Version-preview-win64$suffix"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }

# 1. The PawnIO modules must be exactly the vendored, hashed files.
$mods = Join-Path $root 'packaging\pawnio-modules'
foreach ($line in Get-Content (Join-Path $mods 'SHA256SUMS')) {
  if (-not $line.Trim()) { continue }
  $want, $file = $line -split '\s+', 2
  $got = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $mods $file)).Hash.ToLower()
  if ($got -ne $want) { throw "packaging\pawnio-modules\$file does not match SHA256SUMS ($got)" }
}

if (-not $SkipBuild) {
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

  if (-not $NoPlugin) {
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'bridge\build.ps1')
    if ($LASTEXITCODE) { throw 'bridge build failed' }
  }
}

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'layouts'), (Join-Path $stage 'pawnio'), (Join-Path $stage 'licenses') | Out-Null
Copy-Item (Join-Path $target 'release\curve-bench-app.exe') (Join-Path $stage 'Curve Bench.exe')
Copy-Item (Join-Path $target 'release\benchd.exe') $stage
# pawnio\ mirrors packaging\pawnio-modules (source zip included), so `sha256sum -c SHA256SUMS` works there
Copy-Item (Join-Path $mods '*') (Join-Path $stage 'pawnio')
if (-not $NoPlugin) {
  New-Item -ItemType Directory -Force (Join-Path $stage 'cb-bridge') | Out-Null
  Copy-Item (Join-Path $root 'bridge\bin\*') (Join-Path $stage 'cb-bridge') -Recurse -Exclude 'real-check', '*.pdb'
}
Copy-Item (Join-Path $root 'layouts\*.json') (Join-Path $stage 'layouts')
Copy-Item (Join-Path $PSScriptRoot 'start-helper.cmd') $stage
foreach ($f in 'LICENSE', 'README.md', 'THIRD_PARTY.md') { Copy-Item (Join-Path $root $f) $stage }
Copy-Item (Join-Path $root 'app\licenses\*') (Join-Path $stage 'licenses')

# 2. No owner data in anything shipped.
$words = @($env:USERNAME, $env:COMPUTERNAME, $env:USERPROFILE) + @(($env:CB_RELEASE_SCAN_WORDS -split ';')) |
  Where-Object { $_ -and $_.Length -ge 4 } | ForEach-Object { $_.ToLowerInvariant() } | Select-Object -Unique
$hits = foreach ($f in Get-ChildItem -LiteralPath $stage -Recurse -File) {
  $bytes = [IO.File]::ReadAllBytes($f.FullName)
  $ascii = [Text.Encoding]::GetEncoding(28591).GetString($bytes).ToLowerInvariant()
  $utf16 = [Text.Encoding]::Unicode.GetString($bytes).ToLowerInvariant()
  foreach ($w in $words) {
    if ($ascii.Contains($w) -or $utf16.Contains($w)) { '{0}: "{1}"' -f $f.FullName.Substring($stage.Length + 1), $w }
  }
}
$allow = @(($env:CB_RELEASE_SCAN_ALLOW -split ';') | Where-Object { $_ } | ForEach-Object { $_.ToLowerInvariant() })
$hits = @($hits | Where-Object { $allow -notcontains ($_ -replace ': "', ':' -replace '"$', '').ToLowerInvariant() })
if ($hits) { $hits | ForEach-Object { Write-Host "  owner data: $_" }; throw "owner data found in $($hits.Count) place(s); nothing was zipped" }
"scanned for $($words.Count) owner words: clean"

$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Entries are added one by one with '/' separators: Compress-Archive and ZipFile.CreateFromDirectory in Windows
# PowerShell 5.1 write '\' into entry names, which unzip tools on other systems turn into odd file names.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$za = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
try {
  foreach ($f in Get-ChildItem -LiteralPath $stage -Recurse -File) {
    $entry = $name + '/' + $f.FullName.Substring($stage.Length + 1).Replace([IO.Path]::DirectorySeparatorChar, '/')
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($za, $f.FullName, $entry, [IO.Compression.CompressionLevel]::Optimal)
  }
} finally { $za.Dispose() }
$h = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
# LF, not CRLF: `sha256sum -c` on Linux reads a trailing CR as part of the file name.
[IO.File]::WriteAllText("$zip.sha256", "$h  $name.zip`n", [Text.Encoding]::ASCII)
"built $zip"
"sha256 $h"
