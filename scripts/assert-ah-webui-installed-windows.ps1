# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Install the Windows MSI into a temporary directory, then prove the installed
# CLI payload serves the embedded WebUI. This catches packaging or installer
# extraction regressions that a direct target/.../ah.exe smoke cannot.
#
# The MSI is the only Windows installer (specs/Packaging.md, Windows Packaging,
# Distribution Formats). It installs per user here, as the install script
# does, with APPLICATIONFOLDER naming the temporary directory
# (https://learn.microsoft.com/en-us/windows/win32/msi/command-line-options),
# and is removed again with `msiexec /x`, which also removes its Path entry.

param(
  [string]$InstallerPath = "",
  [string]$InstallRoot = "",
  [int]$Port = 18099,
  # Passed to assert-ah-webui-embedded.ps1, so it must be at least that
  # script's own default (120): the installed server starts as slowly as the
  # built one. At 30 the v0.6.11 release failed here while ah.exe was still
  # making progress -- SQLite took 14 s to open and migrations finished 18 s in
  # on the loaded release VM -- after the same binary had passed the direct
  # check. tests/assert-webui-ps1-test holds the two defaults together.
  [int]$MaxWaitSecs = 120
)

$ErrorActionPreference = "Stop"
$smokePassed = $false

function Resolve-RepoPath {
  param([string]$Path)
  return [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot "..\$Path"))
}

function Find-DefaultInstaller {
  $releaseRoot = Resolve-RepoPath "electron-app\release"
  if (-not (Test-Path $releaseRoot)) {
    throw "[assert-webui-installed] Release directory not found: $releaseRoot"
  }

  # electron-builder names it "<productName> <version>[ <arch>].msi".
  $installer = Get-ChildItem -Path $releaseRoot -Recurse -File -Filter "Agent Harbor *.msi" |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1

  if (-not $installer) {
    throw "[assert-webui-installed] MSI installer not found under $releaseRoot"
  }
  return $installer.FullName
}

function Stop-InstalledProcesses {
  param([string]$Root)

  $prefix = [System.IO.Path]::GetFullPath($Root).TrimEnd("\") + "\"
  try {
    Get-CimInstance Win32_Process |
      Where-Object {
        $_.ExecutablePath -and
        $_.ExecutablePath.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
      } |
      ForEach-Object {
        Write-Host "[assert-webui-installed] Stopping installed process $($_.ProcessId): $($_.ExecutablePath)"
        Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
      }
  } catch {
    Write-Warning "[assert-webui-installed] Could not enumerate installed processes: $_"
  }
}

# msiexec's success codes: 0, and 3010 (success, a restart is required).
# https://learn.microsoft.com/en-us/windows/win32/msi/error-codes
function Invoke-ProcessChecked {
  param(
    [string]$FilePath,
    [string[]]$ArgumentList,
    [string]$Description,
    [int[]]$SuccessCodes = @(0, 3010)
  )

  Write-Host "[assert-webui-installed] $Description"
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $FilePath
  $psi.Arguments = ($ArgumentList -join " ")
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $proc = [System.Diagnostics.Process]::Start($psi)
  $proc.WaitForExit()
  if ($SuccessCodes -notcontains $proc.ExitCode) {
    throw "[assert-webui-installed] $Description failed with exit code $($proc.ExitCode)"
  }
}

if ([string]::IsNullOrWhiteSpace($InstallerPath)) {
  $InstallerPath = Find-DefaultInstaller
}

$InstallerPath = (Resolve-Path -LiteralPath $InstallerPath).Path
if ([System.IO.Path]::GetExtension($InstallerPath) -ne ".msi") {
  throw "[assert-webui-installed] Expected an .msi installer, got: $InstallerPath"
}

if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  $scratchBase = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { $env:TEMP }
  $InstallRoot = Join-Path $scratchBase ("ah-msi-install-" + [System.Guid]::NewGuid().ToString("N"))
}

$InstallRoot = [System.IO.Path]::GetFullPath($InstallRoot)
$assertScript = Resolve-RepoPath "scripts\assert-ah-webui-embedded.ps1"
$installedAh = Join-Path $InstallRoot "resources\cli\ah.exe"
$msiexec = Join-Path $env:SystemRoot "System32\msiexec.exe"
$installLog = "$InstallRoot.install.log"
$uninstallLog = "$InstallRoot.uninstall.log"
$installed = $false

if (Test-Path $InstallRoot) {
  Remove-Item -LiteralPath $InstallRoot -Recurse -Force
}
$installParent = Split-Path -Parent $InstallRoot
New-Item -ItemType Directory -Path $installParent -Force | Out-Null

try {
  Write-Host "[assert-webui-installed] Installer: $InstallerPath"
  Write-Host "[assert-webui-installed] Install root: $InstallRoot"

  # A silent per-user install (the package default) into $InstallRoot.
  $installed = $true
  Invoke-ProcessChecked -FilePath $msiexec -ArgumentList @("/i", "`"$InstallerPath`"", "/qn", "/norestart", "APPLICATIONFOLDER=`"$InstallRoot\`"", "/l*v", "`"$installLog`"") -Description "Installing the MSI (log: $installLog)"

  $deadline = (Get-Date).AddSeconds(60)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $installedAh)) {
    Start-Sleep -Milliseconds 500
  }

  if (-not (Test-Path $installedAh)) {
    Write-Host "[assert-webui-installed] Installed files:"
    Get-ChildItem -Path $InstallRoot -Recurse -Force -ErrorAction SilentlyContinue | Write-Host
    throw "[assert-webui-installed] Installed ah.exe not found at expected path: $installedAh"
  }

  Write-Host "[assert-webui-installed] Installed ah binary: $installedAh"
  & powershell -NoProfile -ExecutionPolicy Bypass -File $assertScript -AhBin $installedAh -Port $Port -MaxWaitSecs $MaxWaitSecs
  if ($LASTEXITCODE -ne 0) {
    throw "[assert-webui-installed] Installed ah.exe WebUI smoke failed with exit code $LASTEXITCODE"
  }

  Write-Host "[assert-webui-installed] PASS: MSI-installed ah.exe serves the embedded WebUI."
  $smokePassed = $true
}
finally {
  try {
    Stop-InstalledProcesses -Root $InstallRoot

    if ($installed) {
      try {
        Invoke-ProcessChecked -FilePath $msiexec -ArgumentList @("/x", "`"$InstallerPath`"", "/qn", "/norestart", "/l*v", "`"$uninstallLog`"") -Description "Uninstalling the MSI (log: $uninstallLog)"
      } catch {
        Write-Warning $_
      }
    }

    Remove-Item -LiteralPath $InstallRoot -Recurse -Force -ErrorAction SilentlyContinue
  } catch {
    if ($smokePassed) {
      Write-Warning "[assert-webui-installed] Cleanup failed after successful smoke: $_"
    } else {
      throw
    }
  }

  if ($smokePassed) {
    $global:LASTEXITCODE = 0
    Write-Host "[assert-webui-installed] Cleanup complete."
    exit 0
  }
}
