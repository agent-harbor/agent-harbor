param(
  [string]$DriveLetter = "Z:",
  [int]$ReadyTimeoutSeconds = 60,
  [string]$HostExe = "target\debug\agentharborfs-winfsp-host.exe",
  [string]$LogFile = "target\agentharborfs-winfsp-host.ci.log",
  [string]$PidFile = "target\agentharborfs-winfsp-host.ci.pid"
)

# Start agentharborfs-winfsp-host.exe as a background process, wait for the
# mount's control file (`<drive>\.agentharborfs\control`) to appear, then emit
# `AGENTHARBORFS_CONTROL_PATH` into $env:GITHUB_ENV so the subsequent test step
# sees the live mount.
#
# Stays paired with scripts/stop-agentharborfs-winfsp-host-ci.ps1 (always-run
# teardown) and the CI workflow in .github/workflows/ci.yml. The four
# `windows_sandbox_agentharborfs_interpose_*` integration tests in
# crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs gracefully skip
# with `[skip] AgentHarborFS WinFsp mount not available` when the resolver in
# `resolve_agentharborfs_control_path()` finds neither `$env:AGENTHARBORFS_CONTROL_PATH`
# nor the default mount; this script makes the env var route succeed.

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$hostExePath = Join-Path $repoRoot $HostExe
if (-not (Test-Path $hostExePath)) {
  throw "agentharborfs-winfsp-host.exe not found at $hostExePath. Build it first with 'just build-rust-test-binaries'."
}

# Refuse to reuse a drive letter that already exists — the mount would
# silently fail (or shadow real data) and the tests would still skip.
if (Test-Path "${DriveLetter}\") {
  throw "Drive ${DriveLetter} is already in use. Pick another letter or unmount the existing volume."
}

# WinFsp's MSI ships winfsp-x64.dll under "Program Files (x86)\WinFsp\bin"
# (or "Program Files\WinFsp\bin" on ARM64). The host binary load-times that
# DLL via the normal Windows DLL search order, so $env:PATH MUST include the
# WinFsp bin dir before the host is spawned. The Reprobuild dev env already
# interactive shells, but this script may also be called directly from CI
# does this (see repro.nim), but CI steps may run outside it, so be defensive.
$winfspBinCandidates = @(
  (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "WinFsp\bin"),
  (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles))    "WinFsp\bin")
)
$winfspBinDir = $null
foreach ($candidate in $winfspBinCandidates) {
  if (Test-Path $candidate) { $winfspBinDir = $candidate; break }
}
if (-not $winfspBinDir) {
  throw "WinFsp install not found under Program Files. WinFsp is a kernel-mode driver, so it is installed machine-wide rather than provisioned into the Reprobuild store; install it from https://github.com/winfsp/winfsp/releases before this script runs."
}
if ($env:PATH -notlike "*${winfspBinDir}*") {
  $env:PATH = "$winfspBinDir;$env:PATH"
}

# Confirm WinFsp's launcher service is running. WinFsp's user-mode FS host
# does NOT need the launcher to start up — it talks to the kernel driver
# directly via winfsp_init() — but the launcher's presence is the cleanest
# signal that the MSI install completed successfully.
$launcher = Get-Service -Name "WinFsp.Launcher" -ErrorAction SilentlyContinue
if (-not $launcher) {
  throw "WinFsp.Launcher service not found. WinFsp MSI install failed or was rolled back."
}
Write-Host "WinFsp.Launcher service status: $($launcher.Status)"

# Ensure log/pid dirs exist.
$logFilePath = Join-Path $repoRoot $LogFile
$pidFilePath = Join-Path $repoRoot $PidFile
$logDir = Split-Path -Parent $logFilePath
if (-not (Test-Path $logDir)) {
  New-Item -ItemType Directory -Force -Path $logDir | Out-Null
}
Remove-Item -Path $logFilePath -ErrorAction SilentlyContinue
Remove-Item -Path $pidFilePath -ErrorAction SilentlyContinue

Write-Host "Starting AgentHarborFS WinFsp host: $hostExePath $DriveLetter"
Write-Host "  Log file: $logFilePath"
Write-Host "  PID file: $pidFilePath"

# `agentharborfs-winfsp-host.exe Z:` runs in the foreground until Ctrl+C; we spawn
# it as a background Start-Process so the CI step returns immediately. The
# matching teardown step kills it via the PID file.
$proc = Start-Process -FilePath $hostExePath `
  -ArgumentList @($DriveLetter) `
  -WorkingDirectory $repoRoot `
  -RedirectStandardOutput $logFilePath `
  -RedirectStandardError  "$logFilePath.err" `
  -PassThru `
  -WindowStyle Hidden
Set-Content -Path $pidFilePath -Value $proc.Id
Write-Host "agentharborfs-winfsp-host PID: $($proc.Id)"

# Poll for `<drive>\.agentharborfs\control` (see crates/agentharborfs-winfsp-host/src/main.rs
# resolve_winfsp_path → ResolvedPath::ControlFile). The mount can take a few
# seconds to come up — the underlying FspFileSystemStartDispatcher returns
# before the kernel-side mount is fully visible.
$controlPath = Join-Path "$DriveLetter\" ".agentharborfs\control"
$deadline = (Get-Date).AddSeconds($ReadyTimeoutSeconds)
$ready = $false
while ((Get-Date) -lt $deadline) {
  if ($proc.HasExited) {
    $logTail = if (Test-Path $logFilePath) { (Get-Content $logFilePath -Tail 50) -join "`n" } else { "<no log>" }
    $errTail = if (Test-Path "$logFilePath.err") { (Get-Content "$logFilePath.err" -Tail 50) -join "`n" } else { "<no stderr>" }
    throw "agentharborfs-winfsp-host exited prematurely with code $($proc.ExitCode). stdout tail:`n$logTail`nstderr tail:`n$errTail"
  }
  if (Test-Path $controlPath) {
    $ready = $true
    break
  }
  Start-Sleep -Milliseconds 500
}

if (-not $ready) {
  $logTail = if (Test-Path $logFilePath) { (Get-Content $logFilePath -Tail 50) -join "`n" } else { "<no log>" }
  $errTail = if (Test-Path "$logFilePath.err") { (Get-Content "$logFilePath.err" -Tail 50) -join "`n" } else { "<no stderr>" }
  try { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } catch {}
  throw "AgentHarborFS WinFsp mount did not become ready within $ReadyTimeoutSeconds s. Expected control file at $controlPath. stdout tail:`n$logTail`nstderr tail:`n$errTail"
}

Write-Host "AgentHarborFS WinFsp mount ready: $controlPath"

# Surface the control path to subsequent GitHub Actions steps. The four
# windows_sandbox_agentharborfs_interpose_* tests read $env:AGENTHARBORFS_CONTROL_PATH
# first, so setting it here is enough to flip them out of the [skip] path.
if ($env:GITHUB_ENV) {
  Add-Content -Path $env:GITHUB_ENV -Value "AGENTHARBORFS_CONTROL_PATH=$controlPath"
  Write-Host "Exported AGENTHARBORFS_CONTROL_PATH=$controlPath to GITHUB_ENV"
} else {
  $env:AGENTHARBORFS_CONTROL_PATH = $controlPath
  Write-Host "Set AGENTHARBORFS_CONTROL_PATH=$controlPath in current session (no GITHUB_ENV)"
}
