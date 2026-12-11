# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Runs the Windows install script's Pester tests (this directory) with the
# pinned Pester 5 module the dev shell exports as AH_PESTER_MODULE
# (nix/pester.nix). Exits non-zero when a test fails.
#   pwsh -NoProfile -NonInteractive -File tests/install-script-windows/run-tests.ps1
$ErrorActionPreference = 'Stop'
if (-not $env:AH_PESTER_MODULE -or -not (Test-Path -LiteralPath $env:AH_PESTER_MODULE)) {
    Write-Host 'AH_PESTER_MODULE is not set to Pester.psd1: enter the dev shell (nix/pester.nix), or run'
    Write-Host '  AH_PESTER_MODULE="$(nix build --no-link --print-out-paths --impure --expr ''import ./nix/pester.nix { pkgs = import <nixpkgs> {}; }'')/Pester.psd1"'
    exit 1
}
Import-Module -Name $env:AH_PESTER_MODULE -MinimumVersion 5.7.1 -Force
$config = New-PesterConfiguration
$config.Run.Path = $PSScriptRoot
# UpdateVerdictParity.Tests.ps1 needs a built ah-update-helper: it runs from
# `just test-windows-update-verdict-parity`.
$config.Run.ExcludePath = @(Join-Path $PSScriptRoot 'UpdateVerdictParity.Tests.ps1')
$config.Run.Exit = $true
$config.Output.Verbosity = if ($env:AH_PESTER_VERBOSITY) { $env:AH_PESTER_VERBOSITY } else { 'Normal' }
Invoke-Pester -Configuration $config
