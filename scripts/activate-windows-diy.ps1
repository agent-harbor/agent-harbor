param(
  [string]$InstallRoot = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")).Path ".tools\windows-diy")
)

$ErrorActionPreference = "Stop"
$env:WINDOWS_DIY_INSTALL_ROOT = $InstallRoot
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "env.ps1")
