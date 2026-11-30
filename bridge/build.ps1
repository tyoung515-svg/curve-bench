<#
.SYNOPSIS
  Builds bridge\bin\cb-bridge.exe with the in-box .NET Framework C# compiler. No SDK, no NuGet, no installs.

.DESCRIPTION
  csc.exe from C:\Windows\Microsoft.NET\Framework64\v4.0.30319 (C# 5, targets .NET Framework 4.x; Windows 11
  ships 4.8). The source is written to /langversion:5 so a newer compiler (Visual Studio Build Tools) would also work,
  but this script only uses the in-box one. Output goes to bridge\bin (git-ignored): the exe, its config, every
  vendored DLL from bridge\lib, and the licence files.

  Works in Windows PowerShell 5.1 and PowerShell 7.   Usage:  .\build.ps1 [-Clean]
#>
param([switch]$Clean)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$csc  = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { throw "In-box compiler not found: $csc" }

$bin = Join-Path $root 'bin'
if ($Clean -and (Test-Path $bin)) { Remove-Item $bin -Recurse -Force }
New-Item -ItemType Directory -Force $bin | Out-Null

$zs  = Join-Path $root 'lib\zenstates\ZenStates-Core.dll'
$lhm = Join-Path $root 'lib\lhm\LibreHardwareMonitorLib.dll'
foreach ($f in @($zs, $lhm)) { if (-not (Test-Path $f)) { throw "Vendored library missing: $f" } }

$sources = @(Get-ChildItem (Join-Path $root 'src') -Filter '*.cs' | Sort-Object Name | ForEach-Object { $_.FullName })
$refs = @('System.dll', 'System.Core.dll', 'System.Web.Extensions.dll', $zs, $lhm)

$cscArgs = @(
    '/nologo', '/target:exe', '/platform:x64', '/optimize+', $(if ($env:CB_RELEASE_NO_PDB) { '/debug-' } else { '/debug:pdbonly' }), '/langversion:5',
    '/warn:4', "/out:$(Join-Path $bin 'cb-bridge.exe')"
)
foreach ($r in $refs) { $cscArgs += "/reference:$r" }
$cscArgs += $sources

Write-Host "csc: $csc"
Write-Host ("sources: " + ($sources | ForEach-Object { Split-Path $_ -Leaf }) -join ' ')
& $csc @cscArgs
if ($LASTEXITCODE -ne 0) { throw "csc failed with exit code $LASTEXITCODE" }

# Runtime files next to the exe: the assembly loader looks in the application directory.
Get-ChildItem (Join-Path $root 'lib') -Recurse -Filter '*.dll' | ForEach-Object { Copy-Item $_.FullName $bin -Force }
$lic = Join-Path $bin 'licenses'
New-Item -ItemType Directory -Force $lic | Out-Null
Copy-Item (Join-Path $root 'lib\zenstates\LICENSE') (Join-Path $lic 'ZenStates-Core-GPL-3.0.txt') -Force
Get-ChildItem (Join-Path $root 'lib\lhm') -Filter 'LICENSE*' | ForEach-Object { Copy-Item $_.FullName $lic -Force }
Copy-Item (Join-Path $root 'THIRD_PARTY.md') $lic -Force

# Board profiles (data, not code): the bridge picks the one whose "match" fits the board model and reads it at start-up.
$boardsOut = Join-Path $bin 'boards'
New-Item -ItemType Directory -Force $boardsOut | Out-Null
Copy-Item (Join-Path $root 'boards\*.json') $boardsOut -Force

@'
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <startup>
    <supportedRuntime version="v4.0" sku=".NETFramework,Version=v4.8" />
  </startup>
</configuration>
'@ | Set-Content -Path (Join-Path $bin 'cb-bridge.exe.config') -Encoding UTF8

Write-Host "built: $(Join-Path $bin 'cb-bridge.exe')"
