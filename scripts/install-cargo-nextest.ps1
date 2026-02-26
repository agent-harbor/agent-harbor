param(
  [string]$DestinationDir = (Join-Path $PSScriptRoot "..\\.pixi\\bin\\bin"),
  [string]$Version = "",
  [string]$Target = "",
  [string]$Sha256 = ""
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

function Get-HostTarget {
  $systemType = (Get-CimInstance Win32_ComputerSystem).SystemType.ToLower()
  switch -Regex ($systemType) {
    "arm64" { return "aarch64-pc-windows-msvc" }
    "x64|x86_64" { return "x86_64-pc-windows-msvc" }
    default { throw "Unsupported OS architecture: $systemType" }
  }
}

$versionsPath = Join-Path $PSScriptRoot "windows-devenv\\toolchain-versions.env"
if (-not (Test-Path $versionsPath)) {
  $versionsPath = Join-Path $PSScriptRoot "toolchain-versions.env"
}
$versions = Get-Versions -Path $versionsPath
if (-not $Version) {
  $Version = $versions["CARGO_NEXTEST_VERSION"]
}
if ([string]::IsNullOrWhiteSpace($Version)) {
  throw "CARGO_NEXTEST_VERSION is missing from $versionsPath"
}
if (-not $Target) {
  $Target = Get-HostTarget
}
if (-not $Sha256) {
  $hashKey = "CARGO_NEXTEST_SHA256_" + $Target.Replace("-", "_").ToUpper()
  if ($versions.ContainsKey($hashKey)) {
    $Sha256 = $versions[$hashKey]
  }
}

$dest = $DestinationDir
New-Item -ItemType Directory -Force -Path $dest | Out-Null

$file = "cargo-nextest-$Version-$Target.zip"
$url = "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$Version/$file"
$zip = Join-Path $env:TEMP $file

Invoke-WebRequest -Uri $url -OutFile $zip
$sha256Hasher = [System.Security.Cryptography.SHA256]::Create()
$bytes = [System.IO.File]::ReadAllBytes($zip)
$hash = [System.BitConverter]::ToString($sha256Hasher.ComputeHash($bytes)).Replace("-", "").ToLower()
if ($Sha256 -ne "" -and $hash -ne $Sha256) {
  throw "cargo-nextest hash mismatch: $hash"
}

Expand-Archive -Path $zip -DestinationPath $dest -Force
