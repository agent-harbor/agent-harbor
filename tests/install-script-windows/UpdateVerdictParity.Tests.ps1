# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words Authenticode Ekus pscustomobject
#
# windows_update_verdict_parity (BPP-M2u row (f); specs/Packaging.md,
# "Windows Updates", "Verification: exactly as the install script's step 6"):
# install/install.ps1 and ah-update-helper give the same verdicts, with the
# same reason texts, on one fixture set:
#   - SHA256SUMS texts (crates/ah-windows-updater/tests/fixtures/sha256sums/):
#     ConvertFrom-AhSha256Sums then Select-AhRelease -RequestedVersion latest,
#     against `ah-update-helper verdict sums`;
#   - version pairs: Compare-AhVersion against `verdict compare`;
#   - signature facts: Get-AhSignatureVerdict against the expected verdicts the
#     helper's own tests check (tests/verdict_fixtures.rs reads the same file);
#   - on Windows only, real signed files: Get-AuthenticodeSignature with
#     Get-AhSignatureVerdict against `verdict signature` (WinVerifyTrust): a
#     valid timestamped signature, one by an untrusted certificate, by another
#     O=, without the identity EKU, without a timestamp, a file changed after
#     signing, and an unsigned file.
#
# Run: AH_UPDATE_HELPER=<path to ah-update-helper[.exe]> and Pester 5
# (`just test-windows-update-verdict-parity`, which builds the helper).
# install.ps1's own run (run-tests.ps1) leaves this file out: it needs the
# helper binary.
#
# Mock justification: none on Windows. The signature-fact cases build
# signature objects carrying real X509Certificate2 certificates (as
# Install.Tests.ps1 does), because Get-AuthenticodeSignature cannot report
# every status on demand; the real-file cases below are the unmocked
# counterpart. The real-file cases sign PowerShell scripts, not MSIs:
# Set-AuthenticodeSignature signs both through the same subject interface
# package and WinVerifyTrust verifies both the same way, and the end-to-end
# test (tests/windows-msi-update-e2e/run.ps1) verifies real MSIs. They need
# a test root trusted machine-wide, which the test adds to LocalMachine\Root
# and removes again, and the DigiCert timestamp server
# (scripts/sign-windows-local.sh uses the same one).
#
# Known difference, deliberate: a file whose only signature is in a Windows
# catalog (no embedded signature) is Valid to Get-AuthenticodeSignature and
# NotSigned to the helper, which verifies the file's embedded signature only.
# Every MSI and binary Agent Harbor publishes carries an embedded signature.

# The cases are generated from the fixture file, so it is read at discovery.
BeforeDiscovery {
    $Expected = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '../../crates/ah-windows-updater/tests/fixtures/expected-verdicts.json') | ConvertFrom-Json
}

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
    . (Join-Path $script:RepoRoot 'install/install.ps1')
    $script:Helper = $env:AH_UPDATE_HELPER
    if (-not $script:Helper -or -not (Test-Path -LiteralPath $script:Helper)) {
        throw 'AH_UPDATE_HELPER must name a built ah-update-helper (just test-windows-update-verdict-parity builds it)'
    }
    $script:FixtureDir = Join-Path $script:RepoRoot 'crates/ah-windows-updater/tests/fixtures'
    $script:Expected = Get-Content -Raw -LiteralPath (Join-Path $script:FixtureDir 'expected-verdicts.json') | ConvertFrom-Json

    function Invoke-Helper {
        $out = & $script:Helper @args
        if ($LASTEXITCODE -ne 0) { throw "ah-update-helper $($args -join ' ') exited $LASTEXITCODE" }
        $out
    }

    # install.ps1's verdict on a SHA256SUMS file, in the helper's JSON shape.
    function Get-ScriptSumsVerdict {
        param([string] $Path, [string] $Arch)
        try {
            $sums = ConvertFrom-AhSha256Sums -Text ([IO.File]::ReadAllText($Path))
            $r = Select-AhRelease -Sums $sums -Architecture $Arch -RequestedVersion 'latest'
            [pscustomobject]@{ ok = $true; reason = ''; fileName = $r.FileName; version = $r.Version; hash = $r.Hash }
        } catch {
            [pscustomobject]@{ ok = $false; reason = "$($_.Exception.Message)"; fileName = $null; version = $null; hash = $null }
        }
    }

    function New-FactCertificate {
        param([string] $Subject, [string[]] $Ekus)
        $key = [System.Security.Cryptography.RSA]::Create(2048)
        $req = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new(
            $Subject, $key, [System.Security.Cryptography.HashAlgorithmName]::SHA256,
            [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        if ($Ekus.Count -gt 0) {
            $oids = [System.Security.Cryptography.OidCollection]::new()
            foreach ($e in $Ekus) { [void] $oids.Add([System.Security.Cryptography.Oid]::new($e)) }
            $req.CertificateExtensions.Add([System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false))
        }
        $now = [DateTimeOffset]::UtcNow
        $req.CreateSelfSigned($now.AddDays(-1), $now.AddDays(3))
    }
}

Describe 'SHA256SUMS: install.ps1 and the helper agree' {
    It '<file> for <arch>' -ForEach @($Expected.sums | ForEach-Object { @{ file = $_.file; arch = $_.arch; want = $_ } }) {
        $path = Join-Path $script:FixtureDir "sha256sums/$file"
        $ps = Get-ScriptSumsVerdict -Path $path -Arch $arch
        $helper = Invoke-Helper verdict sums --file $path --arch $arch | ConvertFrom-Json
        $ps.ok | Should -Be $want.ok
        $helper.ok | Should -Be $want.ok
        $ps.reason | Should -BeExactly $(if ($want.ok) { '' } else { $want.reason })
        $helper.reason | Should -BeExactly $ps.reason
        if ($want.ok) {
            $ps.version | Should -BeExactly $want.version
            $helper.version | Should -BeExactly $ps.version
            $helper.fileName | Should -BeExactly $ps.fileName
            $helper.hash | Should -BeExactly $ps.hash
        }
    }
}

Describe 'Compare-AhVersion and the helper agree' {
    It '<left> vs <right>' -ForEach @($Expected.compare | ForEach-Object { @{ left = $_.left; right = $_.right; want = $_.result } }) {
        Compare-AhVersion -Left $left -Right $right | Should -Be $want
        [int] (Invoke-Helper verdict compare $left $right) | Should -Be $want
    }
}

Describe 'Get-AhSignatureVerdict gives the expected verdict on each signature fact' {
    It '<name>' -ForEach @($Expected.signature | ForEach-Object { @{ name = $_.name; case = $_ } }) {
        $signer = if ($null -ne $case.subject) { New-FactCertificate -Subject $case.subject -Ekus @($case.ekus) } else { $null }
        $ts = if ($case.timestamped) { New-FactCertificate -Subject 'CN=Test TSA' -Ekus @('1.3.6.1.5.5.7.3.8') } else { $null }
        $sig = if ($case.status -eq 'NotSigned' -and $null -eq $signer) { $null } else {
            [pscustomobject]@{ Status = $case.status; SignerCertificate = $signer; TimeStamperCertificate = $ts }
        }
        if ($case.status -eq 'NotSigned') { $sig = [pscustomobject]@{ Status = 'NotSigned'; SignerCertificate = $null; TimeStamperCertificate = $null } }
        $v = Get-AhSignatureVerdict -Signature $sig -Organization $case.organization -IdentityEku $case.identityEku -NoEkuCheck:([bool] $case.noEkuCheck)
        $v.Ok | Should -Be $case.ok
        $v.Reason | Should -BeExactly $case.reason
    }
}

Describe 'Signed files: Get-AuthenticodeSignature and WinVerifyTrust agree' -Skip:(-not $IsWindows) {
    BeforeAll {
        $script:Org = 'Agent Harbor Parity Test'
        $script:Eku = '1.3.6.1.4.1.311.97.990002.1'
        $script:Dir = Join-Path $TestDrive 'signed'
        New-Item -ItemType Directory -Path $script:Dir | Out-Null
        # Certificates with ephemeral keys: New-SelfSignedCertificate needs
        # the user's key store, which a non-interactive session (a CI
        # runner, ssh) may not open (NTE_PERM).
        function New-SigningCertificate([string] $Subject, [string[]] $Ekus) {
            $c = New-FactCertificate -Subject $Subject -Ekus $Ekus
            [System.Security.Cryptography.X509Certificates.X509Certificate2]::new(
                $c.Export('Pfx', 'parity'), 'parity',
                [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet)
        }
        $codeSigning = '1.3.6.1.5.5.7.3.3'
        $script:Trusted = New-SigningCertificate "CN=$script:Org, O=$script:Org, C=US" @($codeSigning, $script:Eku)
        $script:NoEku = New-SigningCertificate "CN=$script:Org NoEku, O=$script:Org, C=US" @($codeSigning)
        $script:Other = New-SigningCertificate 'CN=Someone Else, O=Someone Else LLC, C=US' @($codeSigning, $script:Eku)
        $script:Untrusted = New-SigningCertificate "CN=$script:Org Untrusted, O=$script:Org, C=US" @($codeSigning, $script:Eku)
        # Trust the self-signed certificates (each is its own root), all but
        # the untrusted one, for the duration of the test.
        $script:RootStore = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
        $script:RootStore.Open('ReadWrite')
        foreach ($c in $script:Trusted, $script:NoEku, $script:Other) { $script:RootStore.Add($c) }

        function New-Signed {
            param([string] $Name, $Cert, [switch] $NoTimestamp)
            $p = Join-Path $script:Dir "$Name.ps1"
            Set-Content -LiteralPath $p -Value "Write-Output '$Name'" -Encoding utf8
            if ($null -ne $Cert) {
                $sa = @{ FilePath = $p; Certificate = $Cert; HashAlgorithm = 'SHA256' }
                if (-not $NoTimestamp) { $sa.TimestampServer = 'http://timestamp.digicert.com' }
                $null = Set-AuthenticodeSignature @sa
            }
            $p
        }
        $script:Files = [ordered]@{
            valid       = New-Signed valid $script:Trusted
            untrusted   = New-Signed untrusted $script:Untrusted
            otherOrg    = New-Signed otherOrg $script:Other
            noEku       = New-Signed noEku $script:NoEku
            noTimestamp = New-Signed noTimestamp $script:Trusted -NoTimestamp
            unsigned    = New-Signed unsigned $null
        }
        $tampered = New-Signed tampered $script:Trusted
        (Get-Content -Raw -LiteralPath $tampered).Replace("'tampered'", "'tamperex'") | Set-Content -LiteralPath $tampered -NoNewline
        $script:Files.tampered = $tampered
    }
    AfterAll {
        foreach ($c in $script:Trusted, $script:NoEku, $script:Other) { if ($c) { $script:RootStore.Remove($c) } }
        $script:RootStore.Close()
    }

    It '<case>' -ForEach @(
        @{ case = 'valid'; ok = $true }, @{ case = 'untrusted'; ok = $false }, @{ case = 'otherOrg'; ok = $false },
        @{ case = 'noEku'; ok = $false }, @{ case = 'noTimestamp'; ok = $false }, @{ case = 'tampered'; ok = $false },
        @{ case = 'unsigned'; ok = $false }
    ) {
        $f = $script:Files[$case]
        $ps = Get-AhSignatureVerdict -Signature (Get-AuthenticodeSignature -LiteralPath $f) -Organization $script:Org -IdentityEku $script:Eku
        $helper = Invoke-Helper verdict signature --file $f --organization $script:Org --identity-eku $script:Eku | ConvertFrom-Json
        $ps.Ok | Should -Be $ok
        $helper.ok | Should -Be $ps.Ok
        $helper.reason | Should -BeExactly $ps.Reason
    }
}
