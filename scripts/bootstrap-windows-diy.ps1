param(
  [string]$InstallRoot = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")).Path ".tools\windows-diy")
)

$ErrorActionPreference = "Stop"
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "windows-diy-sync.ps1") -InstallRoot $InstallRoot
Write-Host "Next step: dot-source scripts/env.ps1 and run cargo build"
