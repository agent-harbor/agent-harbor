param(
  [string]$InstallRoot
)

$ErrorActionPreference = "Stop"

function Get-DefaultInstallRoot {
  $envInstallRoot = [Environment]::GetEnvironmentVariable("WINDOWS_DIY_INSTALL_ROOT")
  if (-not [string]::IsNullOrWhiteSpace($envInstallRoot)) {
    return $envInstallRoot.Trim()
  }

  if (Test-Path "D:\") {
    return "D:\blocksense-dev-deps"
  }

  $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
  if ([string]::IsNullOrWhiteSpace($localAppData)) {
    throw "Could not resolve LocalApplicationData for default WINDOWS_DIY_INSTALL_ROOT."
  }

  return (Join-Path (Join-Path $localAppData "agent-harbor") "windows-diy")
}

if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  $InstallRoot = Get-DefaultInstallRoot
}

& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "windows-devenv\windows-diy-sync.ps1") -InstallRoot $InstallRoot
Write-Host "Next step: dot-source scripts/env.ps1 and run cargo build"
