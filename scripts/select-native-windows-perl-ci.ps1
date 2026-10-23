# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Select a native Windows perl for the vendored OpenSSL build and export it as
# OPENSSL_SRC_PERL through $env:GITHUB_ENV.
#
# Why: since SDS2 (milestones/2026-10-16-Sensitive-Data-Sources.milestones.org)
# `ah-local-db` links SQLCipher with `libsqlite3-sys`'s
# `bundled-sqlcipher-vendored-openssl` feature on Windows, so every Windows
# Cargo build of the workspace compiles OpenSSL from source (`openssl-src`).
# OpenSSL's `Configure` for the MSVC targets needs a perl that produces Windows
# paths; the MSYS perl that Git for Windows puts at /usr/bin/perl is refused
# ("This perl implementation doesn't produce Windows like paths"). See
# https://github.com/openssl/openssl/blob/master/NOTES-WINDOWS.md and
# `openssl-src`, which runs `$OPENSSL_SRC_PERL`, else `$PERL`, else `perl`.
#
# A perl qualifies when it reports `$^O` = `MSWin32`. Candidates, in order: an
# already exported OPENSSL_SRC_PERL, Strawberry Perl's default location,
# Scoop's `perl` app (Strawberry Perl), then every perl.exe on PATH. A runner
# without one fails here with the remedy, instead of failing deep inside a
# build script.
#
# This script installs nothing. In CI the pinned, hash-checked Strawberry Perl
# comes from the `.github/actions/setup-strawberry-perl` composite action,
# which exports OPENSSL_SRC_PERL and then runs this script to verify it. A
# developer machine needs Strawberry Perl installed (C:\Strawberry, or Scoop's
# `perl`).

$ErrorActionPreference = "Stop"

function Test-NativePerl([string]$Candidate) {
  if (-not $Candidate -or -not (Test-Path -LiteralPath $Candidate -PathType Leaf)) {
    return $false
  }
  try {
    $os = & $Candidate -e 'print $^O' 2>$null
    return ($LASTEXITCODE -eq 0 -and $os -eq 'MSWin32')
  } catch {
    return $false
  }
}

$candidates = @()
if ($env:OPENSSL_SRC_PERL) { $candidates += $env:OPENSSL_SRC_PERL }
$candidates += 'C:\Strawberry\perl\bin\perl.exe'
if ($env:USERPROFILE) {
  $candidates += (Join-Path $env:USERPROFILE 'scoop\apps\perl\current\perl\bin\perl.exe')
}
$candidates += @(Get-Command perl.exe -All -CommandType Application -ErrorAction SilentlyContinue |
  ForEach-Object { $_.Source })

$selected = $candidates | Where-Object { Test-NativePerl $_ } | Select-Object -First 1
if (-not $selected) {
  Write-Host "::error::No native Windows perl (`$^O = MSWin32) on runner '$env:RUNNER_NAME'. The vendored OpenSSL that SQLCipher links on Windows needs one: run the .github/actions/setup-strawberry-perl action before this step (on a developer machine, install Strawberry Perl). Checked: $($candidates -join '; ')"
  exit 1
}

Write-Host "Using native perl for openssl-src: $selected"
if ($env:GITHUB_ENV) {
  "OPENSSL_SRC_PERL=$selected" | Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8
}
