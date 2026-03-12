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

function Test-Command {
  param([string]$Name)
  $null -ne (Get-Command $Name -ErrorAction SilentlyContinue)
}

function Ensure-WingetPackage {
  param(
    [string]$Id,
    [string]$CommandName
  )

  if (Test-Command $CommandName) {
    Write-Host "OK: $CommandName found in PATH"
    return
  }

  Write-Host "Installing $Id via winget..."
  winget install --id $Id -e --source winget
}

Ensure-WingetPackage -Id "Microsoft.VisualStudio.2022.BuildTools" -CommandName "vswhere"
Ensure-WingetPackage -Id "Ninja-build.Ninja" -CommandName "ninja"
Ensure-WingetPackage -Id "OpenJS.NodeJS" -CommandName "node"
Ensure-WingetPackage -Id "Rustlang.Rustup" -CommandName "rustup"

$versionsPath = Join-Path $PSScriptRoot "windows-devenv\\toolchain-versions.env"
if (-not (Test-Path $versionsPath)) {
  $versionsPath = Join-Path $PSScriptRoot "toolchain-versions.env"
}
$versions = Get-Versions -Path $versionsPath
$rustVersion = $versions["RUST_VERSION"]
$nextestVersion = $versions["CARGO_NEXTEST_VERSION"]
$nextestTarget = Get-HostTarget
$nextestHashKey = "CARGO_NEXTEST_SHA256_" + $nextestTarget.Replace("-", "_").ToUpper()
$nextestSha = ""
if ($versions.ContainsKey($nextestHashKey)) {
  $nextestSha = $versions[$nextestHashKey]
}

Write-Host "Ensuring Rust toolchain $rustVersion ..."
rustup toolchain install $rustVersion
rustup default $rustVersion

Write-Host "Installing just via cargo..."
& powershell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install-just.ps1" `
  -CargoHome (Join-Path $env:USERPROFILE ".cargo") `
  -InstallRoot (Join-Path $env:USERPROFILE ".cargo")

Write-Host "Installing cargo-nextest..."
& powershell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install-cargo-nextest.ps1" `
  -DestinationDir (Join-Path $env:USERPROFILE ".cargo\\bin") `
  -Version $nextestVersion `
  -Target $nextestTarget `
  -Sha256 $nextestSha

Write-Host "Done. Verify with: rustc --version; cargo --version; node --version; ninja --version; just --version; cargo-nextest --version"
