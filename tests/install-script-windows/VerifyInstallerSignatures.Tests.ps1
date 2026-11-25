# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words pscustomobject
#
# scripts/verify-windows-installer-signatures.ps1, the release check that
# every published Windows installer is Valid and timestamped (IS-M11).
#
# Mock justification: Get-AhInstallerSignature wraps Get-AuthenticodeSignature,
# which needs Windows and does not exist in pwsh on Linux. The installers are
# real files in TestDrive; the release job runs the script for real.

BeforeAll {
    . (Join-Path $PSScriptRoot '../../scripts/verify-windows-installer-signatures.ps1')
    function New-Dir([string[]] $Names) {
        $d = Join-Path $TestDrive ([guid]::NewGuid())
        New-Item -ItemType Directory -Path $d | Out-Null
        foreach ($n in $Names) { Set-Content -LiteralPath (Join-Path $d $n) -Value x }
        $d
    }
    $script:Ts = [pscustomobject]@{ Subject = 'CN=TSA' }
}

Describe 'Test-AhInstallerSignatures' {
    It 'passes when every installer is Valid and timestamped, ignoring other files' {
        Mock Get-AhInstallerSignature { [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $script:Ts; SignerCertificate = $script:Ts } }
        $d = New-Dir @('Agent Harbor 0.7.0.msi', 'Agent Harbor 0.7.0 arm64.msi', 'elevate.exe')
        @(Test-AhInstallerSignatures -Directory $d).Count | Should -Be 0
        Should -Invoke Get-AhInstallerSignature -Times 2
    }
    It 'reports an unsigned installer' {
        Mock Get-AhInstallerSignature { if ($Path -like '*arm64.msi') { [pscustomobject]@{ Status = 'NotSigned'; TimeStamperCertificate = $null } } else { [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $script:Ts; SignerCertificate = $script:Ts } } }
        $d = New-Dir @('Agent Harbor 0.7.0.msi', 'Agent Harbor 0.7.0 arm64.msi')
        $p = @(Test-AhInstallerSignatures -Directory $d)
        $p.Count | Should -Be 1
        $p[0] | Should -Match 'arm64.*NotSigned'
    }
    It 'checks only MSIs: an .exe is not a Windows installer of this release' {
        Mock Get-AhInstallerSignature { [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $script:Ts; SignerCertificate = $script:Ts } }
        $d = New-Dir @('Agent Harbor 0.7.0.msi', 'Agent Harbor Setup 0.7.0.exe')
        @(Test-AhInstallerSignatures -Directory $d).Count | Should -Be 0
        Should -Invoke Get-AhInstallerSignature -Times 1 -ParameterFilter { $Path -like '*.msi' }
        Should -Invoke Get-AhInstallerSignature -Times 0 -ParameterFilter { $Path -like '*.exe' }
    }
    It 'reports a signature without a timestamp' {
        Mock Get-AhInstallerSignature { [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $null } }
        @(Test-AhInstallerSignatures -Directory (New-Dir @('Agent Harbor 0.7.0.msi')))[0] | Should -Match 'not timestamped'
    }
    It 'reports a directory with no installer' {
        @(Test-AhInstallerSignatures -Directory (New-Dir @('other.exe')))[0] | Should -Match 'no installer'
    }
}
