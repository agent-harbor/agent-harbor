param(
  [string]$PidFile = "target\agentfs-winfsp-host.ci.pid",
  [string]$LogFile = "target\agentfs-winfsp-host.ci.log"
)

# Always-run teardown counterpart to start-agentfs-winfsp-host-ci.ps1.
# Kills the agentfs-winfsp-host process by PID and tails its log so any
# crashes are visible in the CI step output. Designed to be invoked from a
# step with `if: always()` — never fails the workflow on a missing PID file
# (the start step may have failed before writing one).

$ErrorActionPreference = "Continue"

$repoRoot = Split-Path -Parent $PSScriptRoot
$pidFilePath = Join-Path $repoRoot $PidFile
$logFilePath = Join-Path $repoRoot $LogFile

if (-not (Test-Path $pidFilePath)) {
  Write-Host "No PID file at $pidFilePath; nothing to stop."
  exit 0
}

$pidContent = (Get-Content $pidFilePath -ErrorAction SilentlyContinue | Select-Object -First 1).Trim()
$pidNum = 0
if ([int]::TryParse($pidContent, [ref]$pidNum) -and $pidNum -gt 0) {
  $proc = Get-Process -Id $pidNum -ErrorAction SilentlyContinue
  if ($proc) {
    Write-Host "Stopping agentfs-winfsp-host PID $pidNum"
    try {
      Stop-Process -Id $pidNum -Force -ErrorAction Stop
      Write-Host "Stopped PID $pidNum"
    } catch {
      Write-Host "Failed to stop PID ${pidNum}: $_"
    }
  } else {
    Write-Host "PID $pidNum is not running (already exited)."
  }
} else {
  Write-Host "PID file contents not a valid PID: '$pidContent'"
}

if (Test-Path $logFilePath) {
  Write-Host "----- agentfs-winfsp-host stdout tail (last 80 lines) -----"
  Get-Content $logFilePath -Tail 80 | Write-Host
}
if (Test-Path "$logFilePath.err") {
  Write-Host "----- agentfs-winfsp-host stderr tail (last 80 lines) -----"
  Get-Content "$logFilePath.err" -Tail 80 | Write-Host
}

Remove-Item -Path $pidFilePath -ErrorAction SilentlyContinue
exit 0
