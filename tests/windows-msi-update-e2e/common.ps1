# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words Authenticode Ekus Finalizers msiexec oids pfx PFX pscustomobject

# Functions build.ps1 and run.ps1 share: logging, the test certificates, and
# reading an MSI's properties. Dot-sourced.

function Write-E2eLog {
    param([string] $Text)
    $line = "[$([DateTime]::UtcNow.ToString('HH:mm:ss'))] $Text"
    Write-Host $line
    $logFile = Get-Variable -Name E2eLogFile -Scope Script -ValueOnly -ErrorAction SilentlyContinue
    if ($logFile) { Add-Content -LiteralPath $logFile -Value $line -Encoding utf8 }
}

# A self-signed code-signing certificate with an ephemeral key, exported to a
# PFX. New-SelfSignedCertificate and Get-PfxCertificate need the user's key
# store, which a non-interactive session (ssh, a CI runner's service
# account) cannot open (NTE_PERM); a key that never leaves the process signs
# fine (tests/install-script-windows/UpdateVerdictParity.Tests.ps1 does the
# same).
function New-E2eCertificatePfx {
    param(
        [Parameter(Mandatory)] [string] $Subject,
        [Parameter(Mandatory)] [string[]] $Ekus,
        [Parameter(Mandatory)] [string] $Path,
        [Parameter(Mandatory)] [string] $Password
    )
    $key = [System.Security.Cryptography.RSA]::Create(3072)
    try {
        $req = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new(
            $Subject, $key, [System.Security.Cryptography.HashAlgorithmName]::SHA256,
            [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        $oids = [System.Security.Cryptography.OidCollection]::new()
        foreach ($e in $Ekus) { [void] $oids.Add([System.Security.Cryptography.Oid]::new($e)) }
        $req.CertificateExtensions.Add([System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false))
        $req.CertificateExtensions.Add([System.Security.Cryptography.X509Certificates.X509BasicConstraintsExtension]::new($false, $false, 0, $true))
        $now = [DateTimeOffset]::UtcNow
        $cert = $req.CreateSelfSigned($now.AddDays(-1), $now.AddDays(7))
        [System.IO.File]::WriteAllBytes($Path, $cert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Pfx, $Password))
        $cert.Dispose()
    } finally { $key.Dispose() }
}

# Loads a PFX with its key kept in memory only (see New-E2eCertificatePfx).
function Import-E2eSigningCertificate {
    param([Parameter(Mandatory)] [string] $Path, [Parameter(Mandatory)] [string] $Password)
    [System.Security.Cryptography.X509Certificates.X509Certificate2]::new(
        [System.IO.File]::ReadAllBytes($Path), $Password,
        [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet)
}

# The timestamp server scripts/sign-windows-local.sh uses for the
# development certificate.
$script:E2eTimestampServer = 'http://timestamp.digicert.com'

# Signs a file (an .exe or an MSI) with SHA-256 and a timestamp; throws
# unless it was signed. A test root may not be trusted yet when this runs,
# so the status is not checked here; run.ps1 checks the verdicts.
function Set-E2eSignature {
    param([Parameter(Mandatory)] [string] $Path, [Parameter(Mandatory)] $Certificate)
    $last = $null
    # The public timestamp server occasionally fails a request; three tries.
    foreach ($try in 1..3) {
        $r = Set-AuthenticodeSignature -LiteralPath $Path -Certificate $Certificate -HashAlgorithm SHA256 -TimestampServer $script:E2eTimestampServer
        if ($null -ne $r.SignerCertificate -and $null -ne $r.TimeStamperCertificate) { return }
        $last = "$($r.Status) $($r.StatusMessage)"
        Start-Sleep -Seconds (5 * $try)
    }
    throw "Set-E2eSignature: $Path was not signed with a timestamp: $last"
}

# ProductVersion, UpgradeCode, ProductCode and ProductName from an MSI's
# Property table, read through the Windows Installer automation interface
# with the database opened read-only.
# https://learn.microsoft.com/windows/win32/msi/installer-opendatabase
function Get-E2eMsiProperties {
    param([Parameter(Mandatory)] [string] $Path)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($Path, 0))
    $out = @{}
    try {
        foreach ($name in 'ProductVersion', 'UpgradeCode', 'ProductCode', 'ProductName') {
            $view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT ``Value`` FROM ``Property`` WHERE ``Property`` = '$name'"))
            [void] $view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null)
            $rec = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
            $out[$name] = if ($rec) { $rec.GetType().InvokeMember('StringData', 'GetProperty', $null, $rec, 1) } else { $null }
            [void] $view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null)
            if ($rec) { [void] [System.Runtime.InteropServices.Marshal]::FinalReleaseComObject($rec) }
            [void] [System.Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
        }
    } finally {
        [void] [System.Runtime.InteropServices.Marshal]::FinalReleaseComObject($db)
        [void] [System.Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer)
        [GC]::Collect(); [GC]::WaitForPendingFinalizers()
    }
    [pscustomobject] $out
}
