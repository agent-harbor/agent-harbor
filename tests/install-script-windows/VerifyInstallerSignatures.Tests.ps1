# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words pscustomobject
#
# scripts/verify-windows-installer-signatures.ps1, the release check that
# every published Windows installer is Valid and timestamped (IS-M11), and,
# with -Contents, that every PE file inside each installer is too (MSI4 (a),
# Zahary Karadjov, 2026-11-25; specs/Packaging.md § "Code Signing").
#
# Mock justification: Get-AhInstallerSignature wraps Get-AuthenticodeSignature,
# which needs Windows and does not exist in pwsh on Linux. The installers and
# trees are real files in TestDrive (the PE fixtures carry a real DOS and PE
# header); the release job runs the script for real. Expanding an installer
# (msiexec /a, a silent NSIS install) needs Windows and is exercised only by
# the release job.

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

Describe 'Test-AhPortableExecutable' {
    BeforeAll {
        # A DOS header whose e_lfanew (offset 0x3C) points at "PE\0\0".
        function New-PeBytes([int] $Lfanew = 0x80) {
            $b = New-Object byte[] ($Lfanew + 64)
            $b[0] = 0x4D; $b[1] = 0x5A
            [BitConverter]::GetBytes([int32] $Lfanew).CopyTo($b, 0x3C)
            $b[$Lfanew] = 0x50; $b[$Lfanew + 1] = 0x45
            ,$b
        }
        $script:NewPeBytes = ${function:New-PeBytes}
    }
    It 'recognises a PE file by its headers, whatever its extension' {
        $p = Join-Path $TestDrive 'model.bin'
        [IO.File]::WriteAllBytes($p, (& $script:NewPeBytes))
        Test-AhPortableExecutable -Path $p | Should -BeTrue
    }
    It 'rejects a file that only starts with MZ' {
        $p = Join-Path $TestDrive 'mz.txt'
        Set-Content -LiteralPath $p -Value ('MZ' + ('x' * 200)) -NoNewline
        Test-AhPortableExecutable -Path $p | Should -BeFalse
    }
    It 'rejects an e_lfanew past the end of the file' {
        $b = & $script:NewPeBytes
        [BitConverter]::GetBytes([int32] 100000).CopyTo($b, 0x3C)
        $p = Join-Path $TestDrive 'trunc.exe'
        [IO.File]::WriteAllBytes($p, $b)
        Test-AhPortableExecutable -Path $p | Should -BeFalse
    }
    It 'rejects short and empty files' {
        $p = Join-Path $TestDrive 'empty.dll'
        [IO.File]::WriteAllBytes($p, [byte[]]@())
        Test-AhPortableExecutable -Path $p | Should -BeFalse
        $q = Join-Path $TestDrive 'short.dll'
        [IO.File]::WriteAllBytes($q, [byte[]]@(0x4D, 0x5A, 0, 0))
        Test-AhPortableExecutable -Path $q | Should -BeFalse
    }
}

Describe 'Test-AhTreeSignatures' {
    BeforeAll {
        function New-Tree([string[]] $PeFiles, [string[]] $DataFiles = @()) {
            $root = Join-Path $TestDrive ([guid]::NewGuid())
            foreach ($rel in $PeFiles) {
                $p = Join-Path $root $rel
                New-Item -ItemType Directory -Path (Split-Path -Parent $p) -Force | Out-Null
                $b = New-Object byte[] 256
                $b[0] = 0x4D; $b[1] = 0x5A
                [BitConverter]::GetBytes([int32] 0x80).CopyTo($b, 0x3C)
                $b[0x80] = 0x50; $b[0x81] = 0x45
                [IO.File]::WriteAllBytes($p, $b)
            }
            foreach ($rel in $DataFiles) {
                $p = Join-Path $root $rel
                New-Item -ItemType Directory -Path (Split-Path -Parent $p) -Force | Out-Null
                Set-Content -LiteralPath $p -Value 'data'
            }
            $root
        }
        $script:NewTree = ${function:New-Tree}
        $script:Valid = [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $script:Ts; SignerCertificate = $script:Ts }
        $script:Inner = @('Agent Harbor.exe', 'ffmpeg.dll', 'd3dcompiler_47.dll',
            'resources/cli/ah.exe', 'resources/cli/ah-background.exe',
            'resources/cli/ah_sandbox_interpose_shim.dll', 'resources/voice-models/piper/runtime/windows-x86_64/piper.exe')
    }
    It 'passes when every PE file in the tree is Valid and timestamped, and reads only PE files' {
        Mock Get-AhInstallerSignature { $script:Valid }
        $root = & $script:NewTree $script:Inner @('resources/app.asar', 'resources/voice-models/whisper/ggml-base.bin', 'LICENSE.txt')
        @(Test-AhTreeSignatures -Root $root).Count | Should -Be 0
        Should -Invoke Get-AhInstallerSignature -Times $script:Inner.Count -Exactly
    }
    It 'reports each unsigned inner binary by its path in the tree' {
        Mock Get-AhInstallerSignature {
            if ($Path -like '*ah-background.exe' -or $Path -like '*piper.exe') { [pscustomobject]@{ Status = 'NotSigned'; TimeStamperCertificate = $null } } else { $script:Valid }
        }
        $p = @(Test-AhTreeSignatures -Root (& $script:NewTree $script:Inner))
        $p.Count | Should -Be 2
        ($p -join "`n") | Should -Match 'resources[\\/]cli[\\/]ah-background\.exe: NotSigned'
        ($p -join "`n") | Should -Match 'piper\.exe: NotSigned'
    }
    It 'reports an inner binary that is signed but not timestamped' {
        Mock Get-AhInstallerSignature { [pscustomobject]@{ Status = 'Valid'; TimeStamperCertificate = $null } }
        @(Test-AhTreeSignatures -Root (& $script:NewTree @('resources/cli/ah.exe')))[0] | Should -Match 'ah\.exe: Valid but not timestamped'
    }
    It 'reports a tree with no PE file at all' {
        @(Test-AhTreeSignatures -Root (& $script:NewTree @() @('resources/app.asar')))[0] | Should -Match 'no executable'
    }
    It 'reports a missing tree' {
        @(Test-AhTreeSignatures -Root (Join-Path $TestDrive 'absent'))[0] | Should -Match 'not found'
    }
    It 'requires the binaries the package must ship' {
        Mock Get-AhInstallerSignature { $script:Valid }
        $p = @(Test-AhTreeSignatures -Root (& $script:NewTree @('Agent Harbor.exe')) -Require @('resources/cli/ah.exe'))
        $p.Count | Should -Be 1
        $p[0] | Should -Match 'resources[\\/]cli[\\/]ah\.exe: missing'
    }
}
