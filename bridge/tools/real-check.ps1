<#
.SYNOPSIS
  Real-hardware check for cb-bridge. READ ONLY, but it does touch hardware: run it elevated,
  on the PC, with the PawnIO driver installed. The automated tests do not run this (see bridge\REAL-CHECK.md).

.DESCRIPTION
  Starts bin\cb-bridge.exe in real mode, sends hello, probe, co_read, pbo_read, shaper_read, sensors (twice),
  quit, saves every request/response line and the bridge log, and compares the answers with what this PC
  (Ryzen 9 9950X, SMU 98.82.0, profile C9) is expected to give (fixtures\json\live_tune.json, system_info.json).

  A mismatch in CO / scalar / sensor coverage is reported as WARN (the PC may have been re-tuned since the
  fixtures were written); a protocol or safety violation is FAIL. Exit code 0 = no FAIL.

  -Fake   dry run of this script itself against --fake (no hardware, no elevation needed).
  -PmLimits   also pass --pm-limits (experimental PPT/TDC/EDC/THM read from the PM table header).
  -Overrides  path of a sensor-overrides.json to pass with --overrides.
  -OutDir     where to write the .jsonl and .log files (default: bridge\bin\real-check).
#>
param(
    [switch]$Fake,
    [switch]$PmLimits,
    [string]$Overrides,
    [string]$OutDir,
    [string]$FixturesDir
)

$ErrorActionPreference = 'Stop'
$bridgeDir = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $bridgeDir 'bin\cb-bridge.exe'
if (-not (Test-Path $exe)) { throw "Build first: $bridgeDir\build.ps1" }
if (-not $FixturesDir) { $FixturesDir = (Resolve-Path (Join-Path $bridgeDir '..\fixtures\json')).Path }
if (-not $OutDir) { $OutDir = Join-Path $bridgeDir 'bin\real-check' }
New-Item -ItemType Directory -Force $OutDir | Out-Null

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $Fake -and -not $isAdmin) {
    Write-Host "This check talks to the SMU and the PawnIO driver and must run elevated." -ForegroundColor Yellow
    Write-Host "Open an elevated PowerShell and run:  & '$PSCommandPath'" -ForegroundColor Yellow
    exit 2
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$jsonl = Join-Path $OutDir "real-check-$stamp.jsonl"
$logf = Join-Path $OutDir "real-check-$stamp.stderr.log"

$live = Get-Content (Join-Path $FixturesDir 'live_tune.json') -Raw | ConvertFrom-Json
$sysinfo = Get-Content (Join-Path $FixturesDir 'system_info.json') -Raw | ConvertFrom-Json
$snap = Get-Content (Join-Path $FixturesDir 'snapshot.json') -Raw | ConvertFrom-Json

$results = New-Object System.Collections.ArrayList
function Note([string]$level, [string]$what) {
    [void]$results.Add(@{ Level = $level; What = $what })
    $color = switch ($level) { 'PASS' { 'Green' } 'WARN' { 'Yellow' } 'FAIL' { 'Red' } default { 'Gray' } }
    Write-Host ("  {0,-5} {1}" -f $level, $what) -ForegroundColor $color
}
function Same($a, $b) { return ($null -ne $a) -and ($null -ne $b) -and ([math]::Abs([double]$a - [double]$b) -lt 1e-6) }
function Has($obj, [string]$name) { return ($null -ne $obj) -and ($obj.PSObject.Properties.Name -contains $name) }

# ---- start the bridge
$argList = @()
if ($Fake) { $argList += @('--fake', '--fixtures', ('"' + $FixturesDir + '"')) }
if ($PmLimits) { $argList += '--pm-limits' }
if ($Overrides) { $argList += @('--overrides', ('"' + $Overrides + '"')) }

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $exe
$psi.Arguments = ($argList -join ' ')
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.CreateNoWindow = $true
$psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
Write-Host "starting: $exe $($psi.Arguments)"
$p = [System.Diagnostics.Process]::Start($psi)
$errTask = $p.StandardError.ReadToEndAsync()
$script:log = New-Object System.Collections.ArrayList

function Rpc([string]$cmd, [int]$timeoutMs = 60000) {
    $id = $script:log.Count + 1
    $req = '{"id":' + $id + ',"cmd":"' + $cmd + '","args":{}}'
    $bytes = $utf8.GetBytes($req + "`n")
    $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $p.StandardInput.BaseStream.Flush()
    $t = $p.StandardOutput.ReadLineAsync()
    if (-not $t.Wait($timeoutMs)) { throw "timeout waiting for the answer to '$cmd'" }
    if ($null -eq $t.Result) { throw "bridge closed stdout while answering '$cmd'" }
    [void]$script:log.Add(@{ Req = $req; Resp = $t.Result })
    $o = $t.Result | ConvertFrom-Json
    if ($o.id -ne $id) { Note 'FAIL' "response id $($o.id) does not match request id $id for '$cmd'" }
    return $o
}

try {
    # real-mode start-up (driver + SMU + LHM) can take several seconds; hello is the first thing benchd sends too
    $hello = Rpc 'hello' 120000
    $probe = Rpc 'probe'
    $co = Rpc 'co_read'
    $pbo = Rpc 'pbo_read'
    $shaper = Rpc 'shaper_read'
    $stat = Rpc 'status'
    $s1 = Rpc 'sensors'
    Start-Sleep -Seconds 2
    $s2 = Rpc 'sensors'
    $bad = Rpc 'set_co'
    $quit = Rpc 'quit'
}
finally {
    if (-not $p.HasExited) { if (-not $p.WaitForExit(5000)) { $p.Kill() } }
}
$err = $errTask.Result
[System.IO.File]::WriteAllText($jsonl, (($script:log | ForEach-Object { $_.Req; $_.Resp }) -join "`n") + "`n", $utf8)
[System.IO.File]::WriteAllText($logf, $err, $utf8)

Write-Host "`n=== hello"
if ($hello.ok -ne $true) { Note 'FAIL' "hello failed: $($hello.error)" }
else {
    $h = $hello.result
    Write-Host ("  bridge {0}, ZenStates-Core {1}, LibreHardwareMonitorLib {2}, pawnio={3}" -f $h.bridge_version, $h.zenstates_version, $h.lhm_version, $h.pawnio)
    Write-Host ("  cpu '{0}', codename {1}, cores {2}, ccds {3}, SMU {4}" -f $h.cpu_name, $h.codename, $h.cores, $h.ccds, $h.smu_version)
    if ($h.pawnio -eq 'ok') { Note 'PASS' 'PawnIO driver and ZenStates-Core came up (pawnio=ok)' } else { Note 'FAIL' "pawnio=$($h.pawnio): see the log below / .stderr.log" }
    if ($h.cpu_name -like '*9950X*') { Note 'PASS' 'cpu_name is the 9950X' } else { Note 'WARN' "cpu_name is '$($h.cpu_name)', expected a 9950X" }
    if ($h.codename -eq $sysinfo.cpu.codename -and $h.cores -eq $sysinfo.cpu.cores -and $h.ccds -eq $sysinfo.cpu.ccds) { Note 'PASS' 'codename / cores / ccds = GraniteRidge / 16 / 2' } else { Note 'WARN' 'codename / cores / ccds differ from system_info.json' }
    if ($h.smu_version -eq $sysinfo.smu_version) { Note 'PASS' "SMU version $($h.smu_version)" } else { Note 'WARN' "SMU version '$($h.smu_version)', fixture says '$($sysinfo.smu_version)'" }
}

Write-Host "`n=== probe"
if ($probe.ok -ne $true) { Note 'FAIL' "probe failed: $($probe.error)" }
else {
    $r = $probe.result
    Write-Host ("  co_read={0} pbo_read={1} shaper_read={2}" -f $r.co_read, $r.pbo_read, $r.shaper_read)
    $r.statuses.PSObject.Properties | ForEach-Object { Write-Host ("    {0} = {1}" -f $_.Name, $_.Value) }
    $consistent = ($r.co_read -eq ($r.statuses.GetDldoPsmMargin -eq 'OK')) -and ($r.pbo_read -eq ($r.statuses.GetPBOScalar -eq 'OK')) -and ($r.shaper_read -eq ($r.statuses.GetAllCurveShaperMargins -eq 'OK'))
    if ($consistent) { Note 'PASS' 'every capability is true exactly when its SMU status is OK' } else { Note 'FAIL' 'capability flags disagree with the SMU statuses' }
    if ($r.co_read -eq $true) { Note 'PASS' 'co_read capability true' } else { Note 'FAIL' "co_read capability false (status $($r.statuses.GetDldoPsmMargin))" }
    if ($r.shaper_read -eq $false -and $r.statuses.GetAllCurveShaperMargins -eq 'UNKNOWN_CMD') { Note 'PASS' 'shaper_read false, GetAllCurveShaperMargins = UNKNOWN_CMD (expected on SMU 98.82.0)' }
    else { Note 'WARN' "GetAllCurveShaperMargins = $($r.statuses.GetAllCurveShaperMargins), shaper_read=$($r.shaper_read); expected UNKNOWN_CMD / false on SMU 98.82.0" }
    if ($r.pbo_read -eq $true) { Note 'PASS' 'pbo_read capability true (PBO scalar answers OK)' } else { Note 'WARN' "pbo_read capability false (GetPBOScalar = $($r.statuses.GetPBOScalar))" }
}

Write-Host "`n=== co_read"
if ($co.ok -ne $true) { Note 'FAIL' "co_read failed: $($co.error) (status $($co.status))" }
else {
    $v = @($co.result.co)
    Write-Host ("  {0}" -f ($v -join ','))
    if ($v.Count -eq 16) { Note 'PASS' '16 Curve Optimizer values' } else { Note 'FAIL' "$($v.Count) values, expected 16" }
    $same = ($v.Count -eq $live.co.Count)
    for ($i = 0; $same -and $i -lt $v.Count; $i++) { if ($v[$i] -ne $live.co[$i]) { $same = $false } }
    if ($same) { Note 'PASS' 'equals the C9 values in live_tune.json (-26,-26,-26,-26,-25,-25,-25,-25,-21,-22,-22,-21,-24,-24,-21,-21)' }
    else { Note 'WARN' 'differs from live_tune.json: wrong core order/mapping, or the PC is not on profile C9 right now. Compare with ryzen-smu-cli --get-offsets-terse before trusting either.' }
}

Write-Host "`n=== pbo_read"
if ($pbo.ok -ne $true) { Note 'WARN' "pbo_read failed: $($pbo.error) (status $($pbo.status))" }
else {
    $b = $pbo.result
    Write-Host ("  ppt_w={0} tdc_a={1} edc_a={2} scalar={3} tctl_max_c={4} boost_override_mhz={5}" -f $b.ppt_w, $b.tdc_a, $b.edc_a, $b.scalar, $b.tctl_max_c, $b.boost_override_mhz)
    if (Same $b.scalar $live.pbo.scalar) { Note 'PASS' "scalar $($b.scalar) equals live_tune.json" } else { Note 'WARN' "scalar is '$($b.scalar)', live_tune.json says $($live.pbo.scalar)" }
    if ($Fake) { Note 'INFO' 'fake mode answers every Pbo field from the fixture; the null checks below only apply to real mode' }
    elseif ($PmLimits) {
        foreach ($k in 'ppt_w', 'tdc_a', 'edc_a', 'tctl_max_c') {
            if (Same $b.$k $live.pbo.$k) { Note 'PASS' "--pm-limits: $k = $($b.$k) matches the BIOS/C9 value" } else { Note 'WARN' "--pm-limits: $k = '$($b.$k)', C9 value is $($live.pbo.$k): PM-table header layout NOT confirmed, leave the flag off" }
        }
    }
    elseif ($null -eq $b.ppt_w -and $null -eq $b.tdc_a -and $null -eq $b.edc_a -and $null -eq $b.tctl_max_c) { Note 'PASS' 'ppt/tdc/edc/tctl_max are null without --pm-limits (no verified live source)' }
    else { Note 'FAIL' 'ppt/tdc/edc/tctl_max should be null without --pm-limits' }
    if ($Fake) { }
    elseif ($null -eq $b.boost_override_mhz) { Note 'PASS' 'boost_override_mhz is null (not readable from the SMU)' } else { Note 'FAIL' 'boost_override_mhz must be null' }
}

Write-Host "`n=== shaper_read"
if ($shaper.ok -eq $false -and $shaper.status -eq 'UNKNOWN_CMD' -and -not (Has $shaper 'result')) { Note 'PASS' "error as expected: $($shaper.error)" }
elseif ($shaper.ok -eq $true) { Note 'WARN' 'SMU answered a Curve Shaper grid. This firmware was expected to answer UNKNOWN_CMD. Compare with the BIOS values before using it (decode is unverified).'; Write-Host ("  " + ($shaper.result | ConvertTo-Json -Depth 6 -Compress)) }
else { Note 'WARN' "shaper_read failed with status '$($shaper.status)': $($shaper.error)" }

Write-Host "`n=== status (what the title-bar lamps show)"
if ($stat.ok -ne $true) { Note 'FAIL' "status failed: $($stat.error)" }
else {
    $hwst = $stat.result.hwinfo
    Write-Host ("  pawnio={0} hwinfo={1} poll_age_s={2} running={3} was_ok={4} reason={5}" -f $stat.result.pawnio, $hwst.state, $hwst.poll_age_s, $hwst.running, $hwst.was_ok, $hwst.reason)
    if ($stat.result.pawnio -eq $hello.result.pawnio) { Note 'PASS' 'status.pawnio is the same as hello.pawnio' } else { Note 'FAIL' "status.pawnio $($stat.result.pawnio) vs hello.pawnio $($hello.result.pawnio)" }
    if (-not $Fake) {
        $vidNow = @($s1.result.readings | Where-Object { $_.id -eq 'cpu.vid' }).Count -gt 0
        if (($hwst.state -eq 'ok') -eq $vidNow) { Note 'PASS' "status.hwinfo.state is '$($hwst.state)' and cpu.vid is $(if ($vidNow) { 'present' } else { 'absent' }): the lamp and the sensors agree" }
        else { Note 'WARN' "status.hwinfo.state '$($hwst.state)' but cpu.vid present = $vidNow (a poll may have fallen between the two calls)" }
    }
}

Write-Host "`n=== sensors"
if ($s1.ok -ne $true) { Note 'FAIL' "sensors failed: $($s1.error)" }
else {
    $ids = @($s1.result.readings | ForEach-Object { $_.id })
    Write-Host "  $($ids.Count) readings"
    $idRe = '^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|usage_min|clock|eff_clock|vid|power)|mem\.dimm\.[A-Z]\d\.temp|mem\.ram\.(used|total)|gpu\.\d+\.(temp|hotspot|power|usage|vram\.used|vram\.total|core_clock|mem_clock|vcore|mem_temp)|gpu\.\d+\.fan\.\d+\.rpm|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.(temp|read_total|write_total))$'
    $notInTable = @($ids | Where-Object { $_ -notmatch $idRe })
    if ($notInTable.Count -eq 0) { Note 'PASS' 'all ids are in the CONTRACTS.md table' } else { Note 'FAIL' "ids not in the table: $($notInTable -join ', ')" }
    # 0.2: device on every cpu/gpu/drive reading, integrated only on iGPU readings (the fixture snapshot predates both)
    $noDevice = @($s1.result.readings | Where-Object { $_.id -match '^(cpu|gpu|drive)\.' -and -not (Has $_ 'device') })
    if ($Fake) { }
    elseif ($noDevice.Count -eq 0) { Note 'PASS' 'every cpu.* / gpu.* / drive.* reading carries device' } else { Note 'WARN' "readings without device: $(($noDevice | ForEach-Object { $_.id }) -join ', ')" }
    $integ = @($s1.result.readings | Where-Object { Has $_ 'integrated' })
    if (-not $Fake) { Write-Host ("  integrated:true on " + $integ.Count + " reading(s) of: " + ((@($integ | ForEach-Object { $_.device }) | Select-Object -Unique) -join ', ') + " (should be the iGPU only)") }
    if (-not $Fake) {
        $new = @($ids | Where-Object { $_ -match '^(cpu\.core\.\d+\.power|gpu\.\d+\.(core_clock|mem_clock|vcore|mem_temp|fan\.\d+\.rpm)|drive\.\d+\.(read_total|write_total))$' })
        Write-Host "  0.2 detail ids present: $($new.Count)"
    }
    if (@($ids | Select-Object -Unique).Count -eq $ids.Count) { Note 'PASS' 'ids unique' } else { Note 'FAIL' 'duplicate ids' }
    if ($hello.ok -eq $true -and $hello.result.cores) {
        $nCores = [int]$hello.result.cores
        $tooHigh = @($ids | Where-Object { $_ -match '^cpu\.core\.(\d+)\.' -and [int]$Matches[1] -ge $nCores })
        if ($tooHigh.Count -eq 0) { Note 'PASS' "no cpu.core.<n>.* with n >= $nCores cores" } else { Note 'FAIL' "per-core ids beyond the $nCores cores: $($tooHigh -join ', ')" }
        $usageIds = @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.usage$' })
        if ($usageIds.Count -eq $nCores) { Note 'PASS' "per-core usage for all $nCores physical cores" } else { Note 'WARN' "per-core usage for $($usageIds.Count) cores, expected $nCores (see the bridge log for 'per-core usage skipped')" }
        $vidIds = @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.vid$' })
        if ($Fake) { }   # the fixture snapshot is the HWiNFO machine; real mode is what this checks
        elseif ($vidIds.Count -eq $nCores -and $ids -contains 'cpu.vid') { Note 'PASS' "per-core VID for all $nCores cores plus cpu.vid (source: $((@($s1.result.readings | Where-Object { $_.id -eq 'cpu.vid' })[0]).source); 'hwinfo' = HWiNFO shared memory on)" }
        elseif ($vidIds.Count -eq 0 -and -not ($ids -contains 'cpu.vid')) { Note 'PASS' 'no per-core VID and no cpu.vid: HWiNFO shared memory is off, and LHM per-core VID is wrong on Zen 5 so it is left out' }
        else { Note 'WARN' "per-core VID count $($vidIds.Count), cpu.vid present: $($ids -contains 'cpu.vid')" }
        $minIds = @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.usage_min$' })
        if ($minIds.Count -eq $usageIds.Count) { Note 'PASS' "usage_min (less busy thread) for the same $($minIds.Count) cores as usage" } else { Note 'WARN' "usage_min for $($minIds.Count) cores, usage for $($usageIds.Count)" }
    }
    $wantBoard = 'fan.cpu.rpm', 'fan.cpu.duty', 'fan.cha4.rpm', 'fan.cha5.rpm', 'fan.pump.rpm', 'board.mb.temp'
    $haveBoard = @($wantBoard | Where-Object { $ids -contains $_ })
    if ($haveBoard.Count -eq $wantBoard.Count) { Note 'PASS' 'board profile applied: fan.cpu / cha4 / cha5 / pump and board.mb.temp are present' }
    elseif (-not $Fake) { Note 'WARN' ("board profile not (fully) applied, missing: " + (($wantBoard | Where-Object { $ids -notcontains $_ }) -join ', ') + " (check 'board profile' in the bridge log; the board model in the registry must match boards\*.json)") }
    $nonFinite = @($s1.result.readings | Where-Object { $null -eq $_.value })
    if ($nonFinite.Count -eq 0) { Note 'PASS' 'every reading has a number' } else { Note 'FAIL' "readings without a value: $(($nonFinite | ForEach-Object { $_.id }) -join ', ')" }
    $fixtureIds = @($snap.readings | ForEach-Object { $_.id })
    $missing = @($fixtureIds | Where-Object { $ids -notcontains $_ })
    $extra = @($ids | Where-Object { $fixtureIds -notcontains $_ })
    if ($missing.Count -eq 0) { Note 'PASS' 'every id of the fixture snapshot is present' }
    else { Note 'WARN' ("{0} fixture ids absent (expected until the board's Super I/O names are mapped, see SENSOR-MAP.md and --dump-sensors): {1}" -f $missing.Count, ($missing -join ', ')) }
    if ($extra.Count) { Write-Host ("  ids beyond the fixture: " + ($extra -join ', ')) }
    if ($s2.ok -eq $true) {
        $changed = 0
        foreach ($r in $s1.result.readings) { $o = @($s2.result.readings | Where-Object { $_.id -eq $r.id })[0]; if ($o -and $o.value -ne $r.value) { $changed++ } }
        if ($changed -gt 0) { Note 'PASS' "second sample 2 s later: $changed readings changed (values are live, not cached)" } else { Note 'WARN' 'no reading changed between two samples 2 s apart' }
    }
    $s1.result.readings | ForEach-Object { Write-Host ("    {0,-26} {1,12} {2}" -f $_.id, $_.value, $_.unit) }
}

Write-Host "`n=== safety"
if ($bad.ok -eq $false -and $bad.error -eq 'refused') { Note 'PASS' 'set_co is refused by the bridge' } else { Note 'FAIL' "set_co was not refused: $($bad | ConvertTo-Json -Compress)" }
if ($quit.ok -eq $true -and $p.ExitCode -eq 0) { Note 'PASS' 'quit answered and the bridge exited 0' } else { Note 'FAIL' "quit/exit problem (exit code $($p.ExitCode))" }

Write-Host "`n=== bridge log (stderr)"
Write-Host $err

$fails = @($results | Where-Object { $_.Level -eq 'FAIL' }).Count
$warns = @($results | Where-Object { $_.Level -eq 'WARN' }).Count
Write-Host ("`nPASS {0}   WARN {1}   FAIL {2}" -f @($results | Where-Object { $_.Level -eq 'PASS' }).Count, $warns, $fails)
Write-Host "saved: $jsonl"
Write-Host "saved: $logf"
if ($fails -gt 0) { exit 1 }
exit 0
