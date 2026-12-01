<#
.SYNOPSIS
  Hardware-free tests for cb-bridge: protocol conformance in --fake mode, sensor-mapper self test, and a
  static check that the real-hardware code contains no write call.

.DESCRIPTION
  Runs bin\cb-bridge.exe (builds it first if missing). Never starts real mode, never loads a driver,
  needs no elevation. Works in Windows PowerShell 5.1 and PowerShell 7.
  Usage:  .\test.ps1            exit code 0 = all passed
#>
param(
    [string]$Exe,
    [string]$FixturesDir
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $Exe) { $Exe = Join-Path $root 'bin\cb-bridge.exe' }
if (-not $FixturesDir) { $FixturesDir = (Resolve-Path (Join-Path $root '..\fixtures\json')).Path }
if (-not (Test-Path $Exe)) { & (Join-Path $root 'build.ps1') }
$Exe = (Resolve-Path $Exe).Path

$script:pass = 0
$script:fail = 0
$utf8 = New-Object System.Text.UTF8Encoding($false)

function Check([bool]$ok, [string]$what) {
    if ($ok) { $script:pass++; Write-Host "  ok    $what" }
    else { $script:fail++; Write-Host "  FAIL  $what" -ForegroundColor Red }
}
function Near($a, $b) { return ($null -ne $a) -and ($null -ne $b) -and ([math]::Abs([double]$a - [double]$b) -lt 0.001) }
function Same($a, $b) { return ([math]::Abs([double]$a - [double]$b) -lt 1e-9) }
function Has($obj, [string]$name) { return ($null -ne $obj) -and ($obj.PSObject.Properties.Name -contains $name) }

function Quote([string]$s) { if ($s -match '[\s"]') { return '"' + $s.Replace('"', '\"') + '"' } else { return $s } }

function Start-Bridge([string]$exe, [string[]]$argList, [hashtable]$envVars = @{}) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    foreach ($k in $envVars.Keys) { $psi.EnvironmentVariables[$k] = [string]$envVars[$k] }
    $psi.FileName = $exe
    $psi.Arguments = (($argList | ForEach-Object { Quote $_ }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $p = [System.Diagnostics.Process]::Start($psi)
    return @{ Proc = $p; Err = $p.StandardError.ReadToEndAsync() }
}
function Send-Line($b, [string]$line) {
    $bytes = $utf8.GetBytes($line + "`n")
    $b.Proc.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $b.Proc.StandardInput.BaseStream.Flush()
}
function Read-Line($b, [int]$timeoutMs = 15000) {
    $t = $b.Proc.StandardOutput.ReadLineAsync()
    if (-not $t.Wait($timeoutMs)) { throw "timeout waiting for a response line" }
    return $t.Result
}
# Send a raw line, read exactly one response line, parse it.
function Rpc($b, [string]$line) {
    Send-Line $b $line
    $resp = Read-Line $b
    if ($null -eq $resp) { throw "bridge closed stdout" }
    return @{ Raw = $resp; Obj = ($resp | ConvertFrom-Json) }
}
function Cmd($b, $id, [string]$cmd) {
    $idJson = if ($id -is [string]) { '"' + $id + '"' } else { "$id" }
    return Rpc $b ('{"id":' + $idJson + ',"cmd":"' + $cmd + '","args":{}}')
}

Write-Host "exe:      $Exe"
Write-Host "fixtures: $FixturesDir"

$sysinfo = Get-Content (Join-Path $FixturesDir 'system_info.json') -Raw | ConvertFrom-Json
$snap    = Get-Content (Join-Path $FixturesDir 'snapshot.json') -Raw | ConvertFrom-Json
$live    = Get-Content (Join-Path $FixturesDir 'live_tune.json') -Raw | ConvertFrom-Json

# ---------------------------------------------------------------------------------------------
Write-Host "`n[1] protocol, --fake"
$b = Start-Bridge $Exe @('--fake', '--fixtures', $FixturesDir)
try {
    $r = Cmd $b 1 'hello'
    Check ($r.Obj.id -eq 1 -and $r.Obj.ok -eq $true) 'hello: ok, id echoed (int)'
    $h = $r.Obj.result
    $need = 'bridge_version', 'zenstates_version', 'lhm_version', 'pawnio', 'smu_version', 'codename', 'cpu_name', 'cores', 'ccds'
    $missing = @($need | Where-Object { -not (Has $h $_) })
    Check ($missing.Count -eq 0) ('hello has all 9 contract fields' + $(if ($missing.Count) { " (missing: $($missing -join ', '))" } else { '' }))
    Check (@('ok', 'missing', 'error') -contains $h.pawnio) 'hello.pawnio is ok|missing|error'
    Check ($h.cpu_name -eq $sysinfo.cpu.name -and $h.codename -eq $sysinfo.cpu.codename -and $h.cores -eq 16 -and $h.ccds -eq 2 -and $h.smu_version -eq '98.82.0') 'hello matches system_info.json (9950X, GraniteRidge, 16 cores, 2 CCDs, SMU 98.82.0)'
    Check ($h.bridge_version -match '\+fake$') 'fake mode says so in bridge_version'

    $r = Cmd $b 'p-1' 'probe'
    Check ($r.Obj.id -eq 'p-1' -and $r.Obj.ok -eq $true) 'probe: ok, id echoed (string)'
    $p = $r.Obj.result
    Check ((Has $p 'co_read') -and (Has $p 'pbo_read') -and (Has $p 'shaper_read') -and (Has $p 'statuses')) 'probe has co_read, pbo_read, shaper_read, statuses'
    Check (($p.co_read -is [bool]) -and ($p.pbo_read -is [bool]) -and ($p.shaper_read -is [bool])) 'probe capabilities are JSON booleans'
    Check ($p.co_read -eq $sysinfo.caps.co_read -and $p.pbo_read -eq $sysinfo.caps.pbo_read -and $p.shaper_read -eq $sysinfo.caps.shaper_read) 'probe capabilities match system_info.json caps'
    Check ($p.statuses.GetAllCurveShaperMargins -eq 'UNKNOWN_CMD' -and $p.shaper_read -eq $false) 'Shaper: UNKNOWN_CMD and shaper_read=false'
    Check (($p.co_read -eq ($p.statuses.GetDldoPsmMargin -eq 'OK')) -and ($p.pbo_read -eq ($p.statuses.GetPBOScalar -eq 'OK')) -and ($p.shaper_read -eq ($p.statuses.GetAllCurveShaperMargins -eq 'OK'))) 'a capability is true exactly when its status is OK'

    $r = Cmd $b 3 'sensors'
    Check ($r.Obj.ok -eq $true -and (Has $r.Obj.result 'readings')) 'sensors: ok with readings[]'
    $rd = @($r.Obj.result.readings)
    $fx = @($snap.readings)
    Check ($rd.Count -eq $fx.Count -and $rd.Count -gt 0) "sensors: $($rd.Count) readings = snapshot.json count $($fx.Count)"
    $mism = 0
    for ($i = 0; $i -lt $fx.Count; $i++) {
        $a = $rd[$i]; $e = $fx[$i]
        if ($a.id -ne $e.id -or $a.unit -ne $e.unit -or $a.label -ne $e.label -or $a.group -ne $e.group -or -not (Same $a.value $e.value)) { $mism++ }
        if ((Has $e 'core') -ne (Has $a 'core')) { $mism++ } elseif ((Has $e 'core') -and $a.core -ne $e.core) { $mism++ }
    }
    Check ($mism -eq 0) 'sensors: every reading equals snapshot.json (id, label, group, unit, value, core)'
    # (the fixture also carries benchd's disk.<n>.* ids, which the real bridge never sends)
    $idRe = '^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|usage_min|clock|eff_clock|vid|power)|mem\.dimm\.[A-Z]\d\.temp|mem\.ram\.(used|total)|gpu\.\d+\.(temp|hotspot|power|usage|vram\.used|vram\.total|core_clock|mem_clock|vcore|mem_temp)|gpu\.\d+\.fan\.\d+\.rpm|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.(temp|read_total|write_total)|disk\.\d+\.(read_rate|write_rate|busy))$'
    $badIds = @($rd | Where-Object { $_.id -notmatch $idRe })
    Check ($badIds.Count -eq 0) 'sensors: all ids are in the CONTRACTS.md id table'
    Check ((@($rd | Select-Object -ExpandProperty id -Unique)).Count -eq $rd.Count) 'sensors: ids are unique'
    $unitOk = $true
    foreach ($x in $rd) {
        $want = switch -Regex ($x.id) {
            '\.(temp|mem_temp|tctl|hotspot)$|^cpu\.tctl$' { 'C' }
            '^cpu\.package_power$|\.power$' { 'W' }
            '\.(usage|usage_min|duty|busy)$' { '%' }
            '\.(read|write)_rate$' { 'B/s' }
            '\.(clock|eff_clock|core_clock|mem_clock)$' { 'MHz' }
            '^cpu\.v|\.vid$|\.vcore$' { 'V' }
            '^mem\.ram\.|\.vram\.|_total$' { 'bytes' }
            '\.rpm$' { 'rpm' }
            default { $null }
        }
        if ($want -ne $x.unit) { $unitOk = $false; Write-Host "        unit mismatch: $($x.id) is '$($x.unit)', table says '$want'" }
    }
    Check $unitOk 'sensors: units follow the id table'
    Check (-not ($r.Raw -match 'NaN|Infinity')) 'sensors: no NaN or Infinity text on the wire'

    $r = Cmd $b 4 'co_read'
    $co = @($r.Obj.result.co)
    $same = ($co.Count -eq $live.co.Count)
    for ($i = 0; $same -and $i -lt $co.Count; $i++) { if ($co[$i] -ne $live.co[$i]) { $same = $false } }
    Check ($r.Obj.ok -eq $true -and $co.Count -eq 16 -and $same) 'co_read: 16 values equal live_tune.json'
    Check ($co[0] -eq -26 -and $co[8] -eq -21 -and $co[15] -eq -21) 'co_read: golden values -26 ... -21'

    $r = Cmd $b 5 'pbo_read'
    $pb = $r.Obj.result
    $pboOk = $r.Obj.ok -eq $true
    foreach ($k in 'ppt_w', 'tdc_a', 'edc_a', 'scalar', 'tctl_max_c', 'boost_override_mhz') {
        if (-not (Has $pb $k)) { $pboOk = $false } elseif ($null -ne $live.pbo.$k -and -not (Same $pb.$k $live.pbo.$k)) { $pboOk = $false }
    }
    Check $pboOk 'pbo_read: all 6 Pbo fields present and equal live_tune.json'

    $r = Cmd $b 6 'shaper_read'
    Check ($r.Obj.ok -eq $false -and $r.Obj.status -eq 'UNKNOWN_CMD' -and $r.Obj.error -match '^Unsupported' -and -not (Has $r.Obj 'result')) 'shaper_read: error with status UNKNOWN_CMD, no result (zeros never reported)'

    # status: PawnIO + HWiNFO's shared memory, for the status lamps (no hardware access)
    $r = Cmd $b 61 'status'
    $stt = $r.Obj.result
    Check ($r.Obj.ok -eq $true -and $r.Obj.id -eq 61 -and (Has $stt 'pawnio') -and (Has $stt 'pawnio_detail') -and (Has $stt 'hwinfo')) 'status: ok, id echoed, has pawnio, pawnio_detail and hwinfo'
    Check (@('ok', 'missing', 'error') -contains $stt.pawnio -and $stt.pawnio -eq $h.pawnio) 'status: pawnio is ok|missing|error and the same string as hello.pawnio'
    $hwst = $stt.hwinfo
    Check ((Has $hwst 'state') -and (Has $hwst 'poll_age_s') -and (Has $hwst 'running') -and (Has $hwst 'was_ok') -and (Has $hwst 'reason') -and (@('ok', 'stale', 'off') -contains $hwst.state)) 'status: hwinfo has state (ok|stale|off), poll_age_s, running, was_ok and reason'
    Check ($hwst.state -eq 'ok' -and $null -eq $hwst.running -and $hwst.was_ok -eq $true -and $null -eq $hwst.reason) 'status: the fixture machine shares HWiNFO: ok, process not looked up (running null), was_ok, no reason'
    $fx = Get-Content (Join-Path $FixturesDir 'bridge_status.json') -Raw | ConvertFrom-Json
    Check ($stt.pawnio -eq $fx.pawnio -and $hwst.state -eq $fx.hwinfo.state) 'status: the fake answers from fixtures/json/bridge_status.json'

    # refusals: every write-ish name, near misses and wrong shapes
    $refused = 0; $total = 0
    foreach ($c in 'set_co', 'set_pbo', 'set_shaper', 'write', 'write_msr', 'smu_write', 'tune.set_co', 'fans.set_pwm', 'Hello', 'hello ', 'HELLO', 'co_write', 'reboot', '') {
        $total++
        $rr = Rpc $b ('{"id":900,"cmd":"' + $c + '","args":{"co":[0,0]}}')
        if ($rr.Obj.ok -eq $false -and $rr.Obj.error -eq 'refused' -and $rr.Obj.id -eq 900) { $refused++ } else { Write-Host "        not refused: '$c' -> $($rr.Raw)" }
    }
    Check ($refused -eq $total) "refusal: $total non-allowlisted commands all answered ok=false error=refused"
    $rr = Rpc $b '{"id":901}'
    Check ($rr.Obj.ok -eq $false -and $rr.Obj.error -eq 'refused') 'refusal: request without cmd'
    $rr = Rpc $b '{"id":902,"cmd":42}'
    Check ($rr.Obj.ok -eq $false -and $rr.Obj.error -eq 'refused') 'refusal: cmd is not a string'
    $rr = Rpc $b '{"cmd":"hello"}'
    Check ($rr.Obj.ok -eq $true -and $null -eq $rr.Obj.id -and (Has $rr.Obj 'id')) 'request without id gets "id":null'

    # malformed input must not kill the bridge
    $okBad = $true
    foreach ($bad in '{{', '[1,2]', '"just a string"', 'null', '{"id":1,"cmd":') {
        $rr = Rpc $b $bad
        if ($rr.Obj.ok -ne $false -or $rr.Obj.error -notmatch '^bad request') { $okBad = $false; Write-Host "        unexpected answer to '$bad': $($rr.Raw)" }
    }
    Check $okBad 'malformed lines answer ok=false "bad request..." and the bridge keeps running'
    $rr = Cmd $b 7 'hello'
    Check ($rr.Obj.ok -eq $true) 'still answering after the malformed lines'

    # a BOM at the start of a line and blank lines are tolerated
    Send-Line $b ""
    $rr = Rpc $b ([string][char]0xFEFF + '{"id":8,"cmd":"hello"}')
    Check ($rr.Obj.ok -eq $true -and $rr.Obj.id -eq 8) 'blank line ignored, BOM-prefixed request accepted'

    # one request -> exactly one response line; then quit
    $r = Cmd $b 99 'quit'
    Check ($r.Obj.ok -eq $true -and $r.Obj.result.ok -eq $true -and $r.Obj.id -eq 99) 'quit: {"ok":true} result'
    $t = $b.Proc.StandardOutput.ReadLineAsync()
    $eof = $t.Wait(5000) -and ($null -eq $t.Result)
    Check $eof 'stdout carries nothing after the quit response (no stray lines, closed at exit)'
    Check ($b.Proc.WaitForExit(5000) -and $b.Proc.ExitCode -eq 0) 'process exits 0 after quit'
    $errText = $b.Err.Result
    Check (-not ($errText -match '^\s*\{"id"')) 'protocol JSON is not on stderr (stderr is the log only)'
}
finally {
    if (-not $b.Proc.HasExited) { $b.Proc.Kill() }
}

# ---------------------------------------------------------------------------------------------
Write-Host "`n[1b] status in --fake with CB_FAKE_HWINFO / CB_FAKE_PAWNIO (the demo variants)"
foreach ($case in @(@('stale', 'ok', 45), @('off', 'missing', $null))) {
    $b = Start-Bridge $Exe @('--fake', '--fixtures', $FixturesDir) @{ CB_FAKE_HWINFO = $case[0]; CB_FAKE_PAWNIO = $case[1] }
    try {
        $r = Cmd $b 1 'status'
        $s2 = $r.Obj.result
        Check ($r.Obj.ok -eq $true -and $s2.hwinfo.state -eq $case[0] -and $s2.hwinfo.running -eq $true -and $s2.hwinfo.was_ok -eq $true -and -not [string]::IsNullOrEmpty($s2.hwinfo.reason)) ("status: CB_FAKE_HWINFO=$($case[0]) -> hwinfo $($case[0]), process running, was_ok, with a reason")
        Check ($s2.hwinfo.poll_age_s -eq $case[2]) ("status: poll_age_s is $($case[2])")
        Check ($s2.pawnio -eq $case[1] -and ($case[1] -eq 'ok' -or -not [string]::IsNullOrEmpty($s2.pawnio_detail))) ("status: CB_FAKE_PAWNIO=$($case[1]) -> pawnio $($case[1])" + $(if ($case[1] -ne 'ok') { ' with a pawnio_detail' } else { '' }))
        $null = Cmd $b 2 'quit'
    }
    finally { if (-not $b.Proc.HasExited) { $b.Proc.Kill() } }
}

# ---------------------------------------------------------------------------------------------
Write-Host "`n[2] stdin closed -> clean exit"
$b = Start-Bridge $Exe @('--fake', '--fixtures', $FixturesDir)
try {
    $null = Cmd $b 1 'hello'
    $b.Proc.StandardInput.Close()
    Check ($b.Proc.WaitForExit(5000) -and $b.Proc.ExitCode -eq 0) 'EOF on stdin ends the process with exit code 0'
}
finally { if (-not $b.Proc.HasExited) { $b.Proc.Kill() } }

# ---------------------------------------------------------------------------------------------
Write-Host "`n[3] stdout is UTF-8 without BOM, LF line ends (redirected to files)"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('cb-bridge-test-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $inFile = Join-Path $tmp 'in.txt'; $outFile = Join-Path $tmp 'out.txt'; $errFile = Join-Path $tmp 'err.txt'
    [System.IO.File]::WriteAllText($inFile, "{`"id`":1,`"cmd`":`"hello`"}`n{`"id`":2,`"cmd`":`"quit`"}`n", $utf8)
    $sp = Start-Process -FilePath $Exe -ArgumentList @('--fake', '--fixtures', (Quote $FixturesDir)) -RedirectStandardInput $inFile -RedirectStandardOutput $outFile -RedirectStandardError $errFile -NoNewWindow -PassThru -Wait
    $bytes = [System.IO.File]::ReadAllBytes($outFile)
    Check ($sp.ExitCode -eq 0 -and $bytes.Length -gt 0 -and $bytes[0] -eq 0x7B) 'first byte of stdout is "{" (no BOM)'
    Check (-not ($bytes -contains 13)) 'no CR bytes in stdout (LF only)'
    Check ((@([System.Text.Encoding]::UTF8.GetString($bytes) -split "`n" | Where-Object { $_ })).Count -eq 2) 'two requests -> two lines'

    # ---------------------------------------------------------------------------------------------
    Write-Host "`n[4] --fake needs no vendored DLLs (exe copied alone to an empty folder)"
    $solo = Join-Path $tmp 'solo'; New-Item -ItemType Directory -Path $solo | Out-Null
    Copy-Item $Exe $solo; if (Test-Path "$Exe.config") { Copy-Item "$Exe.config" $solo }
    $b = Start-Bridge (Join-Path $solo 'cb-bridge.exe') @('--fake', '--fixtures', $FixturesDir)
    try {
        $r = Cmd $b 1 'sensors'
        Check ($r.Obj.ok -eq $true -and @($r.Obj.result.readings).Count -gt 0) 'fake sensors answer without ZenStates-Core / LibreHardwareMonitorLib next to the exe'
        $r = Cmd $b 2 'quit'
    }
    finally { if (-not $b.Proc.HasExited) { $b.Proc.Kill() } }
}
finally { Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue }

# ---------------------------------------------------------------------------------------------
Write-Host "`n[5] command line"
$sp = Start-Process -FilePath $Exe -ArgumentList @('--fake', '--fixtures', (Quote (Join-Path $env:TEMP 'cb-bridge-no-such-dir'))) -RedirectStandardInput ([System.IO.Path]::GetTempFileName()) -RedirectStandardOutput ([System.IO.Path]::GetTempFileName()) -RedirectStandardError ([System.IO.Path]::GetTempFileName()) -NoNewWindow -PassThru -Wait
Check ($sp.ExitCode -ne 0) '--fake with a missing fixtures folder fails (exit code != 0) instead of answering with made-up data'
$sp = Start-Process -FilePath $Exe -ArgumentList @('--no-such-flag') -RedirectStandardOutput ([System.IO.Path]::GetTempFileName()) -RedirectStandardError ([System.IO.Path]::GetTempFileName()) -NoNewWindow -PassThru -Wait
Check ($sp.ExitCode -eq 2) 'unknown argument -> exit code 2'

Write-Host "`n[6] sensor mapper self test (--selftest-map)"
$out = & $Exe '--selftest-map' 2>$null | Out-String
Check ($LASTEXITCODE -eq 0 -and $out -match 'selftest-map: PASS') ('selftest-map passes: ' + (($out -split "`n" | Where-Object { $_ -match 'selftest-map:' } | Select-Object -First 1)).Trim())
if ($LASTEXITCODE -ne 0) { Write-Host $out }

Write-Host "`n[6a] the real LibreHardwareMonitor dump of the 9950X / ROG STRIX X870-F through the mapper (--map-dump, tests\data\lhm-dump-x870f-9950x.jsonl)"
$dump = Join-Path $root 'tests\data\lhm-dump-x870f-9950x.jsonl'
$boards = Join-Path $root 'boards'
$bytes = [System.IO.File]::ReadAllBytes($dump)
Check ($bytes.Length -gt 1000 -and $bytes[0] -eq 0x7B) 'dump fixture is UTF-8 without BOM'
function Invoke-MapDump([string[]]$extra) {
    $eap = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try { $o = & $Exe '--map-dump' $dump @extra 2>$null | Out-String } finally { $ErrorActionPreference = $eap }
    return ($o | ConvertFrom-Json)
}
function ById($res, [string]$id) { return @($res.readings | Where-Object { $_.id -eq $id })[0] }
$dumpRows = @(Get-Content $dump -Encoding UTF8 | ForEach-Object { $_ | ConvertFrom-Json })
$lp = @($dumpRows | Where-Object { $_.hw_kind -eq 'Cpu' -and $_.type -eq 'Load' -and $_.name -match '^CPU Core #(\d+)$' } | Sort-Object { [int]($_.name -replace '\D', '') })
Check ($lp.Count -eq 32) 'dump has 32 logical-processor load sensors named CPU Core #1..#32 (as LHM 0.9.6 reports them)'

$mapped = Invoke-MapDump @('--boards', $boards, '--board-vendor', 'ASUSTeK COMPUTER INC.', '--board-model', 'ROG STRIX X870-F GAMING WIFI', '--topology', 'pairs:16')
$ids = @($mapped.readings | ForEach-Object { $_.id })
Check ($mapped.raw -eq 308 -and $ids.Count -gt 60) "mapper reads all 308 raw sensors and emits $($ids.Count) readings"
Check ((@($ids | Select-Object -Unique)).Count -eq $ids.Count) 'ids are unique (no more 16 VIDs colliding on cpu.vid)'
$idReD = '^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|usage_min|clock|eff_clock|vid|power)|mem\.dimm\.[A-Z]\d\.temp|mem\.ram\.(used|total)|gpu\.\d+\.(temp|hotspot|power|usage|vram\.used|vram\.total|core_clock|mem_clock|vcore|mem_temp)|gpu\.\d+\.fan\.\d+\.rpm|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.(temp|read_total|write_total))$'
Check (@($ids | Where-Object { $_ -notmatch $idReD }).Count -eq 0) 'every id is in the CONTRACTS.md table (incl. cpu.core.<n>.usage_min and board.mb.temp)'
Check (-not ($mapped | ConvertTo-Json -Depth 5 -Compress).Contains('NaN')) 'no NaN in the output'

# 1. per-core usage: 16 physical cores, the busier of the two threads, never an id >= 16
$usage = @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.usage$' })
Check ($usage.Count -eq 16) "per-core usage: exactly 16 ids (was 32 before: logical processors were mistaken for cores), got $($usage.Count)"
Check (@($ids | Where-Object { $_ -match '^cpu\.core\.(\d+)\.' -and [int]$Matches[1] -ge 16 }).Count -eq 0) 'no cpu.core.<n>.* with n >= 16'
$usageOk = $true
for ($c = 0; $c -lt 16; $c++) {
    $want = [math]::Max([double]$lp[2 * $c].value, [double]$lp[2 * $c + 1].value)
    $got = ById $mapped "cpu.core.$c.usage"
    if ($null -eq $got -or -not (Near $got.value $want) -or $got.core -ne $c) { $usageOk = $false; Write-Host "        core $c usage: want $want, got $($got.value)" }
}
Check $usageOk 'cpu.core.<n>.usage = max(logical processor 2n, 2n+1) for every core (with the pairs:16 table)'
# the same load sensors with a different OS table must give a different answer: the mapper really uses the table
$mappedSplit = Invoke-MapDump @('--boards', $boards, '--board-vendor', 'ASUSTeK COMPUTER INC.', '--board-model', 'ROG STRIX X870-F GAMING WIFI', '--topology', 'split:16')
$splitOk = $true
for ($c = 0; $c -lt 16; $c++) {
    $want = [math]::Max([double]$lp[$c].value, [double]$lp[$c + 16].value)
    $got = ById $mappedSplit "cpu.core.$c.usage"
    if ($null -eq $got -or -not (Near $got.value $want)) { $splitOk = $false }
}
Check $splitOk 'with an OS table that pairs logical processor n with n+16 the usage follows that table (no 2n/2n+1 assumption)'
$mappedNone = Invoke-MapDump @('--boards', $boards, '--board-vendor', 'ASUSTeK COMPUTER INC.', '--board-model', 'ROG STRIX X870-F GAMING WIFI')
Check (@($mappedNone.readings | Where-Object { $_.id -match '^cpu\.core\.\d+\.usage$' }).Count -eq 0) 'without an OS table (and 32 load sensors vs 16 core clocks) no per-core usage is emitted at all'

# 1b. usage_min = the LESS busy of the core's two threads (pairs:16: core n = logical processors 2n and 2n+1)
$minOk = $true
for ($c = 0; $c -lt 16; $c++) {
    $want = [math]::Min([double]$lp[2 * $c].value, [double]$lp[2 * $c + 1].value)
    $got = ById $mapped "cpu.core.$c.usage_min"
    if ($null -eq $got -or -not (Near $got.value $want) -or $got.core -ne $c -or $got.unit -ne '%') { $minOk = $false; Write-Host "        core $c usage_min: want $want, got $($got.value)" }
}
Check $minOk 'cpu.core.<n>.usage_min = min(logical processor 2n, 2n+1) for every core, in %, with the core field'
Check (@($mappedNone.readings | Where-Object { $_.id -match '^cpu\.core\.\d+\.usage_min$' }).Count -eq 0) 'without an OS table no usage_min either (no guess)'

# 1c. effective clock: LHM only (no HWiNFO in this replay): the raw "Core #n (Effective)" value, tagged source lhm
$effOk = $true
for ($c = 0; $c -lt 16; $c++) {
    $row = @($dumpRows | Where-Object { $_.hw_kind -eq 'Cpu' -and $_.name -eq "Core #$($c + 1) (Effective)" })[0]
    $got = ById $mapped "cpu.core.$c.eff_clock"
    if ($null -eq $got -or -not (Near $got.value ([math]::Round([double]$row.value, 3))) -or $got.source -ne 'lhm') { $effOk = $false; Write-Host "        core $c eff_clock: want $($row.value) (lhm), got $($got.value) ($($got.source))" }
}
Check $effOk 'cpu.core.<n>.eff_clock = the LHM "Core #n (Effective)" value with "source":"lhm" for all 16 cores'
Check (@($mapped.readings | Where-Object { (Has $_ 'source') -and $_.id -notmatch '\.eff_clock$|\.vid$' }).Count -eq 0) 'only eff_clock / vid readings carry a source'

# 2. VIDs: LHM reports 0.2-0.3 V per core on this Zen 5 CPU while Vcore is 1.1 V; HWiNFO says 1.28-1.30 V. Without HWiNFO they are omitted, not 0, not the bogus value.
$vids = @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.vid$' })
$vidSrc = @($dumpRows | Where-Object { $_.hw_kind -eq 'Cpu' -and $_.name -match '^Core #\d+ VID$' } | ForEach-Object { [double]$_.value })
$vidTop = ($vidSrc | Measure-Object -Maximum).Maximum
Check ($vidSrc.Count -eq 16 -and $vidTop -lt 0.5) "the dump's LHM per-core VIDs are the bogus ones (16 of them, highest $vidTop V)"
Check ($vids.Count -eq 0 -and -not ($ids -contains 'cpu.vid')) 'no cpu.core.<n>.vid and no cpu.vid without HWiNFO: the bogus LHM VIDs are left out'
Check ((Near (ById $mapped 'cpu.vcore').value 1.112)) 'cpu.vcore (Super I/O) is still there to tell the VIDs are wrong (1.112 V)'
$famMapped = Invoke-MapDump @('--boards', $boards, '--board-vendor', 'ASUSTeK COMPUTER INC.', '--board-model', 'ROG STRIX X870-F GAMING WIFI', '--topology', 'pairs:16', '--cpu-family', '26')
Check (@($famMapped.readings | Where-Object { $_.id -match '\.vid$' }).Count -eq 0) 'CPU family 26 (Zen 5) given: still no VIDs'

# 3. board profile
$f = @{}
foreach ($k in 'fan.cpu.rpm', 'fan.cpu.duty', 'fan.cha4.rpm', 'fan.cha4.duty', 'fan.cha5.rpm', 'fan.cha5.duty', 'fan.pump.rpm', 'fan.pump.duty', 'board.mb.temp') { $f[$k] = ById $mapped $k }
$src = @{}
foreach ($r in $dumpRows | Where-Object { $_.hw_kind -eq 'SuperIO' }) { $src["$($r.type)|$($r.name)"] = [double]$r.value }
Check ((Near $f['fan.cpu.rpm'].value ([math]::Round($src['Fan|Fan #2']))) -and (Near $f['fan.cpu.duty'].value $src['Control|Fan #2'])) 'LHM Fan #2 (887 rpm) -> fan.cpu.rpm / fan.cpu.duty'
Check ((Near $f['fan.cha4.rpm'].value ([math]::Round($src['Fan|Fan #5']))) -and (Near $f['fan.cha5.rpm'].value ([math]::Round($src['Fan|Fan #6'])))) 'LHM Fan #5 / Fan #6 -> fan.cha4.rpm / fan.cha5.rpm'
Check ((Near $f['fan.pump.rpm'].value ([math]::Round($src['Fan|Fan #7']))) -and [math]::Abs($f['fan.pump.duty'].value - $src['Control|Fan #7']) -lt 0.001) 'LHM Fan #7 (3020 rpm) -> fan.pump.rpm / fan.pump.duty'
Check ((Near $f['board.mb.temp'].value $src['Temperature|Temperature #2']) -and $f['board.mb.temp'].label -eq 'Motherboard') 'LHM Temperature #2 (32 C) -> board.mb.temp'
Check (-not ($ids -contains 'board.vrm.temp') -and -not ($ids -contains 'board.chipset.temp')) 'board.vrm.temp and board.chipset.temp stay absent (no source on this board)'
Check (@($ids | Where-Object { $_ -match '^fan\.fan\d+\.' }).Count -eq 0) 'Fan #1 / #3 / #4 (0 rpm, nothing plugged in) are not reported; Fan #2/#5/#6/#7 are not reported twice under generic ids'
Check (-not ($ids -contains 'cpu.vsoc') -and -not ($ids -contains 'cpu.vmisc') -and -not ($ids -contains 'cpu.vddio')) 'cpu.vsoc / cpu.vmisc / cpu.vddio are not guessed from the Voltage #n sensors'
Check ((ById $mapped 'cpu.vcore').label -eq 'Vcore (Super I/O)' -and (Near (ById $mapped 'cpu.vcore').value 1.112)) 'cpu.vcore comes from the Super I/O Vcore (LHM has no SVI sensor for this CPU)'
$noProfile = Invoke-MapDump @('--boards', $boards, '--board-vendor', 'ASUSTeK COMPUTER INC.', '--board-model', 'ROG STRIX X870E-E GAMING WIFI', '--topology', 'pairs:16')
$npIds = @($noProfile.readings | ForEach-Object { $_.id })
Check (-not ($npIds -contains 'fan.cpu.rpm') -and -not ($npIds -contains 'board.mb.temp') -and ($npIds -contains 'fan.fan2.rpm') -and ($npIds -contains 'fan.fan7.rpm') -and -not ($npIds -contains 'fan.fan1.rpm')) 'another board model gets no profile: generic fan<n> ids, only for headers that spin'

# 4. memory, DIMMs, drives, GPUs from the same dump
$ramUsed = @($dumpRows | Where-Object { $_.hw_id -eq '/ram' -and $_.name -eq 'Memory Used' })[0].value
$ramAvail = @($dumpRows | Where-Object { $_.hw_id -eq '/ram' -and $_.name -eq 'Memory Available' })[0].value
Check ([math]::Abs((ById $mapped 'mem.ram.used').value - [math]::Round($ramUsed * 1GB)) -lt 1 -and [math]::Abs((ById $mapped 'mem.ram.total').value - [math]::Round(($ramUsed + $ramAvail) * 1GB)) -lt 1) 'mem.ram.used / total come from Total Memory (/ram), not from Virtual Memory (/vram)'
Check ((Near (ById $mapped 'mem.dimm.A2.temp').value 41.25) -and (Near (ById $mapped 'mem.dimm.B2.temp').value 39.25) -and @($ids | Where-Object { $_ -like 'mem.dimm.*' }).Count -eq 2) 'DIMM #1 / #3 -> mem.dimm.A2 / B2 (and nothing from the SPD "limit" and "resolution" temperature sensors)'
Check ((Near (ById $mapped 'drive.0.temp').value 46) -and (Near (ById $mapped 'drive.1.temp').value 40)) 'drive.0 = /nvme/0, drive.1 = /nvme/1 (stable order, not LHM enumeration order)'
Check ((ById $mapped 'gpu.0.temp').value -eq 40 -and (ById $mapped 'gpu.1.vram.total').value -eq 2147483648) 'gpu.0 = the RTX 4070 Ti SUPER, gpu.1 = the Ryzen iGPU'

# 5. 0.2 detail sensors, device and integrated (docs/CONTRACTS.md "Sensor id scheme")
$smu = @($dumpRows | Where-Object { $_.hw_kind -eq 'Cpu' -and $_.type -eq 'Power' -and $_.name -match '^Core #(\d+) \(SMU\)$' })
$powOk = ($smu.Count -eq 16)
foreach ($row in $smu) {
    $n = [int]($row.name -replace '\D', '') - 1
    $got = ById $mapped "cpu.core.$n.power"
    if ($null -eq $got -or -not (Near $got.value $row.value) -or $got.core -ne $n -or $got.unit -ne 'W' -or $got.group -ne 'cores') { $powOk = $false; Write-Host "        core $n power: want $($row.value), got $($got.value)" }
}
Check ($powOk -and @($ids | Where-Object { $_ -match '^cpu\.core\.\d+\.power$' }).Count -eq 16) 'cpu.core.<n>.power: LHM "Core #k (SMU)" for all 16 cores, k-1 = n, in W (same numbering as the VIDs)'
function DumpVal([string]$hwKind, [string]$hwId, [string]$type, [string]$name) { return [double]@($dumpRows | Where-Object { $_.hw_kind -eq $hwKind -and $_.hw_id -eq $hwId -and $_.type -eq $type -and $_.name -eq $name })[0].value }
$gpuOk = $true
foreach ($t in @(
    @('gpu.0.core_clock', (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Clock' 'GPU Core'), 'MHz'),
    @('gpu.0.mem_clock',  (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Clock' 'GPU Memory'), 'MHz'),
    @('gpu.0.vcore',      (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Voltage' 'GPU Core Voltage'), 'V'),
    @('gpu.0.mem_temp',   (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Temperature' 'GPU Memory Junction'), 'C'),
    @('gpu.0.fan.1.rpm',  (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Fan' 'GPU Fan 1'), 'rpm'),
    @('gpu.0.fan.2.rpm',  (DumpVal 'GpuNvidia' '/gpu-nvidia/0' 'Fan' 'GPU Fan 2'), 'rpm'),
    @('gpu.1.core_clock', (DumpVal 'GpuAmd' '/gpu-amd/0' 'Clock' 'GPU Core'), 'MHz'),
    @('gpu.1.mem_clock',  (DumpVal 'GpuAmd' '/gpu-amd/0' 'Clock' 'GPU Memory'), 'MHz'),
    @('gpu.1.vcore',      (DumpVal 'GpuAmd' '/gpu-amd/0' 'Voltage' 'GPU Core'), 'V'))) {
    $got = ById $mapped $t[0]
    if ($null -eq $got -or -not (Near $got.value $t[1]) -or $got.unit -ne $t[2]) { $gpuOk = $false; Write-Host "        $($t[0]): want $($t[1]) $($t[2]), got $($got.value) $($got.unit)" }
}
Check $gpuOk 'GPU detail: core/memory clock, core voltage ("GPU Core Voltage" on NVIDIA, "GPU Core" on the AMD iGPU), memory junction temperature, fans 1 and 2 (0 rpm = zero-rpm mode, still reported)'
Check (-not ($ids -contains 'gpu.1.mem_temp') -and @($ids | Where-Object { $_ -like 'gpu.1.fan.*' }).Count -eq 0) 'the iGPU has no memory temperature and no fan readings (the hardware lacks them: absent, not 0)'
$gib = 1073741824.0
$drvOk = $true
foreach ($t in @(
    @('drive.0.read_total', (DumpVal 'Storage' '/nvme/0' 'Data' 'Data Read')),    @('drive.0.write_total', (DumpVal 'Storage' '/nvme/0' 'Data' 'Data Written')),
    @('drive.1.read_total', (DumpVal 'Storage' '/nvme/1' 'Data' 'Data Read')),    @('drive.1.write_total', (DumpVal 'Storage' '/nvme/1' 'Data' 'Data Written')))) {
    $got = ById $mapped $t[0]
    if ($null -eq $got -or [math]::Abs($got.value - [math]::Round($t[1] * $gib)) -gt 0.5 -or $got.unit -ne 'bytes') { $drvOk = $false; Write-Host "        $($t[0]): want $([math]::Round($t[1] * $gib)) bytes, got $($got.value) $($got.unit)" }
}
Check $drvOk 'drive.<i>.read_total / write_total = LHM "Data Read" / "Data Written" (GiB, 2^30 bytes) converted to bytes, on the same drive index as the temperature'
Check (-not ($ids | Where-Object { $_ -like 'disk.*' })) 'no disk.<n>.* readings (benchd adds those from the Windows counters)'
$cpuHw = @($dumpRows | Where-Object { $_.hw_kind -eq 'Cpu' })[0].hw_name
$devOk = $true
foreach ($x in $mapped.readings) {
    $wantDev = $null
    if ($x.id -like 'cpu.*') { $wantDev = $cpuHw }
    elseif ($x.id -like 'gpu.0.*') { $wantDev = 'NVIDIA GeForce RTX 4070 Ti SUPER' }
    elseif ($x.id -like 'gpu.1.*') { $wantDev = 'AMD Radeon(TM) Graphics' }
    elseif ($x.id -like 'drive.*') { $wantDev = 'WD_BLACK SN850X 2000GB' }
    $gotDev = if (Has $x 'device') { $x.device } else { $null }
    if ($gotDev -ne $wantDev) { $devOk = $false; Write-Host "        device on $($x.id): want '$wantDev', got '$gotDev'" }
}
Check ($devOk -and $cpuHw -match 'Ryzen 9 9950X') "device is the LHM hardware name on every cpu.* ($cpuHw), gpu.* and drive.* reading, and absent elsewhere"
$intBad = @($mapped.readings | Where-Object { ((Has $_ 'integrated') -and $_.integrated -ne $true) -or ((Has $_ 'integrated') -ne ($_.id -like 'gpu.1.*')) })
Check ($intBad.Count -eq 0 -and @($mapped.readings | Where-Object { $_.id -like 'gpu.1.*' -and $_.integrated -eq $true }).Count -ge 4) 'integrated:true on every gpu.1.* (Ryzen iGPU) reading and on nothing else; discrete GPU readings omit the key'

Write-Host "`n[6b] OS logical-processor -> core table (--show-topology: a plain OS query, no driver)"
$topoJson = & $Exe '--show-topology' 2>$null | Out-String
$topo = $topoJson | ConvertFrom-Json
$cimCores = (Get-CimInstance Win32_Processor | Measure-Object NumberOfCores -Sum).Sum
$cimLogical = (Get-CimInstance Win32_Processor | Measure-Object NumberOfLogicalProcessors -Sum).Sum
Check ($topo.cores -eq $cimCores -and $topo.logical -eq $cimLogical) "OS table has $($topo.logical) logical processors on $($topo.cores) cores, as WMI says ($cimLogical / $cimCores)"
$perCore = @{}
foreach ($c in $topo.map) { if ($c -ge 0) { $perCore["$c"] = 1 + [int]$perCore["$c"] } }
Check (($perCore.Values | Where-Object { $_ -lt 1 -or $_ -gt 2 }).Count -eq 0 -and $perCore.Count -eq $topo.cores) 'every core owns 1 or 2 logical processors and core numbers are 0..cores-1'

Write-Host "`n[6c] vendored libraries load and have the members the real backend uses (--selftest-load: metadata only, no driver, no hardware)"
$out = & $Exe '--selftest-load' 2>$null | Out-String
$loadExit = $LASTEXITCODE
Check ($loadExit -eq 0 -and $out -match 'selftest-load: PASS') ('selftest-load passes: ' + (($out -split "`n" | Where-Object { $_ -match 'selftest-load:' } | Select-Object -First 1)).Trim())
if ($loadExit -ne 0) { Write-Host $out }

# ---------------------------------------------------------------------------------------------
Write-Host "`n[7] static check: no write call in the real-hardware code"
$forbidden = '\b(Set[A-Z]\w*|Write[A-Z]\w*|SmuWriteReg|SendRsmuCommand|SendMp1Command|SendHsmpCommand|SendGpuMbCommand|SendSmuCommand|Enable[A-Z]\w*|Disable[A-Z]\w*|Start[A-Z]\w*|Stop[A-Z]\w*|Manage[A-Z]\w*|Transfer[A-Z]\w*|RefreshPowerTable|SetSoftware|SetDefault|IControl|Control)\b'
$hits = @()
foreach ($f in 'ZsSide.cs', 'LhmSide.cs', 'RealBackend.cs', 'HwinfoSource.cs') {
    $lines = Get-Content (Join-Path $root "src\$f")
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $code = $lines[$i]
        $code = [regex]::Replace($code, '"(?:[^"\\]|\\.)*"', '""')   # drop string literals
        $code = $code -replace '//.*$', ''                             # drop comments
        $m = [regex]::Matches($code, $forbidden)
        foreach ($x in $m) {
            # SensorType.Control is only a string name in mapper rules, never in these files; report everything.
            $hits += ("{0}:{1}: {2}" -f $f, ($i + 1), $x.Value)
        }
    }
}
Check ($hits.Count -eq 0) 'ZsSide.cs, LhmSide.cs, RealBackend.cs, HwinfoSource.cs reference no Set*/Write*/Enable*/Disable*/Start*/Stop*/Manage*/Transfer*/Refresh*/Control/Send*Command member'
if ($hits.Count) { $hits | ForEach-Object { Write-Host "        $_" } }

# HWiNFO's shared memory (the optional second source) is opened for reading only, and never created
$hw = [regex]::Replace((Get-Content (Join-Path $root 'src\HwinfoSource.cs') -Raw), '//.*', '')
Check (($hw -match 'OpenExisting\(MapName, MemoryMappedFileRights\.Read\)') -and ($hw -match 'MemoryMappedFileAccess\.Read\)') -and ($hw -notmatch 'CreateNew|CreateOrOpen|CreateFromFile|ReadWrite|MemoryMappedFileAccess\.Write|\.Write\(|WriteArray|\.Flush')) 'HwinfoSource.cs opens the HWiNFO shared memory with read rights only (OpenExisting + Read, no create, no write)'

$cmdNames = @()
foreach ($m in [regex]::Matches((Get-Content (Join-Path $root 'src\ZsSide.cs') -Raw), 'RunGet\("(\w+)"')) { $cmdNames += $m.Groups[1].Value }
$allowed = [regex]::Matches((Get-Content (Join-Path $root 'src\ZsSide.cs') -Raw), 'AllowedCommands = new string\[\]\s*\{([^}]*)\}')[0].Groups[1].Value
$allowedNames = @([regex]::Matches($allowed, '"(\w+)"') | ForEach-Object { $_.Groups[1].Value })
Check (($cmdNames.Count -gt 0) -and (@($cmdNames | Where-Object { $_ -notmatch '^Get' -or $allowedNames -notcontains $_ }).Count -eq 0) -and (@($allowedNames | Where-Object { $_ -notmatch '^Get' }).Count -eq 0)) ("every SMU command class run by name is a Get* in the allowlist: " + (($cmdNames | Select-Object -Unique) -join ', '))

# ---------------------------------------------------------------------------------------------
Write-Host ""
Write-Host ("passed: {0}   failed: {1}" -f $script:pass, $script:fail)
if ($script:fail -gt 0) { exit 1 }
Write-Host "ALL PASSED"
exit 0
