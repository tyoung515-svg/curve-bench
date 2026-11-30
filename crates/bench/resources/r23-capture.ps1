# Curve Bench helper for the "r23-multi" recipe. Runs ONE Cinebench R23 pass attached to this console, then copies
# the console screen text (which holds the "CB 12345.67 (0.00)" score line) to a file.
# Cinebench R23 writes its score to a real console, not to stdout, so redirecting its output captures nothing.
# Adapted from an earlier standalone script; the Cinebench path is a parameter.
#   powershell -NoProfile -ExecutionPolicy Bypass -File r23-capture.ps1 -Exe "<...>\Cinebench.exe" -Mode multi -Out "<file>"
param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [ValidateSet('multi', 'single')][string]$Mode = 'multi',
  [Parameter(Mandatory = $true)][string]$Out
)
$TestArg = if ($Mode -eq 'multi') { 'g_CinebenchCpuXTest=true' } else { 'g_CinebenchCpu1Test=true' }
try {
  if (-not (Test-Path -LiteralPath $Exe)) { throw "Cinebench R23 not found at $Exe" }
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Out) | Out-Null
  cmd /c "start `"parentconsole`" /b /wait `"$Exe`" $TestArg g_CinebenchMinimumTestDuration=1"
  Start-Sleep -Milliseconds 500
  $raw = $Host.UI.RawUI
  $w = $raw.BufferSize.Width; $h = $raw.CursorPosition.Y + 1
  $rect = New-Object System.Management.Automation.Host.Rectangle 0, 0, ($w - 1), ($h - 1)
  $cells = $raw.GetBufferContents($rect)
  $sb = New-Object System.Text.StringBuilder
  for ($y = 0; $y -lt $h; $y++) { for ($x = 0; $x -lt $w; $x++) { [void]$sb.Append($cells.GetValue($y, $x).Character) }; [void]$sb.AppendLine() }
  Set-Content -LiteralPath $Out -Value $sb.ToString() -Encoding utf8
} catch { Set-Content -LiteralPath $Out -Value ("ERROR: " + $_) -Encoding utf8 }
