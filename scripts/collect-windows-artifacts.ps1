# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the electron-builder Windows installers (.msi) into dist/. The MSI is
# the only Windows installer (specs/Packaging.md, Windows Packaging); no NSIS
# "* Setup *.exe" is built, and one left in a release directory is not
# collected.
# Runs after the build/sign steps, outside the reproducible env, so it is a
# standalone PowerShell script rather than a just target.
#
# Only the installers at the top level of electron-app/release/<version>/ are
# collected: "*.msi". That directory also holds the
# unpacked apps (win-unpacked/, win-arm64-unpacked/), whose internal .exe files
# a recursive copy once published as loose release assets
# (issues/2026-11-12-the-windows-release-uploads-every-exe-under-the-electron-release-directory-including-unpacked-app-internals.org).
# The release job uploads dist/* as it is, so the script then refuses a dist/
# that holds anything but those installers.
$ErrorActionPreference = "Stop"

# PowerShell's own JSON parser, not `node`: this runs outside the dev
# environment, and the Windows release VM has no node on PATH (the v0.6.10
# release built and verified its installers, then failed here with "The term
# 'node' is not recognized").
$version = (Get-Content -Raw -Path "electron-app/package.json" | ConvertFrom-Json).version
if (-not $version) {
  throw "electron-app/package.json has no version"
}
$releaseDir = Join-Path "electron-app/release" $version
New-Item -ItemType Directory -Path dist -Force | Out-Null
if (-not (Test-Path $releaseDir)) {
  throw "Release directory not found: $releaseDir"
}

# electron-builder names the MSI "<productName> <version>[ <arch>].msi":
# electron-builder.yml sets no artifactName.
function Test-WindowsInstallerName {
  param([string] $Name)
  $Name -like "*.msi"
}

$installers = @(Get-ChildItem -LiteralPath $releaseDir -File |
    Where-Object { Test-WindowsInstallerName $_.Name })
if ($installers.Count -eq 0) {
  throw "No installer (*.msi) at the top level of $releaseDir"
}
$installers | Copy-Item -Destination dist -Force

$stray = @(Get-ChildItem -LiteralPath dist -Force |
    Where-Object { $_.PSIsContainer -or -not (Test-WindowsInstallerName $_.Name) })
if ($stray.Count -gt 0) {
  throw "dist/ holds files that are not Windows installers, which the release would upload: $(($stray | ForEach-Object { $_.Name }) -join ', ')"
}
Write-Host "Collected Windows artifacts:"
Get-ChildItem dist
