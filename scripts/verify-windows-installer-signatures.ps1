# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# After signing, every Windows installer a release publishes must carry a
# Valid, timestamped Authenticode signature, or the release job fails
# (specs/Packaging.md, Windows Packaging, Code Signing; IS-M11). Checks the
# top-level installers in a directory (electron-builder's "Agent Harbor
# <ver>.msi", "Agent Harbor <ver> arm64.msi" and "Agent Harbor Setup <ver>.exe")
# and writes signed=true to $GITHUB_OUTPUT when all pass.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-windows-installer-signatures.ps1 -Directory dist
#
# Dot-sourced (the Pester test in tests/install-script-windows), it defines
# Test-AhInstallerSignatures and runs nothing.
param([string] $Directory = 'dist')

# Get-AuthenticodeSignature, behind one function so the test can replace it.
function Get-AhInstallerSignature {
    param([string] $Path)
    Get-AuthenticodeSignature -LiteralPath $Path
}

# Returns the problems found: one line per installer that is not Valid and
# timestamped, or a line when there is no installer at all.
function Test-AhInstallerSignatures {
    param([string] $Directory)
    $installers = @(Get-ChildItem -LiteralPath $Directory -File | Where-Object { $_.Name -match '^Agent Harbor .*\.(msi|exe)$' })
    if ($installers.Count -eq 0) { return @("no installer (Agent Harbor *.msi or *.exe) in $Directory") }
    $problems = @()
    foreach ($f in $installers) {
        $sig = Get-AhInstallerSignature -Path $f.FullName
        if ($null -eq $sig -or "$($sig.Status)" -ne 'Valid') {
            $problems += "$($f.Name): $(if ($sig) { $sig.Status } else { 'no signature' })"
        } elseif ($null -eq $sig.TimeStamperCertificate) {
            $problems += "$($f.Name): Valid but not timestamped"
        } else {
            Write-Host "Valid, timestamped: $($f.Name) (signer $($sig.SignerCertificate.Subject))"
        }
    }
    $problems
}

if ($MyInvocation.InvocationName -ne '.') {
    $problems = @(Test-AhInstallerSignatures -Directory $Directory)
    if ($problems.Count -gt 0) {
        foreach ($p in $problems) { Write-Host "::error::$p" }
        exit 1
    }
    if ($env:GITHUB_OUTPUT) { Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value 'signed=true' }
}
