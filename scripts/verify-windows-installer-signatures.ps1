# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# After signing, every Windows installer a release publishes must carry a
# Valid, timestamped Authenticode signature, or the release job fails
# (specs/Packaging.md, Windows Packaging, Code Signing; IS-M11). Checks the
# top-level installers in a directory (electron-builder's "Agent Harbor
# <ver>.msi", "Agent Harbor <ver> arm64.msi" and "Agent Harbor Setup <ver>.exe")
# and writes signed=true to $GITHUB_OUTPUT when all pass.
#
# With -Contents it also checks what the installers install: it expands each
# one into a temporary directory and requires every PE file there (the app,
# its DLLs, resources\cli\ah.exe, ah-background.exe, the uninstaller, ...) to
# be Valid and timestamped too. A signature added to a binary after the
# installer was packed never reaches a user, so the outer signature alone
# proves nothing about them (decision MSI4 (a), Zahary Karadjov, 2026-11-25;
# issues/2026-11-25-the-windows-release-signs-its-installers-after-electron-builder-packs-them-so-every-binary-inside-is-unsigned.org).
#   - an MSI is expanded with an administrative install (msiexec /a), which
#     writes its files without registering a product;
#   - an NSIS installer is installed silently into the temporary directory
#     (/S /D=<dir>), checked, and uninstalled silently.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-windows-installer-signatures.ps1 -Directory dist [-Contents]
#
# Dot-sourced (the Pester test in tests/install-script-windows), it defines
# Test-AhInstallerSignatures, Test-AhTreeSignatures and
# Test-AhPortableExecutable and runs nothing. Expanding an installer needs
# Windows; the release job's Windows runners run it.
param(
    [string] $Directory = 'dist',
    [switch] $Contents
)

# Files every expanded installer must contain, relative to its install
# directory, so a check of a wrong or empty tree cannot pass.
$script:AhRequiredInstalledFiles = @('Agent Harbor.exe', 'resources\cli\ah.exe', 'resources\cli\ah-background.exe')

# Get-AuthenticodeSignature, behind one function so the test can replace it.
function Get-AhInstallerSignature {
    param([string] $Path)
    Get-AuthenticodeSignature -LiteralPath $Path
}

# One problem line for a signature that is not Valid and timestamped, or
# nothing when it is.
function Get-AhSignatureProblem {
    param([string] $Name, $Signature)
    if ($null -eq $Signature -or "$($Signature.Status)" -ne 'Valid') {
        return "${Name}: $(if ($Signature) { $Signature.Status } else { 'no signature' })"
    }
    if ($null -eq $Signature.TimeStamperCertificate) {
        return "${Name}: Valid but not timestamped"
    }
    $null
}

# Returns the problems found: one line per installer that is not Valid and
# timestamped, or a line when there is no installer at all.
function Test-AhInstallerSignatures {
    param([string] $Directory)
    $installers = @(Get-AhInstallers -Directory $Directory)
    if ($installers.Count -eq 0) { return @("no installer (Agent Harbor *.msi or *.exe) in $Directory") }
    $problems = @()
    foreach ($f in $installers) {
        $sig = Get-AhInstallerSignature -Path $f.FullName
        $problem = Get-AhSignatureProblem -Name $f.Name -Signature $sig
        if ($problem) { $problems += $problem }
        else { Write-Host "Valid, timestamped: $($f.Name) (signer $($sig.SignerCertificate.Subject))" }
    }
    $problems
}

function Get-AhInstallers {
    param([string] $Directory)
    Get-ChildItem -LiteralPath $Directory -File | Where-Object { $_.Name -match '^Agent Harbor .*\.(msi|exe)$' }
}

# True when the file is a PE image (an .exe, .dll, .node, .sys, ... whatever
# its name): an "MZ" DOS header whose e_lfanew (the 32-bit value at 0x3C)
# points at the "PE\0\0" signature inside the file
# (https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#ms-dos-stub-image-only).
function Test-AhPortableExecutable {
    param([string] $Path)
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 0x40) { return $false }
        $header = New-Object byte[] 0x40
        if ($stream.Read($header, 0, 0x40) -ne 0x40) { return $false }
        if ($header[0] -ne 0x4D -or $header[1] -ne 0x5A) { return $false }
        $lfanew = [BitConverter]::ToInt32($header, 0x3C)
        if ($lfanew -lt 0x40 -or ($lfanew + 4) -gt $stream.Length) { return $false }
        $stream.Position = $lfanew
        $sig = New-Object byte[] 4
        if ($stream.Read($sig, 0, 4) -ne 4) { return $false }
        return ($sig[0] -eq 0x50 -and $sig[1] -eq 0x45 -and $sig[2] -eq 0 -and $sig[3] -eq 0)
    } finally {
        $stream.Dispose()
    }
}

# Returns the problems found in a directory tree: one line per PE file that
# is not Valid and timestamped (by its path relative to the tree), one per
# -Require file that is missing, or one line when the tree has no PE file.
function Test-AhTreeSignatures {
    param([string] $Root, [string[]] $Require = @())
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { return @("${Root}: not found") }
    $rootFull = (Resolve-Path -LiteralPath $Root).Path.TrimEnd('\', '/')
    $problems = @()
    foreach ($rel in $Require) {
        if (-not (Test-Path -LiteralPath (Join-Path $rootFull $rel) -PathType Leaf)) { $problems += "${rel}: missing from $Root" }
    }
    $count = 0
    foreach ($f in @(Get-ChildItem -LiteralPath $rootFull -File -Recurse -Force)) {
        if (-not (Test-AhPortableExecutable -Path $f.FullName)) { continue }
        $count++
        $rel = $f.FullName.Substring($rootFull.Length + 1)
        $problem = Get-AhSignatureProblem -Name $rel -Signature (Get-AhInstallerSignature -Path $f.FullName)
        if ($problem) { $problems += $problem }
    }
    if ($count -eq 0) { $problems += "${Root}: no executable (PE) file found" }
    else { Write-Host "Checked $count PE files under $Root" }
    $problems
}

# Runs a program and waits; returns its exit code.
function Invoke-AhProcess {
    param([string] $FilePath, [string[]] $ArgumentList)
    $p = Start-Process -FilePath $FilePath -ArgumentList $ArgumentList -Wait -PassThru -NoNewWindow
    $p.ExitCode
}

# Expands one installer into a new temporary directory and checks the tree.
# Windows only.
function Test-AhInstallerContents {
    param([System.IO.FileInfo] $Installer)
    $base = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
    $dest = Join-Path $base ('ah-installer-contents-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dest | Out-Null
    try {
        if ($Installer.Extension -eq '.msi') {
            # An administrative install lays the files out under TARGETDIR as
            # the MSI's directory table names them; the install directory is
            # the one holding the app executable.
            $code = Invoke-AhProcess -FilePath 'msiexec.exe' -ArgumentList @('/a', "`"$($Installer.FullName)`"", '/qn', "TARGETDIR=`"$dest`"")
            if ($code -ne 0) { return @("$($Installer.Name): msiexec /a exited $code") }
            $app = Get-ChildItem -LiteralPath $dest -Recurse -File -Filter 'Agent Harbor.exe' | Select-Object -First 1
            $root = if ($app) { $app.DirectoryName } else { $dest }
            return @(Test-AhTreeSignatures -Root $root -Require $script:AhRequiredInstalledFiles | ForEach-Object { "$($Installer.Name): $_" })
        }
        # NSIS: electron-builder's silent install takes /S and /D=<dir>, /D last
        # and unquoted.
        $code = Invoke-AhProcess -FilePath $Installer.FullName -ArgumentList @('/S', "/D=$dest")
        if ($code -ne 0) { return @("$($Installer.Name): silent install exited $code") }
        try {
            return @(Test-AhTreeSignatures -Root $dest -Require $script:AhRequiredInstalledFiles | ForEach-Object { "$($Installer.Name): $_" })
        } finally {
            $uninstaller = Get-ChildItem -LiteralPath $dest -File -Filter 'Uninstall*.exe' | Select-Object -First 1
            if ($uninstaller) {
                $u = Invoke-AhProcess -FilePath $uninstaller.FullName -ArgumentList @('/S')
                if ($u -ne 0) { Write-Warning "$($Installer.Name): silent uninstall exited $u" }
            }
        }
    } finally {
        Remove-Item -LiteralPath $dest -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    $problems = @(Test-AhInstallerSignatures -Directory $Directory)
    if ($Contents) {
        foreach ($f in @(Get-AhInstallers -Directory $Directory)) {
            $problems += @(Test-AhInstallerContents -Installer $f)
        }
    }
    if ($problems.Count -gt 0) {
        foreach ($p in $problems) { Write-Host "::error::$p" }
        exit 1
    }
    if ($env:GITHUB_OUTPUT) { Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value 'signed=true' }
}
