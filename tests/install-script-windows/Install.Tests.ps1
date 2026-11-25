# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words NAVIMATICS Authenticode msiexec winfsp Ekus Lanman LASTEXITCODE oids pscustomobject
#
# Unit tests of the Windows install script, install/install.ps1 (IS-M11,
# milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org;
# specs/Packaging.md, "Windows Install Script"). Run with Pester 5 under pwsh
# on Linux: `just test-install-script-windows-unit`.
#
# The script is dot-sourced, which defines its functions and runs nothing.
#
# Mock justification. These tests run on Linux, where the Windows
# dependencies of the script do not exist, so each one sits behind one small
# function of the script (a seam), and only those seams are mocked:
#   - Get-AhSignature wraps Get-AuthenticodeSignature. Authenticode needs
#     Windows: the cmdlet does not exist in pwsh on Linux, and a real signature
#     needs a code-signing certificate that chains to a trusted root. The
#     mock returns signature objects carrying REAL X509Certificate2
#     certificates, made here with .NET's CertificateRequest with the subject
#     and enhanced key usages each case needs, so the script's own reading of
#     the certificate (the subject's O=, the EKU extension) runs for real.
#   - Get-AhWindowsBuild, Get-AhNativeArchitecture, Get-AhInstalledProducts,
#     Test-AhWinFsp and Get-AhNewSessionPath read the registry, which has no
#     provider on Linux.
#   - Invoke-AhMsiexec runs msiexec.exe; Invoke-AhVersionCommand runs the
#     installed ah.exe and oq.exe; neither exists on Linux.
#   - Invoke-AhWebRequest is the network: it serves fixture SHA256SUMS text
#     and fixture files, so no test reaches downloads.agent-harbor.com.
#   - Get-AhHostInfo, Test-AhRunningAsSystem, Test-AhInteractive,
#     Read-AhAnswer, Test-AhConsoleUtf8, Get-AhFreeBytes, Set-AhOwnerOnlyAcl,
#     Get-AhSecurityProtocol and Set-AhSecurityProtocol stand in for the
#     Windows host, the console and ServicePointManager.
# Get-FileHash runs for real against the fixture files, the temporary
# directory and the log are real files under Pester's TestDrive, and the
# "Under iex" cases run the unmodified script in a child pwsh with no mock
# at all. The unmocked counterpart of the rest is the Windows CI job against
# fixture MSIs that IS-M11 schedules (ci.yml verify-install-script-windows).
#
# Vacuity guard: "a fresh install" runs the whole flow with every check
# passing and reaches the mocked msiexec, so each refusal below, which uses
# the same set-up with one thing changed, cannot pass by failing earlier.

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
    $script:ScriptPath = Join-Path $script:RepoRoot 'install/install.ps1'
    . $script:ScriptPath

    # A test identity EKU, standing in for the durable identity EKU of Agent
    # Harbor's Artifact Signing account (unknown until the first signed
    # release; the script's constant is empty until then and refuses all).
    $script:TestEku = '1.3.6.1.4.1.311.97.990001.1'
    $AhPublisherIdentityEku = $script:TestEku

    function New-TestCertificate {
        param([string] $Subject, [string[]] $Ekus = @())
        $key = [System.Security.Cryptography.RSA]::Create(2048)
        $req = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new(
            $Subject, $key,
            [System.Security.Cryptography.HashAlgorithmName]::SHA256,
            [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        if ($Ekus.Count -gt 0) {
            $oids = [System.Security.Cryptography.OidCollection]::new()
            foreach ($e in $Ekus) { [void] $oids.Add([System.Security.Cryptography.Oid]::new($e)) }
            $req.CertificateExtensions.Add(
                [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false))
        }
        $now = [DateTimeOffset]::UtcNow
        return $req.CreateSelfSigned($now.AddDays(-1), $now.AddDays(3))
    }

    $script:CodeSigningEku = '1.3.6.1.5.5.7.3.3'
    $script:AhCert = New-TestCertificate -Subject 'CN=Schelling Point Labs Inc, O=Schelling Point Labs Inc, L=Wilmington, S=Delaware, C=US' -Ekus @($script:CodeSigningEku, $script:TestEku)
    $script:AhCertNoEku = New-TestCertificate -Subject 'CN=Schelling Point Labs Inc, O=Schelling Point Labs Inc, C=US' -Ekus @($script:CodeSigningEku)
    $script:OtherCert = New-TestCertificate -Subject 'CN=Mallory, O=Mallory Ltd, C=US' -Ekus @($script:CodeSigningEku, $script:TestEku)
    $script:WinFspCert = New-TestCertificate -Subject 'CN=NAVIMATICS LLC, O=NAVIMATICS LLC, L=KIRKLAND, S=Washington, C=US' -Ekus @($script:CodeSigningEku)
    $script:TsCert = New-TestCertificate -Subject 'CN=Test Timestamp, O=Test TSA' -Ekus @('1.3.6.1.5.5.7.3.8')

    function New-TestSignature {
        param([string] $Status = 'Valid', $Signer = $script:AhCert, [switch] $NoTimestamp)
        [pscustomobject]@{
            Status                 = $Status
            StatusMessage          = "Signature status $Status"
            SignerCertificate      = $Signer
            TimeStamperCertificate = $(if ($NoTimestamp) { $null } else { $script:TsCert })
        }
    }

    # The fixture MSI bytes and their real SHA-256.
    $script:FixtureDir = Join-Path $TestDrive 'fixtures'
    New-Item -ItemType Directory -Path $script:FixtureDir -Force | Out-Null
    $script:MsiFixture = Join-Path $script:FixtureDir 'agent-harbor.msi'
    [IO.File]::WriteAllBytes($script:MsiFixture, [Text.Encoding]::ASCII.GetBytes('fixture Agent Harbor MSI 0.7.0'))
    $script:MsiHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $script:MsiFixture).Hash.ToLowerInvariant()
    $script:WinFspFixture = Join-Path $script:FixtureDir 'winfsp.msi'
    [IO.File]::WriteAllBytes($script:WinFspFixture, [Text.Encoding]::ASCII.GetBytes('fixture WinFsp MSI'))
    $script:WinFspHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $script:WinFspFixture).Hash.ToLowerInvariant()
    $script:ArmHash = 'b' * 64

    function New-Sums {
        param([string] $Version = '0.7.0', [switch] $Arm64)
        $lines = @("$($script:MsiHash)  AgentHarbor-$Version-x64.msi")
        if ($Arm64) { $lines += "$($script:ArmHash)  AgentHarbor-$Version-arm64.msi" }
        ($lines -join "`n") + "`n"
    }

    function New-HttpError {
        param([int] $Status)
        $e = [System.Exception]::new("HTTP $Status")
        $e.Data['AhHttpStatus'] = $Status
        $e
    }

    # Mocks of a supported Windows 11 x64 host with nothing installed, WinFsp
    # present, a terminal, and the release 0.7.0 published. Each case changes
    # one thing.
    function Use-HappyHost {
        $script:Out = [System.Collections.Generic.List[string]]::new()
        $script:Sums = @{ 'latest' = (New-Sums); 'v0.7.0' = (New-Sums) }
        $script:Products = @()
        $script:ProductsAfter = @([pscustomobject]@{
                DisplayName = 'Agent Harbor'; DisplayVersion = '0.7.0'; Scope = 'User'
                WindowsInstaller = $true; InstallLocation = 'C:\Users\u\AppData\Local\Programs\Agent Harbor'
            })
        $script:ProductCalls = 0
        $script:LocalAppData = Join-Path $TestDrive ('lad-' + [guid]::NewGuid())
        New-Item -ItemType Directory -Path $script:LocalAppData | Out-Null
        # The script's constants, set in the calling block's scope (BeforeEach and
        # It share one), where the script's functions read them.
        Set-Variable -Name AhPublisherIdentityEku -Value $script:TestEku -Scope 1
        Set-Variable -Name AhRetryDelaySeconds -Value 0 -Scope 1

        Mock Write-AhHost { $script:Out.Add($Text) }
        Mock Get-AhHostInfo { [pscustomobject]@{ Edition = 'Desktop'; Version = [version]'5.1.22621.4391'; IsWindows = $true; LanguageMode = 'FullLanguage' } }
        Mock Test-AhRunningAsSystem { $false }
        Mock Get-AhWindowsBuild { [pscustomobject]@{ Build = 22631; ProductType = 'WinNT' } }
        Mock Get-AhNativeArchitecture { 'AMD64' }
        Mock Get-AhInstalledProducts {
            $script:ProductCalls++
            if ($script:ProductCalls -le 1) { $script:Products } else { $script:ProductsAfter }
        }
        Mock Test-AhWinFsp { $true }
        Mock Test-AhInteractive { $true }
        Mock Read-AhAnswer { 'y' }
        Mock Test-AhConsoleUtf8 { $true }
        Mock Get-AhFreeBytes { [long] 50GB }
        Mock Set-AhOwnerOnlyAcl { }
        Mock Get-AhLocalAppData { $script:LocalAppData }
        Mock Get-AhNewSessionPath { @('C:\Windows\system32') }
        Mock Get-AhSecurityProtocol { 48 }
        Mock Set-AhSecurityProtocol { }
        Mock Invoke-AhWebRequest {
            if ($Uri -match '/windows/(latest|v[^/]+)/SHA256SUMS$') {
                $key = $Matches[1]
                if ($script:Sums.ContainsKey($key)) { return $script:Sums[$key] }
                throw (New-HttpError 404)
            }
            if ($Uri -match 'winfsp-.*\.msi$') { Copy-Item -LiteralPath $script:WinFspFixture -Destination $OutFile; return }
            if ($Uri -match '/AgentHarbor-.*\.msi$') { Copy-Item -LiteralPath $script:MsiFixture -Destination $OutFile; return }
            throw (New-HttpError 404)
        }
        Mock Get-AhSignature {
            if ($Path -match 'winfsp') { New-TestSignature -Signer $script:WinFspCert } else { New-TestSignature }
        }
        Mock Invoke-AhMsiexec { 0 }
        Mock Invoke-AhVersionCommand {
            if ($Path -match 'ah\.exe$') { 'ah 0.7.0' } else { 'oq 0.7.0' }
        }
        # WinFsp's pinned hash is the fixture's, as the script's constant is
        # the real upstream MSI's.
        Set-Variable -Name AhWinFspSha256 -Value $script:WinFspHash -Scope 1
    }

    function Invoke-Install {
        param([string[]] $Arguments = @(), [hashtable] $Environment = @{})
        Invoke-AhInstall -Arguments $Arguments -Environment $Environment
    }

    function Get-OutText { $script:Out -join "`n" }
}

Describe 'Arguments and exit statuses' {
    It 'accepts each option' {
        $o = ConvertFrom-AhArguments -Arguments @('-Version', '0.7.0', '-Yes', '-DryRun', '-Verbose') -Environment @{}
        $o.Error | Should -BeNullOrEmpty
        $o.Version | Should -Be '0.7.0'
        $o.Yes | Should -BeTrue
        $o.DryRun | Should -BeTrue
        $o.VerboseOutput | Should -BeTrue
    }
    It 'accepts -NoConfirm as -Yes, -Version:<v>, and any case' {
        $o = ConvertFrom-AhArguments -Arguments @('-noconfirm', '-version:v0.7.0') -Environment @{}
        $o.Yes | Should -BeTrue
        $o.Version | Should -Be 'v0.7.0'
    }
    It 'defaults to latest with no prompts answered and no dry run' {
        $o = ConvertFrom-AhArguments -Arguments @() -Environment @{}
        $o.Version | Should -Be 'latest'
        $o.Yes | Should -BeFalse
        $o.DryRun | Should -BeFalse
    }
    It 'reads the AH_INSTALL_ environment variables' {
        $o = ConvertFrom-AhArguments -Arguments @() -Environment @{ AH_INSTALL_VERSION = '0.6.18'; AH_INSTALL_YES = 'true'; AH_INSTALL_DRY_RUN = 'true' }
        $o.Version | Should -Be '0.6.18'
        $o.Yes | Should -BeTrue
        $o.DryRun | Should -BeTrue
    }
    It 'does not read the bare POSIX names VERSION, NO_CONFIRM and DRY_RUN' {
        $o = ConvertFrom-AhArguments -Arguments @() -Environment @{ VERSION = '0.6.18'; NO_CONFIRM = 'true'; DRY_RUN = 'true' }
        $o.Version | Should -Be 'latest'
        $o.Yes | Should -BeFalse
        $o.DryRun | Should -BeFalse
    }
    It 'lets -Version override AH_INSTALL_VERSION' {
        (ConvertFrom-AhArguments -Arguments @('-Version', '0.7.0') -Environment @{ AH_INSTALL_VERSION = '0.6.18' }).Version | Should -Be '0.7.0'
    }
    It 'refuses <Arg> as an unknown argument' -ForEach @(
        @{ Arg = '--yes' }, @{ Arg = '--variant' }, @{ Arg = '--native' }, @{ Arg = '--auto' }, @{ Arg = '-Bogus' }, @{ Arg = 'stray' }
    ) {
        (ConvertFrom-AhArguments -Arguments @($Arg) -Environment @{}).Error | Should -Not -BeNullOrEmpty
    }
    It 'refuses -Version without a value' {
        (ConvertFrom-AhArguments -Arguments @('-Version') -Environment @{}).Error | Should -Not -BeNullOrEmpty
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'exits 2 with the usage and "Nothing was installed." on an unknown argument, before any check' {
            Invoke-Install -Arguments @('--variant', 'agent-harbor') | Should -Be 2
            Get-OutText | Should -Match 'Usage:'
            Get-OutText | Should -Match 'Nothing was installed\.'
            Should -Invoke Get-AhHostInfo -Times 0
            Should -Invoke Invoke-AhWebRequest -Times 0
        }
        It 'prints the usage, with the uninstall command, and exits 0 on -Help' {
            Invoke-Install -Arguments @('-Help') | Should -Be 0
            Get-OutText | Should -Match 'Usage:'
            Get-OutText | Should -Match 'msiexec /x'
            Should -Invoke Invoke-AhWebRequest -Times 0
        }
    }
}

Describe '-Version format check' {
    It 'accepts <V>' -ForEach @(@{ V = 'latest' }, @{ V = '0.7.0' }, @{ V = 'v0.7.0' }, @{ V = '0.7.0-rc.1' }, @{ V = '10.20.30' }) {
        Test-AhVersionFormat -Version $V | Should -BeTrue
    }
    It 'refuses <V>' -ForEach @(
        @{ V = '../x' }, @{ V = 'http://evil.example/x' }, @{ V = '0.7.0;calc' }, @{ V = '' }, @{ V = '0.7' },
        @{ V = 'v0.7.0/../../x' }, @{ V = '0.7.0 ' }, @{ V = 'LATEST1' }, @{ V = '0.7.0-' }
    ) {
        Test-AhVersionFormat -Version $V | Should -BeFalse
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'exits 2 on <V> without echoing it back, before any request' -ForEach @(@{ V = '../x' }, @{ V = '0.7.0;calc' }, @{ V = 'http://evil.example/x' }) {
            Invoke-Install -Arguments @('-Version', $V) | Should -Be 2
            Get-OutText | Should -Not -Match ([regex]::Escape($V))
            Get-OutText | Should -Match 'Nothing was installed\.'
            Should -Invoke Invoke-AhWebRequest -Times 0
        }
        It 'exits 2 on an invalid AH_INSTALL_VERSION' {
            Invoke-Install -Environment @{ AH_INSTALL_VERSION = '0.7.0;calc' } | Should -Be 2
        }
        It 'reads windows/v<version>/SHA256SUMS for -Version v0.7.0' {
            Invoke-Install -Arguments @('-Version', 'v0.7.0', '-Yes') | Should -Be 0
            Should -Invoke Invoke-AhWebRequest -ParameterFilter { $Uri -eq 'https://downloads.agent-harbor.com/windows/v0.7.0/SHA256SUMS' }
            Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $Uri -like '*/latest/*' }
        }
        It 'exits 1 when the requested version is not published' {
            Invoke-Install -Arguments @('-Version', '0.6.1') | Should -Be 1
            Get-OutText | Should -Match 'Nothing was installed\.'
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
    }
}

Describe 'PowerShell and host checks' {
    BeforeEach { Use-HappyHost }
    It 'refuses PowerShell <V> (<E>)' -ForEach @(
        @{ E = 'Desktop'; V = '5.0.10586' }, @{ E = 'Desktop'; V = '4.0' }, @{ E = 'Core'; V = '7.1.7' }, @{ E = 'Core'; V = '6.2.7' }
    ) {
        Mock Get-AhHostInfo { [pscustomobject]@{ Edition = $E; Version = [version]$V; IsWindows = $true; LanguageMode = 'FullLanguage' } }
        Invoke-Install | Should -Be 1
        Should -Invoke Invoke-AhWebRequest -Times 0
    }
    It 'accepts PowerShell 7.2 and does not touch ServicePointManager on Core' {
        Mock Get-AhHostInfo { [pscustomobject]@{ Edition = 'Core'; Version = [version]'7.2.0'; IsWindows = $true; LanguageMode = 'FullLanguage' } }
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        Should -Invoke Set-AhSecurityProtocol -Times 0
    }
    It 'refuses PowerShell on another operating system' {
        Mock Get-AhHostInfo { [pscustomobject]@{ Edition = 'Core'; Version = [version]'7.5.4'; IsWindows = $false; LanguageMode = 'FullLanguage' } }
        Invoke-Install | Should -Be 1
        Get-OutText | Should -Match 'Windows'
    }
    It 'refuses Constrained Language Mode, naming it and the direct MSI install' {
        Mock Get-AhHostInfo { [pscustomobject]@{ Edition = 'Desktop'; Version = [version]'5.1.19041.1'; IsWindows = $true; LanguageMode = 'ConstrainedLanguage' } }
        Invoke-Install | Should -Be 1
        Get-OutText | Should -Match 'ConstrainedLanguage'
        Get-OutText | Should -Match 'administrator'
        Should -Invoke Invoke-AhWebRequest -Times 0
    }
    It 'refuses to run as SYSTEM' {
        Mock Test-AhRunningAsSystem { $true }
        Invoke-Install | Should -Be 1
        Get-OutText | Should -Match 'SYSTEM'
        Should -Invoke Invoke-AhWebRequest -Times 0
    }
    It 'adds TLS 1.2 on 5.1 without dropping other values, and restores the caller''s setting' {
        $script:Set = [System.Collections.Generic.List[int]]::new()
        Mock Set-AhSecurityProtocol { $script:Set.Add([int]$Value) }
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        $script:Set[0] | Should -Be (48 -bor 3072)
        $script:Set[$script:Set.Count - 1] | Should -Be 48
    }
    It 'restores the caller''s TLS setting when it fails too' {
        $script:Set = [System.Collections.Generic.List[int]]::new()
        Mock Set-AhSecurityProtocol { $script:Set.Add([int]$Value) }
        Mock Get-AhWindowsBuild { [pscustomobject]@{ Build = 19044; ProductType = 'WinNT' } }
        Invoke-Install | Should -Be 1
        $script:Set[$script:Set.Count - 1] | Should -Be 48
    }
}

Describe 'Minimum Windows version' {
    It 'build <B> (<T>) supported: <Ok>' -ForEach @(
        @{ B = 19044; T = 'WinNT'; Ok = $false }, @{ B = 19045; T = 'WinNT'; Ok = $true }, @{ B = 22631; T = 'WinNT'; Ok = $true },
        @{ B = 20347; T = 'ServerNT'; Ok = $false }, @{ B = 20348; T = 'ServerNT'; Ok = $true }, @{ B = 19045; T = 'ServerNT'; Ok = $false },
        @{ B = 17763; T = 'LanmanNT'; Ok = $false }, @{ B = 26100; T = 'LanmanNT'; Ok = $true }
    ) {
        Test-AhWindowsBuildSupported -Build $B -ProductType $T | Should -Be $Ok
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'stops on build 19044 naming the build and the minimum, before any request' {
            Mock Get-AhWindowsBuild { [pscustomobject]@{ Build = 19044; ProductType = 'WinNT' } }
            Invoke-Install | Should -Be 1
            Get-OutText | Should -Match '19044'
            Get-OutText | Should -Match '19045'
            Should -Invoke Invoke-AhWebRequest -Times 0
        }
    }
}

Describe 'Architecture detection' {
    It 'maps <N> to <A>' -ForEach @(@{ N = 'AMD64'; A = 'x64' }, @{ N = 'ARM64'; A = 'arm64' }, @{ N = 'amd64'; A = 'x64' }) {
        Resolve-AhArchitecture -Native $N | Should -Be $A
    }
    It 'maps <N> to nothing' -ForEach @(@{ N = 'x86' }, @{ N = 'IA64' }, @{ N = '' }) {
        Resolve-AhArchitecture -Native $N | Should -BeNullOrEmpty
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'treats a native ARM64 machine as arm64 whatever the process is, and stops when no arm64 build is published' {
            # Get-AhNativeArchitecture reads the machine's registry value, not
            # $env:PROCESSOR_ARCHITECTURE; an x64 pwsh under emulation sees AMD64 there.
            Mock Get-AhNativeArchitecture { 'ARM64' }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Get-OutText | Should -Match 'no arm64 build is published yet'
            Get-OutText | Should -Match 'Nothing was installed\.'
            Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'never falls back to the x64 MSI on arm64' {
            Mock Get-AhNativeArchitecture { 'ARM64' }
            Invoke-Install -Arguments @('-Yes') | Out-Null
            Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $Uri -like '*-x64.msi' }
        }
        It 'installs the arm64 MSI once SHA256SUMS names one' {
            Mock Get-AhNativeArchitecture { 'ARM64' }
            $script:Sums['latest'] = New-Sums -Arm64
            $script:ArmHash = $script:MsiHash
            $script:Sums['latest'] = New-Sums -Arm64
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            Should -Invoke Invoke-AhWebRequest -Times 1 -ParameterFilter { $Uri -eq 'https://downloads.agent-harbor.com/windows/v0.7.0/AgentHarbor-0.7.0-arm64.msi' }
            Should -Invoke Invoke-AhMsiexec -Times 1
            $script:ArmHash = 'b' * 64
        }
        It 'stops on x86' {
            Mock Get-AhNativeArchitecture { 'x86' }
            Invoke-Install | Should -Be 1
            Should -Invoke Invoke-AhWebRequest -Times 0
        }
    }
}

Describe 'SHA256SUMS parsing' {
    BeforeAll { $h = 'a' * 64; $g = 'c' * 64 }
    It 'parses well-formed lines' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7.0-x64.msi`n$g  AgentHarbor-0.7.0-arm64.msi`n"
        $s['AgentHarbor-0.7.0-x64.msi'] | Should -Be $h
        $s['AgentHarbor-0.7.0-arm64.msi'] | Should -Be $g
    }
    It 'accepts CRLF line ends and the binary-mode marker' {
        $s = ConvertFrom-AhSha256Sums -Text "$h *AgentHarbor-0.7.0-x64.msi`r`n"
        $s['AgentHarbor-0.7.0-x64.msi'] | Should -Be $h
    }
    It 'refuses <Name>' -ForEach @(
        @{ Name = 'an uppercase hash'; Text = ('A' * 64) + '  AgentHarbor-0.7.0-x64.msi' }
        @{ Name = 'a short hash'; Text = ('a' * 63) + '  AgentHarbor-0.7.0-x64.msi' }
        @{ Name = 'a long hash'; Text = ('a' * 65) + '  AgentHarbor-0.7.0-x64.msi' }
        @{ Name = 'a path in the name'; Text = ('a' * 64) + '  ../x.msi' }
        @{ Name = 'a backslash path'; Text = ('a' * 64) + '  ..\x.msi' }
        @{ Name = 'one space'; Text = ('a' * 64) + ' AgentHarbor-0.7.0-x64.msi' }
        @{ Name = 'two lines for one name'; Text = (('a' * 64) + "  AgentHarbor-0.7.0-x64.msi`n" + ('c' * 64) + '  AgentHarbor-0.7.0-x64.msi') }
        @{ Name = 'an empty file'; Text = '' }
        @{ Name = 'HTML'; Text = '<!DOCTYPE html><html></html>' }
    ) {
        { ConvertFrom-AhSha256Sums -Text $Text } | Should -Throw -ExpectedMessage 'SHA256SUMS: *'
    }
    It 'selects the line of the architecture, with its version and hash' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7.0-x64.msi`n$g  AgentHarbor-0.7.0-arm64.msi`n"
        $r = Select-AhRelease -Sums $s -Architecture 'arm64' -RequestedVersion 'latest'
        $r.Version | Should -Be '0.7.0'
        $r.FileName | Should -Be 'AgentHarbor-0.7.0-arm64.msi'
        $r.Hash | Should -Be $g
    }
    It 'refuses a SHA256SUMS with no line for the architecture' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7.0-arm64.msi`n"
        { Select-AhRelease -Sums $s -Architecture 'x64' -RequestedVersion 'latest' } | Should -Throw -ExpectedMessage 'SHA256SUMS: *'
    }
    It 'refuses a version that fails the format check' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7-x64.msi`n"
        { Select-AhRelease -Sums $s -Architecture 'x64' -RequestedVersion 'latest' } | Should -Throw -ExpectedMessage 'SHA256SUMS: *'
    }
    It 'refuses two versions for one architecture' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7.0-x64.msi`n$g  AgentHarbor-0.7.1-x64.msi`n"
        { Select-AhRelease -Sums $s -Architecture 'x64' -RequestedVersion 'latest' } | Should -Throw -ExpectedMessage 'SHA256SUMS: *'
    }
    It 'refuses a versioned SHA256SUMS that names another version' {
        $s = ConvertFrom-AhSha256Sums -Text "$h  AgentHarbor-0.7.1-x64.msi`n"
        { Select-AhRelease -Sums $s -Architecture 'x64' -RequestedVersion 'v0.7.0' } | Should -Throw -ExpectedMessage 'SHA256SUMS: *'
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'exits 1 before any change on a malformed SHA256SUMS' {
            $script:Sums['latest'] = 'not a checksum file'
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'exits 1 saying no Windows release is published when latest/SHA256SUMS is missing' {
            $script:Sums.Remove('latest')
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Get-OutText | Should -Match 'No Windows release'
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
    }
}

Describe 'Checksum verification' {
    BeforeEach { Use-HappyHost }
    It 'continues on a match (a fresh install reaches msiexec)' {
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        Should -Invoke Invoke-AhMsiexec -Times 1 -ParameterFilter {
            -not $Elevate -and $ArgumentList[0] -eq '/i' -and $ArgumentList[1] -match 'AgentHarbor-0\.7\.0-x64\.msi"$' -and
            ($ArgumentList[2..4] -join ' ') -eq '/qn /norestart /l*v' -and $ArgumentList[5] -match '\.log"$'
        }
    }
    It 'exits 1 on one changed byte, deletes the file, and never runs msiexec' {
        $script:Downloaded = $null
        Mock Invoke-AhWebRequest -ParameterFilter { $Uri -like '*AgentHarbor-*.msi' } {
            [IO.File]::WriteAllBytes($OutFile, [Text.Encoding]::ASCII.GetBytes('fixture Agent Harbor MSI 0.7.1'))
            $script:Downloaded = $OutFile
        }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Get-OutText | Should -Match 'does not match its published checksum'
        Get-OutText | Should -Match 'Nothing was installed\.'
        Test-Path -LiteralPath $script:Downloaded | Should -BeFalse
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
    It 'stops before downloading when there is less than 2 GB free' {
        Mock Get-AhFreeBytes { [long] 1GB }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
    }
    It 'retries a download twice on a network error' {
        $script:Tries = 0
        Mock Invoke-AhWebRequest -ParameterFilter { $Uri -like '*AgentHarbor-*.msi' } {
            $script:Tries++
            if ($script:Tries -lt 3) { throw (New-HttpError 0) }
            Copy-Item -LiteralPath $script:MsiFixture -Destination $OutFile
        }
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        $script:Tries | Should -Be 3
    }
    It 'never retries a 404' {
        $script:Tries = 0
        Mock Invoke-AhWebRequest -ParameterFilter { $Uri -like '*AgentHarbor-*.msi' } { $script:Tries++; throw (New-HttpError 404) }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        $script:Tries | Should -Be 1
    }
}

Describe 'Authenticode result handling' {
    It 'accepts Valid, the publisher, its identity EKU and a timestamp' {
        (Get-AhSignatureVerdict -Signature (New-TestSignature) -Organization 'Schelling Point Labs Inc' -IdentityEku $script:TestEku).Ok | Should -BeTrue
    }
    It 'reads O= from a subject with a quoted value' {
        Get-AhSubjectOrganization -Subject 'CN="Labs, Inc", O="Schelling Point Labs, Inc", C=US' | Should -Be 'Schelling Point Labs, Inc'
        Get-AhSubjectOrganization -Subject 'CN=x, OU=y, O=Schelling Point Labs Inc' | Should -Be 'Schelling Point Labs Inc'
        Get-AhSubjectOrganization -Subject 'CN=x' | Should -BeNullOrEmpty
    }
    It 'refuses <Name>' -ForEach @(
        @{ Name = 'NotSigned'; Sig = { New-TestSignature -Status 'NotSigned' -Signer $null } }
        @{ Name = 'HashMismatch'; Sig = { New-TestSignature -Status 'HashMismatch' } }
        @{ Name = 'NotTrusted'; Sig = { New-TestSignature -Status 'NotTrusted' } }
        @{ Name = 'UnknownError'; Sig = { New-TestSignature -Status 'UnknownError' } }
        @{ Name = 'NotSupportedFileFormat'; Sig = { New-TestSignature -Status 'NotSupportedFileFormat' } }
        @{ Name = 'another publisher'; Sig = { New-TestSignature -Signer $script:OtherCert } }
        @{ Name = 'a missing identity EKU'; Sig = { New-TestSignature -Signer $script:AhCertNoEku } }
        @{ Name = 'a missing timestamp'; Sig = { New-TestSignature -NoTimestamp } }
        @{ Name = 'no signature object'; Sig = { $null } }
    ) {
        $v = Get-AhSignatureVerdict -Signature (& $Sig) -Organization 'Schelling Point Labs Inc' -IdentityEku $script:TestEku
        $v.Ok | Should -BeFalse
        $v.Reason | Should -Not -BeNullOrEmpty
    }
    It 'refuses everything while the identity EKU constant is empty (fail closed)' {
        (Get-AhSignatureVerdict -Signature (New-TestSignature) -Organization 'Schelling Point Labs Inc' -IdentityEku '').Ok | Should -BeFalse
    }
    It 'checks no EKU for WinFsp, whose pin is its publisher alone' {
        (Get-AhSignatureVerdict -Signature (New-TestSignature -Signer $script:WinFspCert) -Organization 'NAVIMATICS LLC' -IdentityEku $null -NoEkuCheck).Ok | Should -BeTrue
    }
    It 'pins the production publisher' {
        $AhPublisherOrganization | Should -Be 'Schelling Point Labs Inc'
        $AhWinFspOrganization | Should -Be 'NAVIMATICS LLC'
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'exits 1 on <Status>, deletes the file, and never runs msiexec' -ForEach @(
            @{ Status = 'NotSigned' }, @{ Status = 'HashMismatch' }, @{ Status = 'NotTrusted' }, @{ Status = 'UnknownError' }
        ) {
            Mock Get-AhSignature -ParameterFilter { $Path -notmatch 'winfsp' } { $script:Signed = $Path; New-TestSignature -Status $Status }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Get-OutText | Should -Match "is not signed by Schelling Point Labs Inc \(.*$Status"
            Get-OutText | Should -Match 'Nothing was installed\.'
            Test-Path -LiteralPath $script:Signed | Should -BeFalse
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'exits 1 on a valid signature by another publisher' {
            Mock Get-AhSignature -ParameterFilter { $Path -notmatch 'winfsp' } { New-TestSignature -Signer $script:OtherCert }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'exits 1 on a valid signature without the identity EKU' {
            Mock Get-AhSignature -ParameterFilter { $Path -notmatch 'winfsp' } { New-TestSignature -Signer $script:AhCertNoEku }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'exits 1 on a signature without a timestamp' {
            Mock Get-AhSignature -ParameterFilter { $Path -notmatch 'winfsp' } { New-TestSignature -NoTimestamp }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'exits 1 while the script knows no identity EKU' {
            $AhPublisherIdentityEku = ''
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Invoke-AhMsiexec -Times 0
        }
        It 'checks the checksum before the signature' {
            Mock Invoke-AhWebRequest -ParameterFilter { $Uri -like '*AgentHarbor-*.msi' } {
                [IO.File]::WriteAllBytes($OutFile, [Text.Encoding]::ASCII.GetBytes('tampered'))
            }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Should -Invoke Get-AhSignature -Times 0 -ParameterFilter { $Path -notmatch 'winfsp' }
        }
    }
}

Describe 'Existing installation and the rerun prompt' {
    BeforeEach {
        Use-HappyHost
        $script:Older = [pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.6.17'; Scope = 'User'; WindowsInstaller = $true; InstallLocation = 'C:\p' }
    }
    It 'compares versions' {
        Compare-AhVersion -Left '0.6.17' -Right '0.7.0' | Should -Be -1
        Compare-AhVersion -Left '0.7.0' -Right '0.7.0' | Should -Be 0
        Compare-AhVersion -Left '0.10.0' -Right '0.9.9' | Should -Be 1
        Compare-AhVersion -Left '0.7.0.0' -Right '0.7.0' | Should -Be 0
    }
    It 'says the latest version is installed, changes nothing and exits 0, without the prompt (WQ10)' {
        $script:Products = @([pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.7.0'; Scope = 'User'; WindowsInstaller = $true; InstallLocation = 'C:\p' })
        Invoke-Install | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.7.0 is installed and is the latest version. Nothing was changed.'))
        Should -Invoke Read-AhAnswer -Times 0
        Should -Invoke Invoke-AhMsiexec -Times 0
        Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
    }
    It 'says "is the requested version" with -Version' {
        $script:Products = @([pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.7.0'; Scope = 'User'; WindowsInstaller = $true; InstallLocation = 'C:\p' })
        Invoke-Install -Arguments @('-Version', '0.7.0') | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.7.0 is installed and is the requested version. Nothing was changed.'))
    }
    It 'asks "Agent Harbor 0.6.17 is installed. Upgrade? [y/N]", the POSIX prompt, and upgrades on <Answer>' -ForEach @(@{ Answer = 'y' }, @{ Answer = 'Y' }, @{ Answer = 'yes' }) {
        $script:Products = @($script:Older)
        Mock Read-AhAnswer { $Answer }
        Invoke-Install | Should -Be 0
        Should -Invoke Read-AhAnswer -Times 1 -ParameterFilter { $Prompt -ceq 'Agent Harbor 0.6.17 is installed. Upgrade? [y/N]' }
        Should -Invoke Invoke-AhMsiexec -Times 1
    }
    It 'changes nothing and exits 0 on <Label>' -ForEach @(@{ Answer = 'n'; Label = 'n' }, @{ Answer = ''; Label = 'an empty answer' }, @{ Answer = 'maybe'; Label = 'anything else' }) {
        $script:Products = @($script:Older)
        Mock Read-AhAnswer { $Answer }
        Invoke-Install | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.6.17 is installed. Nothing was changed.'))
        Should -Invoke Invoke-AhMsiexec -Times 0
        Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
    }
    It 'upgrades with -Yes without asking' {
        $script:Products = @($script:Older)
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.6.17 is installed; upgrading it (-Yes).'))
        Should -Invoke Read-AhAnswer -Times 0
        Should -Invoke Invoke-AhMsiexec -Times 1
    }
    It 'with no terminal and no -Yes, changes nothing, exits 0 and says to run with -Yes' {
        $script:Products = @($script:Older)
        Mock Test-AhInteractive { $false }
        Invoke-Install | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.6.17 is installed. Nothing was changed: there is no terminal to ask on. Run the installer with -Yes to upgrade it.'))
        Should -Invoke Read-AhAnswer -Times 0
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
    It 'refuses a newer installation than the target' {
        $script:Products = @([pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.8.0'; Scope = 'User'; WindowsInstaller = $true; InstallLocation = 'C:\p' })
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.8.0 is installed, which is newer than 0.7.0. Uninstall it first to install an older version. Nothing was installed.'))
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
    It 'refuses a per-machine installation (<Label>)' -ForEach @(
        @{ Label = 'the legacy NSIS installer'; How = 'for all users, by the Agent Harbor Setup (NSIS) installer of an earlier release'; P = [pscustomobject]@{ DisplayName = 'Agent Harbor 0.6.17'; DisplayVersion = '0.6.17'; Scope = 'Machine'; WindowsInstaller = $false; InstallLocation = 'C:\Program Files\Agent Harbor' } }
        @{ Label = 'an MSI installed for all users'; How = 'by an MSI installed for all users'; P = [pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.6.17'; Scope = 'Machine'; WindowsInstaller = $true; InstallLocation = 'C:\Program Files\Agent Harbor' } }
    ) {
        $script:Products = @($P)
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Get-OutText | Should -Match ([regex]::Escape("Agent Harbor 0.6.17 is installed $How."))
        Get-OutText | Should -Match 'Settings'
        Get-OutText | Should -Match 'Nothing was installed\.'
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
}

Describe 'WinFsp' {
    BeforeEach { Use-HappyHost }
    It 'does nothing when WinFsp is installed' {
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        Should -Invoke Invoke-AhMsiexec -Times 0 -ParameterFilter { $Elevate }
        Get-OutText | Should -Not -Match 'WinFsp is not installed'
    }
    It 'when missing and accepted, installs the pinned MSI elevated after its checks, before Agent Harbor' {
        Mock Test-AhWinFsp { $false }
        $script:Order = [System.Collections.Generic.List[string]]::new()
        Mock Invoke-AhMsiexec { $script:Order.Add($(if ($Elevate) { 'winfsp' } else { 'agent-harbor' })); 0 }
        Invoke-Install | Should -Be 0
        Should -Invoke Read-AhAnswer -ParameterFilter { $Prompt -match 'WinFsp 2\.1\.25156' -and $Prompt -match '\[Y/n\]' }
        Should -Invoke Invoke-AhWebRequest -Times 1 -ParameterFilter { $Uri -eq 'https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi' }
        Should -Invoke Get-AhSignature -Times 1 -ParameterFilter { $Path -match 'winfsp' }
        Should -Invoke Invoke-AhMsiexec -Times 1 -ParameterFilter { $Elevate -and $ArgumentList[1] -match 'winfsp-2\.1\.25156\.msi"$' -and ($ArgumentList[2..4] -join ' ') -eq '/qn /norestart /l*v' }
        ($script:Order -join ',') | Should -Be 'winfsp,agent-harbor'
        Get-OutText | Should -Not -Match 'WinFsp is not installed: AgentHarborFS'
    }
    It 'pins the WinFsp version of scripts/windows-devenv/toolchain-versions.env' {
        $env = Get-Content -LiteralPath (Join-Path $script:RepoRoot 'scripts/windows-devenv/toolchain-versions.env')
        $pinned = ($env | Where-Object { $_ -match '^DIY_WINFSP_VERSION=' }) -replace '^DIY_WINFSP_VERSION=', ''
        $AhWinFspVersion | Should -Be $pinned
    }
    It 'when missing and declined, warns in the completion message and continues' {
        Mock Test-AhWinFsp { $false }
        Mock Read-AhAnswer { 'n' }
        Invoke-Install | Should -Be 0
        Should -Invoke Invoke-AhMsiexec -Times 0 -ParameterFilter { $Elevate }
        Should -Invoke Invoke-AhMsiexec -Times 1 -ParameterFilter { -not $Elevate }
        Get-OutText | Should -Match ([regex]::Escape('WinFsp is not installed: AgentHarborFS and sandbox sessions need it. Install it from https://winfsp.dev/ .'))
    }
    It 'when missing with no terminal and no -Yes, skips it with the warning' {
        Mock Test-AhWinFsp { $false }
        Mock Test-AhInteractive { $false }
        Invoke-Install | Should -Be 0
        Should -Invoke Invoke-AhMsiexec -Times 0 -ParameterFilter { $Elevate }
        Get-OutText | Should -Match 'WinFsp is not installed: AgentHarborFS'
    }
    It 'when the UAC prompt is declined (1223), warns and continues' {
        Mock Test-AhWinFsp { $false }
        Mock Invoke-AhMsiexec -ParameterFilter { $Elevate } { 1223 }
        Invoke-Install -Arguments @('-Yes') | Should -Be 0
        Should -Invoke Invoke-AhMsiexec -Times 1 -ParameterFilter { -not $Elevate }
        Get-OutText | Should -Match 'WinFsp is not installed: AgentHarborFS'
    }
    # R3 (a), Approved by Zahary Karadjov, 2026-11-23: a WinFsp download that
    # cannot be fetched stops the installer with exit status 1, as a failed
    # check does, instead of installing Agent Harbor without its driver.
    It 'stops with exit status 1 when GitHub is unreachable for the WinFsp download, before msiexec' {
        Mock Test-AhWinFsp { $false }
        Mock Invoke-AhWebRequest -ParameterFilter { $Uri -match 'winfsp-.*\.msi$' } { throw [System.Net.WebException]::new('The remote name could not be resolved: github.com') }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Should -Invoke Invoke-AhWebRequest -Times 3 -ParameterFilter { $Uri -match 'winfsp-.*\.msi$' }
        Should -Invoke Invoke-AhMsiexec -Times 0
        $text = Get-OutText
        $text | Should -Match ([regex]::Escape('https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi'))
        $text | Should -Match 'could not be reached'
        $text | Should -Match 'remote name could not be resolved'
        $text | Should -Not -Match 'HTTP 0'
        $text | Should -Match ([regex]::Escape('https://winfsp.dev/'))
        $text | Should -Match 'Nothing was installed'
    }
    It 'stops with exit status 1 when the WinFsp download answers an HTTP error, before msiexec' {
        Mock Test-AhWinFsp { $false }
        Mock Invoke-AhWebRequest -ParameterFilter { $Uri -match 'winfsp-.*\.msi$' } { throw (New-HttpError 404) }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Should -Invoke Invoke-AhMsiexec -Times 0
        $text = Get-OutText
        $text | Should -Match 'HTTP 404'
        $text | Should -Match ([regex]::Escape('https://winfsp.dev/'))
    }
    It 'stops when the WinFsp download fails its checksum, before msiexec' {
        Mock Test-AhWinFsp { $false }
        $AhWinFspSha256 = 'f' * 64
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
    It 'stops when the WinFsp download is signed by someone else' {
        Mock Test-AhWinFsp { $false }
        Mock Get-AhSignature -ParameterFilter { $Path -match 'winfsp' } { New-TestSignature -Signer $script:OtherCert }
        Invoke-Install -Arguments @('-Yes') | Should -Be 1
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
}

Describe 'msiexec exit codes' {
    It 'code <Code> exits <Exit>' -ForEach @(
        @{ Code = 0; Exit = 0; Restart = $false; Text = '' }
        @{ Code = 3010; Exit = 0; Restart = $true; Text = '' }
        @{ Code = 1602; Exit = 1; Restart = $false; Text = 'cancelled' }
        @{ Code = 1618; Exit = 1; Restart = $false; Text = 'try again when it finishes' }
        @{ Code = 1603; Exit = 1; Restart = $false; Text = '1603' }
    ) {
        $o = Get-AhMsiexecOutcome -Code $Code -LogPath 'C:\log.txt'
        $o.Exit | Should -Be $Exit
        $o.RestartNeeded | Should -Be $Restart
        if ($Text) { $o.Message | Should -Match $Text }
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'adds the restart to the completion message on 3010' {
            Mock Invoke-AhMsiexec { 3010 }
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            Get-OutText | Should -Match 'restart'
        }
        It 'exits 1 with the code and the log''s path on 1603' {
            Mock Invoke-AhMsiexec { 1603 }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
            Get-OutText | Should -Match '1603'
            Get-OutText | Should -Match 'install-logs'
        }
        It 'exits 1 when the installed ah does not print the installed version' {
            Mock Invoke-AhVersionCommand { 'ah 0.6.17' }
            Invoke-Install -Arguments @('-Yes') | Should -Be 1
        }
        It 'runs resources\cli\ah.exe and oq.exe from the new InstallLocation' {
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            Should -Invoke Invoke-AhVersionCommand -ParameterFilter { $Path -match 'Agent Harbor.resources.cli.ah\.exe$' }
            Should -Invoke Invoke-AhVersionCommand -ParameterFilter { $Path -match 'Agent Harbor.resources.cli.oq\.exe$' }
        }
        It 'writes a log under %LOCALAPPDATA%\Agent Harbor\install-logs and deletes the download' {
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            $logs = @(Get-ChildItem -LiteralPath (Join-Path (Join-Path $script:LocalAppData 'Agent Harbor') 'install-logs') -Filter '*.log' | Where-Object { $_.Name -notmatch 'msiexec' })
            $logs.Count | Should -Be 1
            Get-Content -Raw -LiteralPath $logs[0].FullName | Should -Match 'msiexec\.exe /i'
            Should -Invoke Invoke-AhMsiexec -ParameterFilter { $script:MsiArg = $ArgumentList[1]; $true }
            Test-Path -LiteralPath ($script:MsiArg.Trim('"')) | Should -BeFalse
        }
    }
}

Describe '-DryRun' {
    BeforeEach { Use-HappyHost }
    It 'prints the exact commands of a fresh install with WinFsp missing, in order, and runs none' {
        Mock Test-AhWinFsp { $false }
        Invoke-Install -Arguments @('-DryRun') | Should -Be 0
        $cmds = @($script:Out | Where-Object { $_ -like '  + *' })
        $cmds | Should -Be @(
            '  + Invoke-WebRequest -UseBasicParsing -Uri https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi -OutFile <temp>\winfsp-2.1.25156.msi'
            '  + Start-Process -Verb RunAs -Wait -FilePath msiexec.exe -ArgumentList ''/i "<temp>\winfsp-2.1.25156.msi" /qn /norestart /l*v "<log-dir>\winfsp-msiexec.log"'''
            '  + Invoke-WebRequest -UseBasicParsing -Uri https://downloads.agent-harbor.com/windows/v0.7.0/AgentHarbor-0.7.0-x64.msi -OutFile <temp>\AgentHarbor-0.7.0-x64.msi'
            '  + msiexec.exe /i "<temp>\AgentHarbor-0.7.0-x64.msi" /qn /norestart /l*v "<log-dir>\agent-harbor-msiexec.log"'
        )
        Get-OutText | Should -Match 'Dry run: nothing was changed'
        Should -Invoke Invoke-AhMsiexec -Times 0
        Should -Invoke Invoke-AhWebRequest -Times 0 -ParameterFilter { $OutFile }
        Should -Invoke Read-AhAnswer -Times 0
        # Read-only: the SHA256SUMS of step 3 is still fetched.
        Should -Invoke Invoke-AhWebRequest -Times 1 -ParameterFilter { $Uri -like '*/windows/latest/SHA256SUMS' }
        Test-Path -LiteralPath (Join-Path $script:LocalAppData 'Agent Harbor') | Should -BeFalse
    }
    It 'prints the upgrade plan for an older installation and asks nothing' {
        $script:Products = @([pscustomobject]@{ DisplayName = 'Agent Harbor'; DisplayVersion = '0.6.17'; Scope = 'User'; WindowsInstaller = $true; InstallLocation = 'C:\p' })
        Invoke-Install -Environment @{ AH_INSTALL_DRY_RUN = 'true' } | Should -Be 0
        Get-OutText | Should -Match ([regex]::Escape('Agent Harbor 0.6.17 is installed; the commands below would upgrade it.'))
        @($script:Out | Where-Object { $_ -like '  + *' }).Count | Should -Be 2
        Should -Invoke Read-AhAnswer -Times 0
        Should -Invoke Invoke-AhMsiexec -Times 0
    }
}

Describe 'Completion message (WQ8)' {
    It 'prints ah when ah resolves on PATH, with the box when the console is UTF-8' {
        $m = Format-AhCompletionMessage -AhExe 'C:\p\resources\cli\ah.exe' -AhOnPath $true -Utf8 $true -WinFspMissing $false -RestartNeeded $false
        $m[0] | Should -Be ([string][char]0x256D + ([string][char]0x2500 * 41) + [char]0x256E)
        ($m -join "`n") | Should -Match 'Agent Harbor installation complete!'
        $m | Should -Contain '     ah onboard'
        $m | Should -Contain '     ah tui'
        $m | Should -Contain 'For help: ah --help'
        $m | Should -Contain 'To uninstall: Settings > Apps > Installed apps > Agent Harbor'
    }
    It 'prints the full quoted path with & when ah does not resolve on PATH' {
        $m = Format-AhCompletionMessage -AhExe 'C:\Users\u\AppData\Local\Programs\Agent Harbor\resources\cli\ah.exe' -AhOnPath $false -Utf8 $true -WinFspMissing $false -RestartNeeded $false
        $m | Should -Contain '     & "C:\Users\u\AppData\Local\Programs\Agent Harbor\resources\cli\ah.exe" onboard'
        $m | Should -Contain '     & "C:\Users\u\AppData\Local\Programs\Agent Harbor\resources\cli\ah.exe" tui'
        $m | Should -Contain 'For help: & "C:\Users\u\AppData\Local\Programs\Agent Harbor\resources\cli\ah.exe" --help'
    }
    It 'uses only ASCII when the console is not UTF-8' {
        $m = Format-AhCompletionMessage -AhExe 'C:\p\ah.exe' -AhOnPath $true -Utf8 $false -WinFspMissing $false -RestartNeeded $false
        ($m -join "`n") | Should -Match '^\+-{41}\+'
        foreach ($line in $m) { $line | Should -Match '^[\x20-\x7e]*$' }
    }
    It 'says WinFsp is missing before "Next steps"' {
        $m = Format-AhCompletionMessage -AhExe 'C:\p\ah.exe' -AhOnPath $true -Utf8 $true -WinFspMissing $true -RestartNeeded $false
        $w = [array]::IndexOf($m, 'WinFsp is not installed: AgentHarborFS and sandbox sessions need it. Install it from https://winfsp.dev/ .')
        $n = [array]::IndexOf($m, 'Next steps:')
        $w | Should -BeGreaterOrEqual 0
        $w | Should -BeLessThan $n
    }
    Context 'through Invoke-AhInstall' {
        BeforeEach { Use-HappyHost }
        It 'checks the new session''s PATH for ah.exe' {
            $dir = Join-Path $TestDrive ('bin-' + [guid]::NewGuid())
            New-Item -ItemType Directory -Path $dir | Out-Null
            New-Item -ItemType File -Path (Join-Path $dir 'ah.exe') | Out-Null
            Mock Get-AhNewSessionPath { @($dir) }
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            $script:Out | Should -Contain '     ah onboard'
        }
        It 'prints the full path when ah is not on the new session''s PATH' {
            Invoke-Install -Arguments @('-Yes') | Should -Be 0
            (Get-OutText) | Should -Match ([regex]::Escape('& "C:\Users\u\AppData\Local\Programs\Agent Harbor'))
        }
    }
}

Describe 'Under iex and as a file (no mocks)' {
    BeforeAll {
        $script:Pwsh = (Get-Process -Id $PID).Path
        function Invoke-Child([string] $Command) {
            $out = & $script:Pwsh -NoProfile -NonInteractive -Command $Command 2>&1
            [pscustomobject]@{ Out = ($out -join "`n"); Exit = $LASTEXITCODE }
        }
    }
    It 'sets $LASTEXITCODE, leaves the session alive and unchanged, and defines nothing in it' {
        $cmd = @"
`$ErrorActionPreference = 'Continue'
`$before = @(Get-ChildItem function:, variable: | ForEach-Object Name)
`$s = Get-Content -Raw -LiteralPath '$($script:ScriptPath)'
Invoke-Expression `$s
"exit=`$LASTEXITCODE"
"eap=`$ErrorActionPreference"
`$after = @(Get-ChildItem function:, variable: | ForEach-Object Name)
`$new = @(`$after | Where-Object { `$_ -notin `$before -and `$_ -notin @('before','s','after','new','LASTEXITCODE','?','^','$','_','args','input','PSItem','MyInvocation','PSBoundParameters') })
"new=[`$(`$new -join ',')]"
try { `$x = `$undefinedVariable; 'strict=off' } catch { 'strict=on' }
'alive'
"@
        $r = Invoke-Child $cmd
        $r.Out | Should -Match 'exit=1'
        $r.Out | Should -Match 'eap=Continue'
        $r.Out | Should -Match 'new=\[\]'
        $r.Out | Should -Match 'strict=off'
        $r.Out | Should -Match 'alive'
        $r.Out | Should -Match 'Windows'
    }
    It 'takes its options through a script block, exiting 2 on an unknown one' {
        $r = Invoke-Child "& ([scriptblock]::Create((Get-Content -Raw -LiteralPath '$($script:ScriptPath)'))) --variant x; `"exit=`$LASTEXITCODE`"; 'alive'"
        $r.Out | Should -Match 'exit=2'
        $r.Out | Should -Match 'alive'
    }
    It 'exits with the status when run as a file' {
        & $script:Pwsh -NoProfile -NonInteractive -File $script:ScriptPath -Bogus *> $null
        $LASTEXITCODE | Should -Be 2
        & $script:Pwsh -NoProfile -NonInteractive -File $script:ScriptPath -Help *> $null
        $LASTEXITCODE | Should -Be 0
    }
    It 'is ASCII and parses' {
        $bytes = [IO.File]::ReadAllBytes($script:ScriptPath)
        @($bytes | Where-Object { $_ -gt 0x7e -or ($_ -lt 0x20 -and $_ -notin 9, 10, 13) }).Count | Should -Be 0
        $errors = $null
        [void] [System.Management.Automation.Language.Parser]::ParseFile($script:ScriptPath, [ref] $null, [ref] $errors)
        $errors.Count | Should -Be 0
    }
}
