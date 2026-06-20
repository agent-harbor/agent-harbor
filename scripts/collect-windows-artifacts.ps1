# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the electron-builder Windows installers (.exe NSIS + .msi) into dist/.
# Runs after the build/sign steps, outside the reproducible env, so it is a
# standalone PowerShell script rather than a just target.
$ErrorActionPreference = "Stop"

$version = node -p "require('./electron-app/package.json').version"
$releaseDir = Join-Path "electron-app/release" $version
New-Item -ItemType Directory -Path dist -Force | Out-Null
if (-not (Test-Path $releaseDir)) {
  throw "Release directory not found: $releaseDir"
}
Get-ChildItem -Path $releaseDir -Recurse -File |
  Where-Object { $_.Extension -in @(".exe", ".msi") } |
  Copy-Item -Destination dist -Force
Write-Host "Collected Windows artifacts:"
Get-ChildItem dist
