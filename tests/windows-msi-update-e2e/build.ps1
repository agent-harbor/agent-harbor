# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words Authenticode LASTEXITCODE MSIRESTARTMANAGERCONTROL msvc pfx PFX tsc untimestamped

<#
.SYNOPSIS
Builds the N and N+1 MSIs of windows_msi_update_e2e (run.ps1) from one CLI
build, signed with the test's development certificate.

.DESCRIPTION
What the updater test needs of the product, and nothing it does not:

  1. One Cargo build of ah-update-helper.exe with the `e2e-test-identity`
     feature (it trusts the test certificate's O= and identity EKU instead of
     Agent Harbor's, read at build time from
     AH_UPDATE_HELPER_TEST_ORGANIZATION and AH_UPDATE_HELPER_TEST_IDENTITY_EKU)
     and the local feed (AH_WINDOWS_UPDATE_FEED, an http://127.0.0.1 URL that
     crates/ah-windows-updater/src/feed.rs allows for this test only), of
     ah_msi_guard.dll, and of ah-mcp-connector.exe, the long-running process
     the test runs from the installation's resources\cli (see run.ps1's
     header for why it stands in for a session). The binaries land in
     target\x86_64-pc-windows-msvc\release, where electron-builder.yml takes
     them from; the CLI binaries this test does not need (ah.exe and the
     rest) are left out, and electron-builder skips an absent extraResources
     source.
  2. The JavaScript the package carries: the workspace install, the ah-lib
     compile and its runtime staging (beforePack refuses a build without
     them), and electron-app's `build:dev`.
  3. electron-builder twice, the same tree with two versions
     (--config.extraMetadata.version), through electron-app's own
     configuration, so the MSIs carry the real WiX hook (msiProject.cjs: the
     package guard, MSIRESTARTMANAGERCONTROL=Disable, ARPINSTALLLOCATION).

Signing. electron-builder's hook (customSign.cjs) signs through
scripts/sign-windows-local.sh, whose development-certificate mode loads the
PFX with Get-PfxCertificate, which needs the user's key store; a
non-interactive session (ssh, a service account) cannot open it ("Access
denied", NTE_PERM). So this script runs electron-builder with no signing
credentials (the hook then signs nothing) and signs the two files the
updater verifies itself, with a certificate loaded with
X509KeyStorageFlags.EphemeralKeySet: ah-update-helper.exe before it is
packed (`stage` verifies the copy it makes), and each MSI after it is built
(`apply` verifies the download). Both carry an RFC 3161 timestamp from the
timestamp server scripts/sign-windows-local.sh uses, because the helper
refuses an untimestamped signature.

Writes <OutDir>\AgentHarbor-<version>-x64.msi for both versions.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $RepoRoot,
    [Parameter(Mandatory)] [string] $OutDir,
    [Parameter(Mandatory)] [string] $Feed,
    [Parameter(Mandatory)] [string] $Organization,
    [Parameter(Mandatory)] [string] $IdentityEku,
    [Parameter(Mandatory)] [string] $SigningPfx,
    [Parameter(Mandatory)] [string] $VersionN,
    [Parameter(Mandatory)] [string] $VersionN1,
    # The commit stamped into the packaged app when the tree is not a git
    # checkout (electron-app/build-resources/source-revision.cjs).
    [string] $SourceRevision = '',
    # Which steps to run; the default runs them all.
    [ValidateSet('cargo', 'js', 'msi')] [string[]] $Steps = @('cargo', 'js', 'msi')
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'common.ps1')

$RepoRoot = (Resolve-Path -LiteralPath $RepoRoot).Path
$Triple = 'x86_64-pc-windows-msvc'
# electron-builder.yml reads the CLI binaries from this repository's target\
# tree, so the build writes there whatever CARGO_TARGET_DIR says.
$ReleaseDir = Join-Path $RepoRoot "target\$Triple\release"
$Yarn = Join-Path $RepoRoot '.yarn\releases\yarn-4.13.0.cjs'
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

function Invoke-Checked {
    param([string] $What, [scriptblock] $Block)
    Write-E2eLog "build: $What"
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "build: $What failed (exit $LASTEXITCODE)" }
}

# python3, python, or the py launcher: whichever runs a Python 3.
function Get-PythonCommand {
    foreach ($c in @(@('python3'), @('python'), @('py', '-3'))) {
        $exe = Get-Command $c[0] -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $exe) { continue }
        $rest = @($c | Select-Object -Skip 1)
        $v = & $exe.Source @rest -c 'import sys; print(sys.version_info[0])' 2>$null
        if ($LASTEXITCODE -eq 0 -and "$v".Trim() -eq '3') { return , (@($exe.Source) + $rest) }
    }
    throw 'build: no Python 3 (python3, python or py -3) is on PATH'
}

$pfxPassword = $env:AH_E2E_SIGNING_PFX_PASSWORD
if (-not $pfxPassword) { throw 'build: AH_E2E_SIGNING_PFX_PASSWORD must hold the password of -SigningPfx' }
$signer = Import-E2eSigningCertificate -Path $SigningPfx -Password $pfxPassword

if ('cargo' -in $Steps) {
    $env:AH_WINDOWS_UPDATE_FEED = $Feed
    $env:AH_UPDATE_HELPER_TEST_ORGANIZATION = $Organization
    $env:AH_UPDATE_HELPER_TEST_IDENTITY_EKU = $IdentityEku
    $env:CARGO_TARGET_DIR = Join-Path $RepoRoot 'target'
    Push-Location $RepoRoot
    try {
        Invoke-Checked 'cargo build (helper with the test identity, guard, connector)' {
            cargo build --locked --release --target $Triple `
                --package ah-windows-updater --features ah-windows-updater/e2e-test-identity `
                --package ah-msi-guard --package ah-mcp-connector
        }
    } finally { Pop-Location }
    $helper = Join-Path $ReleaseDir 'ah-update-helper.exe'
    $feedOut = (& $helper check --print-feed | Out-String).Trim()
    if ($feedOut -ne $Feed) { throw "build: $helper reports the feed '$feedOut', not '$Feed'" }
    Set-E2eSignature -Path $helper -Certificate $signer
}

if ('js' -in $Steps) {
    $python = Get-PythonCommand
    Push-Location $RepoRoot
    try {
        Invoke-Checked 'yarn install --immutable' { node $Yarn install --immutable }
        # just build-loop-driver: the SDK packages and ah-lib, compiled.
        foreach ($dir in 'js-libs/rest-client', 'js-libs/sse-client', 'js-libs/milestones-file', 'js-libs/sdk',
            'js-libs/embed-protocol', 'packages/workflow-sdk', 'ah-lib', 'packages/loop-driver') {
            Push-Location (Join-Path $RepoRoot $dir)
            try { Invoke-Checked "tsc in $dir" { node (Join-Path $RepoRoot 'node_modules/typescript/bin/tsc') } }
            finally { Pop-Location }
        }
        # just stage-ah-lib-runtime.
        $pyExe = $python[0]; $pyArgs = @($python | Select-Object -Skip 1)
        Invoke-Checked 'stage-ah-lib-runtime.py' {
            & $pyExe @pyArgs (Join-Path $RepoRoot 'scripts/stage-ah-lib-runtime.py') --dest (Join-Path $RepoRoot 'target/ah-lib-runtime')
        }
        Push-Location (Join-Path $RepoRoot 'electron-app')
        try { Invoke-Checked 'electron-app build:dev' { node $Yarn build:dev } }
        finally { Pop-Location }
    } finally { Pop-Location }
}

if ('msi' -in $Steps) {
    $guard = Join-Path $ReleaseDir 'ah_msi_guard.dll'
    if (-not (Test-Path -LiteralPath $guard)) { throw "build: $guard is missing; run the cargo step" }
    # No signing credentials reach electron-builder: its hook then signs
    # nothing, and the two files the updater verifies are signed here.
    $saved = @{}
    foreach ($v in 'WIN_CSC_LINK', 'WIN_CSC_KEY_PASSWORD', 'CSC_LINK', 'CSC_KEY_PASSWORD', 'AZURE_CODE_SIGNING_ENDPOINT', 'AH_WINDOWS_SIGNING_REQUIRED') {
        $saved[$v] = [Environment]::GetEnvironmentVariable($v, 'Process')
        [Environment]::SetEnvironmentVariable($v, $null, 'Process')
    }
    $env:AH_MSI_GUARD_DLL = $guard
    if ($SourceRevision) { $env:AH_SOURCE_REVISION = $SourceRevision }
    try {
        foreach ($version in $VersionN, $VersionN1) {
            $buildOut = Join-Path $OutDir "electron-builder-$version"
            if (Test-Path -LiteralPath $buildOut) { Remove-Item -LiteralPath $buildOut -Recurse -Force }
            Push-Location (Join-Path $RepoRoot 'electron-app')
            try {
                Invoke-Checked "electron-builder $version" {
                    node $Yarn electron-builder --publish never --win msi --x64 `
                        "--config.extraMetadata.version=$version" "--config.directories.output=$buildOut"
                }
            } finally { Pop-Location }
            $msi = @(Get-ChildItem -LiteralPath $buildOut -Filter '*.msi' -File)
            if ($msi.Count -ne 1) { throw "build: electron-builder $version made $($msi.Count) MSIs in $buildOut" }
            $props = Get-E2eMsiProperties -Path $msi[0].FullName
            $want = "$version"
            if (-not ($props.ProductVersion -eq $want -or $props.ProductVersion -like "$want.*")) {
                throw "build: $($msi[0].FullName) has ProductVersion $($props.ProductVersion), not $version"
            }
            $dest = Join-Path $OutDir "AgentHarbor-$version-x64.msi"
            Copy-Item -LiteralPath $msi[0].FullName -Destination $dest -Force
            Set-E2eSignature -Path $dest -Certificate $signer
            Write-E2eLog "build: $dest (ProductVersion $($props.ProductVersion), UpgradeCode $($props.UpgradeCode))"
        }
    } finally {
        foreach ($v in $saved.Keys) { [Environment]::SetEnvironmentVariable($v, $saved[$v], 'Process') }
    }
}
