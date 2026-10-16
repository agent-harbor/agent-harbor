# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the electron-builder Windows installers (.exe NSIS + .msi) into dist/.
# Runs after the build/sign steps, outside the reproducible env, so it is a
# standalone PowerShell script rather than a just target.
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
Get-ChildItem -Path $releaseDir -Recurse -File |
  Where-Object { $_.Extension -in @(".exe", ".msi") } |
  Copy-Item -Destination dist -Force
Write-Host "Collected Windows artifacts:"
Get-ChildItem dist
