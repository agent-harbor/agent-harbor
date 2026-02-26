param(
  [string]$CargoHome = "",
  [string]$InstallRoot = "",
  [string]$TargetDir = ""
)

$ErrorActionPreference = "Stop"

function Get-Versions {
  param([string]$Path)
  $versions = @{}
  foreach ($line in Get-Content $Path) {
    if ($line -match "^\s*#" -or $line.Trim() -eq "") {
      continue
    }
    $parts = $line.Split("=", 2)
    if ($parts.Count -eq 2) {
      $versions[$parts[0].Trim()] = $parts[1].Trim()
    }
  }
  return $versions
}

$versionsPath = Join-Path $PSScriptRoot "windows-devenv\\toolchain-versions.env"
if (-not (Test-Path $versionsPath)) {
  $versionsPath = Join-Path $PSScriptRoot "toolchain-versions.env"
}
$versions = Get-Versions -Path $versionsPath
$justVersion = $versions["JUST_VERSION"]
if ([string]::IsNullOrWhiteSpace($justVersion)) {
  throw "JUST_VERSION is missing from $versionsPath"
}

if ($CargoHome) {
  $env:CARGO_HOME = $CargoHome
}
if ($InstallRoot) {
  $env:CARGO_INSTALL_ROOT = $InstallRoot
}
if ($TargetDir) {
  $env:CARGO_TARGET_DIR = $TargetDir
}

& cargo install --locked just --version $justVersion
