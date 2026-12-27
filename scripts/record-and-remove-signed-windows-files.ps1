# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# A release dry run's signed Windows files leave a record and nothing else
# (specs/Packaging.md, "What a dry run may write"): writes the checksum of
# every MSI the build made and the result of the signature check (SIGNATURES,
# a step outcome) to -Record, then deletes dist/ and electron-app/release,
# where electron-builder writes the MSI and the signed unpacked app and which
# collect-windows-artifacts.ps1 only copies from. The files are deleted even
# when the record cannot be written. Runs outside the dev environment, like
# collect-windows-artifacts.ps1.
param([Parameter(Mandatory = $true)][string] $Record)
$ErrorActionPreference = "Stop"

$signed = @("dist", "electron-app/release")
try {
  New-Item -ItemType Directory -Path $Record -Force | Out-Null
  $outcome = if ($env:SIGNATURES) { $env:SIGNATURES } else { "not run" }
  @("commit: $env:GITHUB_SHA", "signature check: $outcome") |
    Set-Content -LiteralPath (Join-Path $Record "verification.txt") -Encoding ascii
  # Only where the MSIs are: the unpacked app's paths can be too long to walk.
  @(Get-ChildItem -Path "dist/*.msi", "electron-app/release/*/*.msi" -File -ErrorAction SilentlyContinue) |
    ForEach-Object { "$((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant())  $($_.Name)" } |
    Sort-Object -Unique |
    Set-Content -LiteralPath (Join-Path $Record "SHA256SUMS") -Encoding ascii
} finally {
  $kept = @()
  foreach ($path in $signed) {
    # Retried: a virus scanner may still hold a file that was just signed.
    foreach ($attempt in 1..4) {
      if (-not (Test-Path -LiteralPath $path)) { break }
      if ($attempt -gt 1) { Start-Sleep -Seconds 10 }
      Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction Continue
    }
    if (Test-Path -LiteralPath $path) { $kept += $path }
  }
}
if ($kept.Count -gt 0) {
  throw "signed files are still on the runner: $($kept -join ', ')"
}
Get-Content -LiteralPath (Join-Path $Record "verification.txt")
