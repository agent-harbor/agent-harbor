# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words pfx PFX

<#
.SYNOPSIS
Builds what windows_uac_update copies into its VM: the 0.6.900 and 0.6.901
MSIs and the public part of the throwaway certificate that signs them.

.DESCRIPTION
The same build as windows_msi_update_e2e (tests/windows-msi-update-e2e/
build.ps1: the helper with the e2e test identity and the local feed, the
JavaScript, electron-builder twice), signed with a certificate made here,
whose private key never leaves this directory. Nothing is trusted or
installed on the build machine: the VM trusts signer.cer for its run.

Writes to -OutDir: AgentHarbor-0.6.900-x64.msi, AgentHarbor-0.6.901-x64.msi,
signer.cer. The PFX stays under -OutDir\certs and is not part of the
artifact.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $OutDir,
    [string] $RepoRoot = (Join-Path $PSScriptRoot '../..'),
    [int] $Port = 47613,
    [string] $VersionN = '0.6.900',
    [string] $VersionN1 = '0.6.901',
    [string] $SourceRevision = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot '../windows-msi-update-e2e/common.ps1')

New-Item -ItemType Directory -Force -Path (Join-Path $OutDir 'certs') | Out-Null
$pfx = Join-Path $OutDir 'certs\signer.pfx'
New-E2eCertificatePfx -Subject "CN=$E2eOrganization, O=$E2eOrganization, C=US" -Ekus @($E2eCodeSigningEku, $E2eIdentityEku) -Path $pfx -Password $E2ePfxPassword
$env:AH_E2E_SIGNING_PFX_PASSWORD = $E2ePfxPassword
& (Join-Path $PSScriptRoot '../windows-msi-update-e2e/build.ps1') -RepoRoot $RepoRoot -OutDir $OutDir `
    -Feed "http://127.0.0.1:$Port/windows" -Organization $E2eOrganization -IdentityEku $E2eIdentityEku `
    -SigningPfx $pfx -VersionN $VersionN -VersionN1 $VersionN1 -SourceRevision $SourceRevision
$cert = Import-E2eSigningCertificate -Path $pfx -Password $E2ePfxPassword
[System.IO.File]::WriteAllBytes((Join-Path $OutDir 'signer.cer'), $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert))
Write-E2eLog "artifacts: $OutDir (signer $($cert.Subject), $($cert.Thumbprint))"
