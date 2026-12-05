# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words Authenticode Ekus Finalizers msiexec oids pfx PFX pscustomobject

# Functions build.ps1, run.ps1 and tests/windows-uac-update/run.ps1 share:
# logging, the test identity and certificates, the processes a test starts,
# Windows Installer queries, the feed and its server, and the build of the
# two MSIs. Dot-sourced.
#
# Some functions read variables of the script that dot-sources this file, as
# PowerShell's dynamic scoping resolves them at call time; each says which.
# Get-InstalledProducts and the tracked processes also need Native.cs loaded
# (Add-Type), which build.ps1 does not.

# ----------------------------------------------------------------------
# The test identity
# ----------------------------------------------------------------------

# The test identity the helper is built to trust (e2e-test-identity), and
# the package's UpgradeCode. The scripts that dot-source this file name them
# without the E2e prefix; build.ps1 takes them as parameters.
$E2eOrganization = 'Agent Harbor E2E Test'
$E2eIdentityEku = '1.3.6.1.4.1.311.97.990002.7'
$E2eCodeSigningEku = '1.3.6.1.5.5.7.3.3'
$E2eUpgradeCode = '{F7FF286C-2CBD-5D84-AACF-3E689EF2C108}'
$E2ePfxPassword = 'm2u-e2e-throwaway'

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

# ----------------------------------------------------------------------
# Assertions
# ----------------------------------------------------------------------

function Assert-That {
    param([bool] $Condition, [string] $Message)
    if (-not $Condition) { throw "assertion failed: $Message" }
}

# One property of each item, comma-separated; empty for no items (strict
# mode refuses a property of an empty array).
function Join-Property {
    param([object[]] $Items, [string] $Name)
    (@($Items) | Where-Object { $null -ne $_ } | ForEach-Object { $_.$Name }) -join ', '
}

# ----------------------------------------------------------------------
# Processes: only those the test started (needs Native.cs)
# ----------------------------------------------------------------------

$script:Started = [System.Collections.Generic.List[object]]::new()

function Start-Tracked {
    param([string] $File, [string] $Arguments, [string] $Cwd = '', [hashtable] $Environment = $null, [switch] $RedirectInput)
    $envDict = $null
    if ($Environment) {
        $envDict = [System.Collections.Generic.Dictionary[string, string]]::new()
        foreach ($k in $Environment.Keys) { $envDict[$k] = $Environment[$k] }
    }
    $p = [M2uE2e.LineProcess]::new($File, $Arguments, $Cwd, $envDict, [bool] $RedirectInput)
    $script:Started.Add($p)
    $p
}

function Stop-Tracked {
    param($LineProcess)
    if ($null -eq $LineProcess) { return }
    try {
        if (-not $LineProcess.Process.HasExited) {
            $LineProcess.Process.Kill()
            [void] $LineProcess.Process.WaitForExit(10000)
        }
    } catch [System.InvalidOperationException] { }
}

# Every process whose image lies under one of the directories.
function Get-ProcessesUnder {
    param([string[]] $Dirs)
    $keys = $Dirs | ForEach-Object { ([System.IO.Path]::GetFullPath($_)).TrimEnd('\') + '\' }
    @(Get-CimInstance Win32_Process | Where-Object {
            $exe = $_.ExecutablePath
            $exe -and ($keys | Where-Object { $exe.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) })
        })
}

# ----------------------------------------------------------------------
# Windows Installer (needs Native.cs). Get-InstalledProducts reads the
# caller's $UpgradeCode.
# ----------------------------------------------------------------------

function Get-InstalledProducts {
    foreach ($code in [M2uE2e.Msi]::RelatedProducts($UpgradeCode)) {
        [pscustomobject]@{
            ProductCode     = $code
            Version         = [M2uE2e.Msi]::ProductInfo($code, 'VersionString')
            InstallLocation = [M2uE2e.Msi]::ProductInfo($code, 'InstallLocation')
            # 0 per user, 1 per machine.
            AssignmentType  = [M2uE2e.Msi]::ProductInfo($code, 'AssignmentType')
        }
    }
}

function Get-SingleProduct {
    $all = @(Get-InstalledProducts)
    Assert-That ($all.Count -eq 1) "exactly one Agent Harbor product is installed (found $($all.Count))"
    $all[0]
}

function Test-SameDir([string] $A, [string] $B) {
    if (-not $A -or -not $B) { return $false }
    [System.IO.Path]::GetFullPath($A).TrimEnd('\') -ieq [System.IO.Path]::GetFullPath($B).TrimEnd('\')
}

function Invoke-Msiexec {
    param([string] $Arguments, [int] $TimeoutSeconds = 900)
    Write-E2eLog "msiexec $Arguments"
    $psi = [System.Diagnostics.ProcessStartInfo]::new("$env:SystemRoot\System32\msiexec.exe", $Arguments)
    $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    if (-not $p.WaitForExit($TimeoutSeconds * 1000)) { throw "msiexec did not finish in $TimeoutSeconds s" }
    Write-E2eLog "msiexec exited $($p.ExitCode)"
    $p.ExitCode
}

# msiexec writes its log in UTF-16 or in the ANSI code page.
function Read-MsiLog {
    param([string] $Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -ge 2 -and (($bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) -or ($bytes[1] -eq 0 -and $bytes[0] -ne 0))) {
        [System.Text.Encoding]::Unicode.GetString($bytes)
    } else { [System.Text.Encoding]::UTF8.GetString($bytes) }
}

# ----------------------------------------------------------------------
# The test certificate, trusted machine-wide for the test's duration
# ----------------------------------------------------------------------

$script:E2eTrustedRoots = [System.Collections.Generic.List[object]]::new()

# Adds the certificate (its public part) to LocalMachine\Root and remembers
# it for Remove-E2eTrustedRoots.
function Add-E2eTrustedRoot {
    param([Parameter(Mandatory)] $Certificate)
    $root = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($Certificate.RawData)
    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
    $store.Open('ReadWrite'); $store.Add($root); $store.Close()
    $script:E2eTrustedRoots.Add($root)
    Write-E2eLog "trusted the test signer $($root.Subject) ($($root.Thumbprint)) in LocalMachine\Root"
}

function Remove-E2eTrustedRoots {
    if (-not $script:E2eTrustedRoots.Count) { return }
    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
    $store.Open('ReadWrite')
    foreach ($c in $script:E2eTrustedRoots) { $store.Remove($c); Write-E2eLog "cleanup: removed $($c.Thumbprint) from LocalMachine\Root" }
    $store.Close()
    $script:E2eTrustedRoots.Clear()
}

# ----------------------------------------------------------------------
# The build of the N and N+1 MSIs
# ----------------------------------------------------------------------

# Builds both MSIs with build.ps1 (unless -SkipBuild) into $BuildDir, signed
# with $SigningPfx (whose password is $E2ePfxPassword), and checks that each
# is validly signed and timestamped; the signer must be trusted by then.
# Returns the two paths.
function Invoke-E2eBuild {
    param(
        [Parameter(Mandatory)] [string] $RepoRoot,
        [Parameter(Mandatory)] [string] $BuildDir,
        [Parameter(Mandatory)] [string] $Feed,
        [Parameter(Mandatory)] [string] $SigningPfx,
        [Parameter(Mandatory)] [string] $VersionN,
        [Parameter(Mandatory)] [string] $VersionN1,
        [string] $SourceRevision = '',
        [switch] $SkipBuild
    )
    $msiN = Join-Path $BuildDir "AgentHarbor-$VersionN-x64.msi"
    $msiN1 = Join-Path $BuildDir "AgentHarbor-$VersionN1-x64.msi"
    if (-not $SkipBuild) {
        $env:AH_E2E_SIGNING_PFX_PASSWORD = $E2ePfxPassword
        & (Join-Path $PSScriptRoot 'build.ps1') -RepoRoot $RepoRoot -OutDir $BuildDir -Feed $Feed `
            -Organization $E2eOrganization -IdentityEku $E2eIdentityEku -SigningPfx $SigningPfx `
            -VersionN $VersionN -VersionN1 $VersionN1 -SourceRevision $SourceRevision
    }
    Assert-E2ePackagesSigned @($msiN, $msiN1)
    [pscustomobject]@{ N = $msiN; N1 = $msiN1 }
}

# Each package exists and is validly signed and timestamped (its signer's
# root trusted by now).
function Assert-E2ePackagesSigned {
    param([Parameter(Mandatory)] [string[]] $Paths)
    foreach ($m in $Paths) {
        if (-not (Test-Path -LiteralPath $m)) { throw "$m is missing (build it, or run without -SkipBuild)" }
        $sig = Get-AuthenticodeSignature -LiteralPath $m
        if ($sig.Status -ne 'Valid' -or $null -eq $sig.TimeStamperCertificate) { throw "$m is not validly signed and timestamped ($($sig.Status))" }
    }
}

# ----------------------------------------------------------------------
# The feed and the server. Set-Feed reads the caller's $FeedRoot; the
# request log functions read its $ServerLog.
# ----------------------------------------------------------------------

function Get-Sha256([string] $Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }

# Publishes one release: windows/v<version>/AgentHarbor-<version>-x64.msi
# (a copy of $Msi, when given) and windows/latest/SHA256SUMS naming it with
# $Hash (default: the copy's own SHA-256).
function Set-Feed {
    param([string] $Version, [string] $Msi = '', [string] $Hash = '')
    $name = "AgentHarbor-$Version-x64.msi"
    $winDir = Join-Path $FeedRoot 'windows'
    if (Test-Path -LiteralPath $winDir) { Remove-Item -LiteralPath $winDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path (Join-Path $winDir 'latest'), (Join-Path $winDir "v$Version") | Out-Null
    if ($Msi) {
        Copy-Item -LiteralPath $Msi -Destination (Join-Path $winDir "v$Version\$name")
        if (-not $Hash) { $Hash = Get-Sha256 (Join-Path $winDir "v$Version\$name") }
    }
    [System.IO.File]::WriteAllText((Join-Path $winDir 'latest\SHA256SUMS'), "$Hash  $name`n", [System.Text.UTF8Encoding]::new($false))
    Write-E2eLog "feed: latest is $name ($Hash)"
}

function Get-ServerRequests {
    if (-not (Test-Path -LiteralPath $ServerLog)) { return @() }
    @(Get-Content -LiteralPath $ServerLog | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json })
}

function Get-RequestsSince([int] $Count) { @(Get-ServerRequests | Select-Object -Skip $Count) }

# Starts server.mjs (a tracked process) on $FeedRoot and waits until it
# listens.
function Start-E2eServer {
    param([Parameter(Mandatory)] [string] $FeedRoot, [Parameter(Mandatory)] [int] $Port, [Parameter(Mandatory)] [string] $Log)
    New-Item -ItemType Directory -Force -Path $FeedRoot | Out-Null
    $node = (Get-Command node -CommandType Application | Select-Object -First 1).Source
    $server = Start-Tracked -File $node -Arguments "`"$(Join-Path $PSScriptRoot 'server.mjs')`" --root `"$FeedRoot`" --port $Port --log `"$Log`""
    if (-not $server.WaitForLine("listening $Port", 15000, 0)) {
        throw "the local server did not start: $($server.Errors -join ' ')"
    }
    Write-E2eLog "server: http://127.0.0.1:$Port (PID $($server.Process.Id)), requests in $Log"
    $server
}

# ----------------------------------------------------------------------
# Cases and their results. Invoke-Case runs the caller's
# $script:AfterEachCase, when set, after each case, pass or fail.
# ----------------------------------------------------------------------

$script:Results = [System.Collections.Generic.List[object]]::new()
$script:AfterEachCase = $null

function Invoke-Case {
    param([string] $Name, [scriptblock] $Body)
    Write-E2eLog "=== $Name"
    $started = Get-Date
    try {
        try { & $Body }
        finally { if ($script:AfterEachCase) { & $script:AfterEachCase } }
        $script:Results.Add([pscustomobject]@{ Case = $Name; Result = 'pass'; Detail = ''; Seconds = [int]((Get-Date) - $started).TotalSeconds })
        Write-E2eLog "PASS $Name"
    } catch {
        $detail = "$($_.Exception.Message) ($($_.InvocationInfo.ScriptName):$($_.InvocationInfo.ScriptLineNumber))"
        $script:Results.Add([pscustomobject]@{ Case = $Name; Result = 'FAIL'; Detail = $detail; Seconds = [int]((Get-Date) - $started).TotalSeconds })
        Write-E2eLog "FAIL $Name -- $detail"
    }
}

function Write-E2eResults {
    Write-E2eLog '=== results'
    foreach ($r in $script:Results) { Write-E2eLog ("{0,-4} {1} ({2} s){3}" -f $r.Result, $r.Case, $r.Seconds, $(if ($r.Detail) { " -- $($r.Detail)" } else { '' })) }
}

# Whether at least one case ran and every case passed.
function Test-E2eAllPassed {
    $script:Results.Count -gt 0 -and @($script:Results | Where-Object Result -ne 'pass').Count -eq 0
}
