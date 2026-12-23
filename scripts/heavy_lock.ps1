# heavy_lock.ps1 - cross-process lock file around heavy operations
# (configuration loads, real-form probes, full test runs).
#
# Only one heavy load should run at a time on this machine (RAM/CPU). Wrap
# the heavy command in this lock so concurrent agents/terminals queue instead
# of competing. The lock is an exclusively opened file (FileShare.None): the
# OS releases it automatically if the holder crashes, so stale locks cannot
# block forever.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\heavy_lock.ps1 `
#       -TimeoutSec 1800 `
#       -Command "cargo run --release --bin forms_probe -- --config UAT --canary"
#
#   powershell -ExecutionPolicy Bypass -File scripts\heavy_lock.ps1 `
#       -ScriptBlock { cargo test --lib }
#
# Parameters:
#   -Command <string>    command line executed in a child shell; its exit code
#                        is returned as the script exit code
#   -ScriptBlock <block> script block executed in the current session instead
#                        of -Command
#   -TimeoutSec <int>    maximum seconds to wait for the lock (default 1800;
#                        0 = try once); exit code 3 on timeout
#   -LockPath <path>     lock file (default: $env:REMOVE1C_HEAVY_LOCK, else
#                        C:\tmp\rea-tools\heavy.lock)
#   -PollMs <int>        retry interval while waiting (default 250)
#
# Environment:
#   REMOVE1C_HEAVY_LOCK  overrides the default lock path
#
# Exit codes: 0 success, 2 usage error, 3 lock timeout, otherwise the wrapped
# command's exit code.
param(
  [int]$TimeoutSec = 1800,
  [string]$LockPath = "",
  [int]$PollMs = 250,
  [string]$Command = "",
  [object]$ScriptBlock = $null,
  [Parameter(ValueFromRemainingArguments = $true)]
  [string[]]$Rest
)

$ErrorActionPreference = "Stop"

# `-ScriptBlock "text"` (e.g. passed from another PowerShell via -File) is
# treated like -Command; a real ScriptBlock runs in this session.
if ($ScriptBlock -is [string]) {
  if ($ScriptBlock) {
    if ($Command) { $Command = $Command + " " + $ScriptBlock } else { $Command = $ScriptBlock }
  }
  $ScriptBlock = $null
}

if ($Rest -and $Rest.Count -gt 0) {
  if (-not $Command) {
    $Command = ($Rest -join " ")
  } else {
    $Command = $Command + " " + ($Rest -join " ")
  }
}
if (-not $ScriptBlock -and -not $Command) {
  Write-Host "usage: heavy_lock.ps1 [-TimeoutSec N] [-LockPath PATH] -Command ""<cmd>"" | -ScriptBlock { ... }"
  exit 2
}
if ($TimeoutSec -lt 0) { $TimeoutSec = 0 }
if ($PollMs -lt 10) { $PollMs = 10 }

if (-not $LockPath) {
  if ($env:REMOVE1C_HEAVY_LOCK) { $LockPath = $env:REMOVE1C_HEAVY_LOCK }
  else { $LockPath = "C:\tmp\rea-tools\heavy.lock" }
}
$lockDir = Split-Path -Parent $LockPath
if ($lockDir -and -not (Test-Path -LiteralPath $lockDir)) {
  [System.IO.Directory]::CreateDirectory($lockDir) | Out-Null
}

function Test-LockContention {
  param($Exception)
  $ex = $Exception
  while ($ex) {
    if (($ex -is [System.IO.IOException]) -or ($ex -is [System.UnauthorizedAccessException])) { return $true }
    $ex = $ex.InnerException
  }
  return $false
}

$waitStarted = Get-Date
$deadline = $waitStarted.AddSeconds($TimeoutSec)
$stream = $null
$announced = $false
while ($true) {
  try {
    $stream = [System.IO.File]::Open(
      $LockPath,
      [System.IO.FileMode]::OpenOrCreate,
      [System.IO.FileAccess]::ReadWrite,
      [System.IO.FileShare]::None
    )
    break
  } catch {
    if (-not (Test-LockContention $_.Exception)) { throw }
    if ((Get-Date) -ge $deadline) {
      Write-Host ("[heavy_lock] timeout after {0}s waiting for {1} (another heavy run holds it)" -f $TimeoutSec, $LockPath)
      exit 3
    }
    if (-not $announced) {
      Write-Host ("[heavy_lock] lock {0} is busy; waiting up to {1}s (pid {2})" -f $LockPath, $TimeoutSec, $PID)
      $announced = $true
    }
    Start-Sleep -Milliseconds $PollMs
  }
}

$waited = ((Get-Date) - $waitStarted).TotalSeconds
Write-Host ("[heavy_lock] acquired {0} after {1:N1}s wait (pid {2})" -f $LockPath, $waited, $PID)
try {
  $info = "pid=$PID acquired=$(Get-Date -Format o) command=$Command`n"
  $bytes = [System.Text.Encoding]::UTF8.GetBytes($info)
  $stream.SetLength(0)
  $stream.Write($bytes, 0, $bytes.Length)
  $stream.Flush()
} catch {
  # Lock ownership is what matters; diagnostics in the file are best-effort.
}

$exitCode = 0
try {
  if ($ScriptBlock) {
    $global:LASTEXITCODE = 0
    & $ScriptBlock
    $ok = $?
    if ($LASTEXITCODE) { $exitCode = $LASTEXITCODE }
    elseif (-not $ok) { $exitCode = 1 }
  } else {
    if ($PSVersionTable.PSEdition -eq "Core") {
      $shell = Join-Path $PSHOME "pwsh.exe"
    } else {
      $shell = Join-Path $PSHOME "powershell.exe"
    }
    if (-not (Test-Path -LiteralPath $shell)) { $shell = "powershell.exe" }
    # Run in a child shell so quoting/exit codes of the wrapped command stay
    # faithful and a failure cannot leave the lock behind.
    & $shell -NoProfile -ExecutionPolicy Bypass -Command $Command
    $exitCode = $LASTEXITCODE
  }
} finally {
  if ($stream) {
    try { $stream.Dispose() } catch {}
  }
  try { Remove-Item -LiteralPath $LockPath -Force -ErrorAction SilentlyContinue } catch {}
  $held = ((Get-Date) - $waitStarted).TotalSeconds
  Write-Host ("[heavy_lock] released {0} (total {1:N1}s, exit {2})" -f $LockPath, $held, $exitCode)
}
exit $exitCode
