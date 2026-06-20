# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Ensure the MSVC build tools + Windows 11 SDK needed by the native crates are
# present on the GitHub-hosted windows-latest runner. This runs BEFORE the
# reproducible DIY env is bootstrapped (it provisions the system toolchain that
# env.ps1 then locates), so it stays a standalone PowerShell script rather than a
# just target.
$ErrorActionPreference = "Stop"

$programFilesX86 = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)
$vsInstaller = Join-Path $programFilesX86 "Microsoft Visual Studio\Installer\vs_installer.exe"
$vswhere = Join-Path $programFilesX86 "Microsoft Visual Studio\Installer\vswhere.exe"
$installPath = (& $vswhere -products * -format json | ConvertFrom-Json | Select-Object -First 1).installationPath
$args = "modify --installPath `"$installPath`" --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.Windows11SDK.26100 --passive --wait --norestart --includeRecommended"
$proc = Start-Process -FilePath $vsInstaller -ArgumentList $args -Wait -PassThru -NoNewWindow
Write-Host "VS Installer exited with code: $($proc.ExitCode)"
