# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words ALLUSERS APPLICATIONFOLDER Authenticode Ekus HKCU HKLM IDCANCEL msiexec MSIINSTALLPERUSER norestart passive PFX pfx pscustomobject TOCTOU

<#
.SYNOPSIS
windows_msi_update_e2e (BPP-M2u; specs/Packaging.md, "Windows Updates"):
the Windows MSI updater and the package guard, end to end, on a real
Windows host.

.DESCRIPTION
Builds an N and an N+1 MSI from one CLI build (build.ps1), signs them with a
development certificate the test creates and trusts for its duration, serves
them as channel 3 lays them out (windows/latest/SHA256SUMS,
windows/v<version>/AgentHarbor-<version>-x64.msi) from a local static
server, and drives ah-update-helper.exe (check, stage, apply), msiexec and
the package guard against real installations:

  per user        N -> N+1 into a custom directory, which is kept
  per machine     N -> N+1 with ALLUSERS=1; the helper runs
                  `msiexec ... /passive ... ALLUSERS=1`, same directory
  refused         a byte-flipped download; one tampered with and its
                  SHA256SUMS line recomputed; one signed by an untrusted
                  certificate of the same O= and EKU; the N package served
                  under the N+1 name. Each exits 11, closes nothing, and the
                  download is deleted
  nothing offered an equal and an older version: no update, no download
  live process    keeps the update pending (exit 12) and survives; once it
                  ends, the update installs
  package guard   `msiexec /i` N+1 during a live process exits 1603 with the
                  guard's line and kills nothing; the final `msiexec /x
                  /qn` during a live process is not refused, kills nothing,
                  keeps its output flowing, logs the processes and leaves
                  the loaded image for deletion at the next restart (exit 0
                  or 3010, see that case); with a user interface its
                  warning's Cancel exits 1602 with every file in place
  turned off      DISABLE_AUTOUPDATER in the process, user and machine
                  environment: exit 10, no request reaches the server
  private copy    `apply` refuses to run from the installation; the staged
                  copy's directory is protected with exactly the user,
                  S-1-5-18 and S-1-5-32-544; the running `apply` process's
                  image is the staged copy; the verified MSI cannot be
                  opened for writing while `apply` runs

Stand-ins (the one stand-in the test needs, and the substitutes for what the
host cannot run):

  - The local static server (server.mjs). Channel 3 is a static bucket: it
    serves files over HTTP GET and nothing else. The test needs it to serve
    a corrupt file, a file signed by an untrusted certificate and an older
    package under a newer name, on demand, and channel 3 cannot; and a pull
    request's CI must not write to R2. server.mjs serves the same files, laid
    out the same way, over the same HTTP GET (no redirects, no generated
    content), and logs each request so the test can prove a request was or
    was not made. The helper is built with this server's address as its feed
    (AH_WINDOWS_UPDATE_FEED; feed.rs accepts plain http only for 127.0.0.1
    and localhost) and with the test certificate's O= and identity EKU
    (the `e2e-test-identity` feature, which no release build enables).
  - The live session. The specification asks for a session with a mock LLM;
    this build has no `ah` (it builds only what the updater test needs, see
    build.ps1), so the test runs the package's own ah-mcp-connector.exe from
    the installation's resources\cli as a JSON-RPC server on stdin/stdout:
    a long-running Agent Harbor process whose image is a file of the
    installation, which is everything the helper's wait, the package guard
    and Windows Installer's files-in-use handling look at. Its output is
    proved to keep flowing with JSON-RPC `ping` round trips.
  - The app's GUI. After a verified package `apply` relaunches
    `Agent Harbor.exe`; the test passes it AH_HOME and NODE_ENV=test (its
    profile goes under the work directory and it registers no protocol
    handler) and then stops every process running from the test's own
    installation directories. It drives the helper directly; the GUI's
    decisions are covered by electron-app/src/main/__tests__/windows-updater.test.ts.

Not automated here (each is reported by name at the end):
  - the GUI's notification and its "install" action: the packaged app's
    Electron fuses turn off the Node inspector that Playwright's _electron
    needs, so the installed app cannot be driven;
  - the UAC prompt of a per-machine update: the test runs elevated, so there
    is none. tests/windows-uac-update/run.ps1 checks it, on a disposable VM
    (BPP-M2u row (k)).

Needs: Windows x64, an elevated session (the test trusts its certificate in
LocalMachine\Root and installs per machine), no Agent Harbor installed, and
for the build cargo, node and Python 3 on PATH and network access (crates,
npm packages, electron-builder's WiX and the timestamp server).

Everything it changes is undone at the end: the products it installed are
uninstalled, its certificates leave the store, DISABLE_AUTOUPDATER is
restored in the user and machine environment, the processes it started are
stopped, and the files it created are removed. A file still loaded by a
process when the final uninstall runs is one Windows Installer moves to
%SystemDrive%\Config.Msi and deletes at the next restart
(PendingFileRenameOperations); that entry stays until the host restarts.

.PARAMETER SkipBuild
Reuse the MSIs and signing certificate of an earlier run's build (-KeepBuild).
#>
[CmdletBinding()]
param(
    [string] $RepoRoot = (Join-Path $PSScriptRoot '../..'),
    [string] $WorkRoot = (Join-Path ([System.IO.Path]::GetTempPath()) 'm2u-e2e'),
    [string] $LogDir = '',
    [int] $Port = 47613,
    [string] $VersionN = '0.6.900',
    [string] $VersionN1 = '0.6.901',
    [string] $SourceRevision = '',
    [switch] $SkipBuild,
    [switch] $KeepBuild
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'common.ps1')

$RepoRoot = (Resolve-Path -LiteralPath $RepoRoot).Path
if (-not $LogDir) { $LogDir = "$WorkRoot-logs" }
New-Item -ItemType Directory -Force -Path $WorkRoot, $LogDir | Out-Null
$script:E2eLogFile = Join-Path $LogDir 'run.log'
Set-Content -LiteralPath $script:E2eLogFile -Value '' -Encoding utf8

# ----------------------------------------------------------------------
# Constants
# ----------------------------------------------------------------------

# The test identity (common.ps1).
$Organization = $E2eOrganization
$IdentityEku = $E2eIdentityEku
$CodeSigningEku = $E2eCodeSigningEku
$UpgradeCode = $E2eUpgradeCode
$PfxPassword = $E2ePfxPassword
$Feed = "http://127.0.0.1:$Port/windows"
$HelperName = 'ah-update-helper.exe'
$LiveName = 'ah-mcp-connector.exe'
$UserSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$UpdatesRoot = Join-Path $env:LOCALAPPDATA 'Agent Harbor\updates'
$UpdateLogsRoot = Join-Path $env:LOCALAPPDATA 'Agent Harbor\update-logs'
$MachineEnvKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$UserEnvKey = 'HKCU:\Environment'

$BuildDir = Join-Path $WorkRoot 'build'
$CertDir = Join-Path $WorkRoot 'certs'
$FeedRoot = Join-Path $WorkRoot 'feed'
$UserDir = Join-Path $WorkRoot 'Per User Dir\Agent Harbor'
$MachineDir = Join-Path $WorkRoot 'Per Machine Dir\Agent Harbor'
$GuiHome = Join-Path $WorkRoot 'gui-home'
$ServerLog = Join-Path $LogDir 'server-requests.jsonl'

Add-Type -Path (Join-Path $PSScriptRoot 'Native.cs')

# ----------------------------------------------------------------------
# Results
# ----------------------------------------------------------------------

$script:NotAutomated = @(
    [pscustomobject]@{ Case = 'the GUI notifies and installs on request'; Why = "the packaged app's Electron fuses turn the Node inspector off, so Playwright's _electron cannot drive the installed app; windows-updater.test.ts covers its logic" }
    [pscustomobject]@{ Case = 'a live session is a mock-LLM ah session'; Why = "this build has no ah.exe (build.ps1 builds only what the updater needs); ah-mcp-connector.exe from resources\cli stands in" }
    [pscustomobject]@{ Case = "per machine: Windows Installer's UAC prompt"; Why = 'the test runs elevated, so there is none; tests/windows-uac-update/run.ps1 checks it on a disposable VM (BPP-M2u row (k))' }
)

# Every case ends by stopping what runs from the test's installations:
# apply relaunches the app once a package is verified, and no case leaves it
# running into the next one (Invoke-Case, common.ps1).
$script:AfterEachCase = { Stop-ProcessesUnderInstallations }

# ----------------------------------------------------------------------
# Processes: only those this test started, and those running from the
# test's own installation directories (the GUI the helper relaunches).
# ----------------------------------------------------------------------

# Stops what runs from the test's installation directories, except the
# given process ids. These are the test's own installations, never anything
# else on the host.
function Stop-ProcessesUnderInstallations {
    param([int[]] $Except = @())
    foreach ($p in Get-ProcessesUnder @($UserDir, $MachineDir)) {
        if ($Except -contains [int] $p.ProcessId) { continue }
        Write-E2eLog "stopping $($p.ExecutablePath) (PID $($p.ProcessId)), started from the test's installation"
        Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
        Wait-Process -Id $p.ProcessId -Timeout 15 -ErrorAction SilentlyContinue
    }
}

# ----------------------------------------------------------------------
# The live process: ah-mcp-connector.exe from resources\cli, speaking
# JSON-RPC on stdin/stdout (see the header).
# ----------------------------------------------------------------------

$script:PingId = 0

function Start-LiveProcess {
    param([string] $InstallDir)
    $exe = Join-Path $InstallDir "resources\cli\$LiveName"
    Assert-That (Test-Path -LiteralPath $exe) "$exe exists"
    $p = Start-Tracked -File $exe -Arguments 'stripe --mode read-only' -Cwd $WorkRoot -RedirectInput
    Assert-That (Test-LiveProcess $p) "the live process $exe answers a ping"
    Write-E2eLog "live process: $exe (PID $($p.Process.Id))"
    $p
}

# Alive, and answering a JSON-RPC ping: its output still flows.
function Test-LiveProcess {
    param($LiveProcess)
    if ($LiveProcess.Process.HasExited) { return $false }
    $script:PingId++
    $from = $LiveProcess.LineCount
    try { $LiveProcess.WriteLine("{`"jsonrpc`":`"2.0`",`"id`":$script:PingId,`"method`":`"ping`"}") } catch { return $false }
    $null -ne $LiveProcess.WaitForLine("`"id`":$script:PingId", 10000, $from)
}

# A process the helper takes for the GUI: it waits for its exit before it
# looks at the installation. It exits by itself after about two seconds,
# as the GUI quits once the package is verified.
function Start-StandInGui {
    Start-Tracked -File "$env:SystemRoot\System32\ping.exe" -Arguments '-n 3 127.0.0.1'
}

# ----------------------------------------------------------------------
# Windows Installer
# ----------------------------------------------------------------------

# The sources of the renames and deletions Windows performs at the next
# restart.
# https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw
function Get-PendingFileRenames {
    $v = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager' -Name PendingFileRenameOperations -ErrorAction SilentlyContinue
    if (-not $v) { return @() }
    $all = @($v.PendingFileRenameOperations)
    # Pairs of (source, destination); an empty destination is a deletion.
    @(for ($i = 0; $i + 1 -lt $all.Count; $i += 2) { $all[$i] })
}

function Install-Msi {
    param([string] $Msi, [string] $Dir, [ValidateSet('user', 'machine')] [string] $Scope, [string] $Log)
    $scopeArgs = if ($Scope -eq 'user') { 'MSIINSTALLPERUSER=1 ALLUSERS=2' } else { 'ALLUSERS=1' }
    Invoke-Msiexec "/i `"$Msi`" /qn /norestart /l*v `"$Log`" $scopeArgs APPLICATIONFOLDER=`"$Dir`""
}

# ----------------------------------------------------------------------
# The feed and the server
# ----------------------------------------------------------------------

# ----------------------------------------------------------------------
# The helper
# ----------------------------------------------------------------------

# Runs the helper to completion. Returns its exit code, its stdout lines and
# the JSON objects among them.
function Invoke-Helper {
    param([string] $Exe, [string[]] $Arguments, [hashtable] $Environment = $null, [int] $TimeoutSeconds = 300)
    $argLine = ($Arguments | ForEach-Object { if ($_ -match '[\s"]') { '"' + $_ + '"' } else { $_ } }) -join ' '
    Write-E2eLog "helper: $Exe $argLine"
    $p = Start-Tracked -File $Exe -Arguments $argLine -Cwd $WorkRoot -Environment $Environment
    if (-not $p.WaitExit($TimeoutSeconds * 1000)) { Stop-Tracked $p; throw "$Exe $argLine did not finish in $TimeoutSeconds s" }
    $out = @($p.Output)
    foreach ($l in $out) { Write-E2eLog "  > $l" }
    foreach ($l in $p.Errors) { Write-E2eLog "  ! $l" }
    $json = @($out | Where-Object { $_.StartsWith('{') } | ForEach-Object { $_ | ConvertFrom-Json })
    [pscustomobject]@{ Code = $p.Process.ExitCode; Lines = $out; Json = $json; Last = $(if ($json.Count) { $json[-1] } else { $null }) }
}

# The environment of every apply: the GUI it relaunches keeps its profile
# under the work directory and registers no protocol handler (see the
# header).
$GuiEnvironment = @{ AH_HOME = $GuiHome; NODE_ENV = 'test' }

function Invoke-Stage {
    param([string] $InstallDir)
    $r = Invoke-Helper -Exe (Join-Path $InstallDir "resources\cli\$HelperName") -Arguments @('stage', '--json')
    Assert-That ($r.Code -eq 0) "stage exits 0 (got $($r.Code): $($r.Lines -join ' '))"
    Assert-That ($r.Last.status -eq 'staged') "stage reports staged"
    $r.Last
}

function Start-Apply {
    param([string] $Staged, [string] $InstallDir, [string] $Version, [int] $GuiPid)
    $argLine = "apply --install-dir `"$InstallDir`" --version $Version --gui-pid $GuiPid"
    Write-E2eLog "helper: $Staged $argLine"
    Start-Tracked -File $Staged -Arguments $argLine -Cwd $WorkRoot -Environment $GuiEnvironment
}

function Complete-Apply {
    param($Apply, [int] $TimeoutSeconds = 900)
    if (-not $Apply.WaitExit($TimeoutSeconds * 1000)) { Stop-Tracked $Apply; throw "apply did not finish in $TimeoutSeconds s" }
    $out = @($Apply.Output)
    foreach ($l in $out) { Write-E2eLog "  > $l" }
    foreach ($l in $Apply.Errors) { Write-E2eLog "  ! $l" }
    $events = @($out | Where-Object { $_.StartsWith('{') } | ForEach-Object { $_ | ConvertFrom-Json })
    $finished = $events | Where-Object { $_.PSObject.Properties['event'] -and $_.event -eq 'finished' } | Select-Object -Last 1
    if (-not $finished) { $finished = [pscustomobject]@{ event = 'none'; status = $null; msiexecExitCode = $null; reason = '(apply reported no finished event)' } }
    [pscustomobject]@{ Code = $Apply.Process.ExitCode; Events = $events; Finished = $finished }
}

function Invoke-Apply {
    param([string] $Staged, [string] $InstallDir, [string] $Version)
    $gui = Start-StandInGui
    $r = Complete-Apply (Start-Apply -Staged $Staged -InstallDir $InstallDir -Version $Version -GuiPid $gui.Process.Id)
    Stop-Tracked $gui
    $r
}

function Get-EventNames($Result) { @($Result.Events | ForEach-Object { $_.event }) }

# Nothing but the staged helper is left in its private directory.
function Assert-NoDownloadLeft {
    param([string] $Staged)
    $left = @(Get-ChildItem -LiteralPath (Split-Path -Parent $Staged) -Force | Where-Object { $_.Name -ne $HelperName })
    Assert-That ($left.Count -eq 0) "the private directory holds nothing but the helper (found: $(Join-Property $left Name))"
}

# ----------------------------------------------------------------------
# State to restore
# ----------------------------------------------------------------------

$script:Server = $null
$script:SavedDisable = @{}
$script:PreexistingUpdateEntries = @()
$script:PreexistingLocalAppDataDir = Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'Agent Harbor')

function Save-DisableValues {
    foreach ($key in $UserEnvKey, $MachineEnvKey) {
        $v = (Get-ItemProperty -LiteralPath $key -Name DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue)
        $script:SavedDisable[$key] = if ($v) { $v.DISABLE_AUTOUPDATER } else { $null }
    }
    $script:SavedDisable['process'] = $env:DISABLE_AUTOUPDATER
}

function Restore-DisableValues {
    foreach ($key in $UserEnvKey, $MachineEnvKey) {
        if (-not $script:SavedDisable.ContainsKey($key)) { continue }
        $old = $script:SavedDisable[$key]
        if ($null -eq $old) { Remove-ItemProperty -LiteralPath $key -Name DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue }
        else { Set-ItemProperty -LiteralPath $key -Name DISABLE_AUTOUPDATER -Value $old }
    }
    if ($script:SavedDisable.ContainsKey('process')) { $env:DISABLE_AUTOUPDATER = $script:SavedDisable['process'] }
}

function Get-UpdateEntries {
    @(foreach ($d in $UpdatesRoot, $UpdateLogsRoot) {
            if (Test-Path -LiteralPath $d) { Get-ChildItem -LiteralPath $d -Force | ForEach-Object { $_.FullName } }
        })
}

function Invoke-Cleanup {
    Write-E2eLog '=== cleanup'
    foreach ($p in $script:Started) { Stop-Tracked $p }
    Stop-ProcessesUnderInstallations
    foreach ($product in @(Get-InstalledProducts)) {
        # The test refused to start with any Agent Harbor installed, so every
        # product found now is one it installed.
        $code = Invoke-Msiexec "/x $($product.ProductCode) /qn /norestart /l*v `"$(Join-Path $LogDir "cleanup-uninstall-$($product.ProductCode).log")`""
        if ($code -notin 0, 1605, 3010) { Write-E2eLog "cleanup: uninstalling $($product.ProductCode) exited $code" }
    }
    Restore-DisableValues
    Remove-E2eTrustedRoots
    foreach ($e in Get-UpdateEntries) {
        if ($script:PreexistingUpdateEntries -notcontains $e) { Remove-Item -LiteralPath $e -Recurse -Force -ErrorAction SilentlyContinue }
    }
    if (-not $script:PreexistingLocalAppDataDir) {
        Remove-Item -LiteralPath (Join-Path $env:LOCALAPPDATA 'Agent Harbor') -Recurse -Force -ErrorAction SilentlyContinue
    }
    foreach ($d in $UserDir, $MachineDir, $FeedRoot, $GuiHome, (Split-Path -Parent $UserDir), (Split-Path -Parent $MachineDir)) {
        if (Test-Path -LiteralPath $d) { Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue }
        if (Test-Path -LiteralPath $d) { Write-E2eLog "cleanup: $d could not be removed" }
    }
    if (-not $KeepBuild) {
        foreach ($d in $BuildDir, $CertDir) { if (Test-Path -LiteralPath $d) { Remove-Item -LiteralPath $d -Recurse -Force } }
    }
}

# ----------------------------------------------------------------------
# Preconditions
# ----------------------------------------------------------------------

if (-not $IsWindows) { throw 'windows_msi_update_e2e runs on Windows only' }
$principal = [System.Security.Principal.WindowsPrincipal]::new([System.Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'windows_msi_update_e2e needs an elevated session (it trusts its certificate machine-wide and installs per machine)'
}
$existing = @(Get-InstalledProducts)
if ($existing.Count) {
    throw "Agent Harbor is installed on this computer ($(Join-Property $existing ProductCode)); the test installs, upgrades and removes Agent Harbor, so it runs only where none is installed"
}
foreach ($d in $UserDir, $MachineDir) {
    if (Test-Path -LiteralPath $d) { throw "$d exists; remove it or choose another -WorkRoot" }
}
$script:PreexistingUpdateEntries = Get-UpdateEntries

$exitCode = 1
try {
    Save-DisableValues
    Remove-Item Env:DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue
    foreach ($key in $UserEnvKey, $MachineEnvKey) { Remove-ItemProperty -LiteralPath $key -Name DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue }

    # ------------------------------------------------------------------
    # Certificates: the signer, trusted machine-wide for the test, and an
    # untrusted one with the same O= and EKUs.
    # ------------------------------------------------------------------
    New-Item -ItemType Directory -Force -Path $CertDir | Out-Null
    $signerPfx = Join-Path $CertDir 'signer.pfx'
    $untrustedPfx = Join-Path $CertDir 'untrusted.pfx'
    if (-not $SkipBuild -or -not (Test-Path -LiteralPath $signerPfx)) {
        if ($SkipBuild) { throw "-SkipBuild needs the certificate of the earlier build in $CertDir" }
        New-E2eCertificatePfx -Subject "CN=$Organization, O=$Organization, C=US" -Ekus @($CodeSigningEku, $IdentityEku) -Path $signerPfx -Password $PfxPassword
    }
    if (-not (Test-Path -LiteralPath $untrustedPfx)) {
        New-E2eCertificatePfx -Subject "CN=$Organization Untrusted, O=$Organization, C=US" -Ekus @($CodeSigningEku, $IdentityEku) -Path $untrustedPfx -Password $PfxPassword
    }
    $signer = Import-E2eSigningCertificate -Path $signerPfx -Password $PfxPassword
    $untrusted = Import-E2eSigningCertificate -Path $untrustedPfx -Password $PfxPassword
    Add-E2eTrustedRoot $signer

    # ------------------------------------------------------------------
    # Build
    # ------------------------------------------------------------------
    $msis = Invoke-E2eBuild -RepoRoot $RepoRoot -BuildDir $BuildDir -Feed $Feed -SigningPfx $signerPfx `
        -VersionN $VersionN -VersionN1 $VersionN1 -SourceRevision $SourceRevision -SkipBuild:$SkipBuild
    $msiN = $msis.N
    $msiN1 = $msis.N1

    # The refused variants of N+1.
    $variants = Join-Path $BuildDir 'variants'
    New-Item -ItemType Directory -Force -Path $variants | Out-Null
    $flipped = Join-Path $variants 'flipped.msi'
    Copy-Item -LiteralPath $msiN1 -Destination $flipped -Force
    $bytes = [System.IO.File]::ReadAllBytes($flipped)
    # The middle of the package lies in its embedded cabinet, which the
    # signature covers; the test checks that it did change the verdict.
    $at = [int]($bytes.Length / 2)
    $bytes[$at] = $bytes[$at] -bxor 0xFF
    [System.IO.File]::WriteAllBytes($flipped, $bytes)
    $flippedStatus = (Get-AuthenticodeSignature -LiteralPath $flipped).Status
    if ($flippedStatus -ne 'HashMismatch') { throw "the byte-flipped MSI's signature is $flippedStatus, not HashMismatch" }
    $untrustedMsi = Join-Path $variants 'untrusted.msi'
    Copy-Item -LiteralPath $msiN1 -Destination $untrustedMsi -Force
    Set-E2eSignature -Path $untrustedMsi -Certificate $untrusted

    # ------------------------------------------------------------------
    # The server
    # ------------------------------------------------------------------
    $script:Server = Start-E2eServer -FeedRoot $FeedRoot -Port $Port -Log $ServerLog

    # ==================================================================
    # Per user
    # ==================================================================
    $userHelper = Join-Path $UserDir "resources\cli\$HelperName"
    $script:Staged = $null

    Invoke-Case 'per user: N installs into a custom directory' {
        $code = Install-Msi -Msi $msiN -Dir $UserDir -Scope user -Log (Join-Path $LogDir 'install-N-user.log')
        Assert-That ($code -eq 0) "msiexec /i N exits 0 (got $code)"
        $p = Get-SingleProduct
        Assert-That ($p.Version -like "$VersionN*") "version $VersionN is installed (got $($p.Version))"
        Assert-That ($p.AssignmentType -eq '0') "per user (AssignmentType $($p.AssignmentType))"
        Assert-That (Test-SameDir $p.InstallLocation $UserDir) "InstallLocation is $UserDir (got $($p.InstallLocation))"
        Assert-That (Test-Path -LiteralPath $userHelper) "$userHelper is installed"
        $sig = Get-AuthenticodeSignature -LiteralPath $userHelper
        Assert-That ($sig.Status -eq 'Valid') "the installed helper is signed by the test signer ($($sig.Status))"
    }

    Invoke-Case 'DISABLE_AUTOUPDATER in the process, user and machine environment sends no request' {
        Set-Feed -Version $VersionN1 -Msi $msiN1
        foreach ($source in 'process', 'user', 'machine') {
            $before = @(Get-ServerRequests).Count
            $envForChild = $null
            switch ($source) {
                'process' { $envForChild = @{ DISABLE_AUTOUPDATER = '1' } }
                'user' { Set-ItemProperty -LiteralPath $UserEnvKey -Name DISABLE_AUTOUPDATER -Value 'true' }
                'machine' { Set-ItemProperty -LiteralPath $MachineEnvKey -Name DISABLE_AUTOUPDATER -Value '1' }
            }
            try {
                $check = Invoke-Helper -Exe $userHelper -Arguments @('check', '--json') -Environment $envForChild
                Assert-That ($check.Code -eq 10) "$source`: check exits 10 (got $($check.Code))"
                Assert-That ($check.Last.status -eq 'disabled' -and $check.Last.source -eq $source) "$source`: check reports disabled by $source (got $($check.Lines -join ' '))"
                $stage = Invoke-Helper -Exe $userHelper -Arguments @('stage', '--json') -Environment $envForChild
                Assert-That ($stage.Code -eq 10) "$source`: stage exits 10 (got $($stage.Code))"
            } finally {
                if ($source -eq 'user') { Remove-ItemProperty -LiteralPath $UserEnvKey -Name DISABLE_AUTOUPDATER }
                if ($source -eq 'machine') { Remove-ItemProperty -LiteralPath $MachineEnvKey -Name DISABLE_AUTOUPDATER }
            }
            $after = @(Get-RequestsSince $before)
            Assert-That ($after.Count -eq 0) "$source`: no request reached the server (got $(Join-Property $after url))"
        }
        # And a check with it unset does reach the server: the cases above
        # proved something.
        $before = @(Get-ServerRequests).Count
        $check = Invoke-Helper -Exe $userHelper -Arguments @('check', '--json')
        Assert-That ($check.Code -eq 0) "with it unset, check exits 0 (got $($check.Code))"
        Assert-That (@(Get-RequestsSince $before).Count -ge 1) 'with it unset, check sends a request'
    }

    Invoke-Case 'an equal or an older version offers nothing and downloads nothing' {
        foreach ($case in @(
                @{ Name = 'equal'; Version = $VersionN; Msi = $msiN; Hash = '' },
                @{ Name = 'older'; Version = '0.6.899'; Msi = ''; Hash = ('ab' * 32) })) {
            Set-Feed -Version $case.Version -Msi $case.Msi -Hash $case.Hash
            $before = @(Get-ServerRequests).Count
            $check = Invoke-Helper -Exe $userHelper -Arguments @('check', '--json')
            Assert-That ($check.Code -eq 0 -and $check.Last.status -eq 'up-to-date') "$($case.Name): check reports up-to-date (got $($check.Lines -join ' '))"
            $staged = (Invoke-Stage -InstallDir $UserDir).helper
            $apply = Invoke-Apply -Staged $staged -InstallDir $UserDir -Version $VersionN1
            # apply re-reads SHA256SUMS and stops: there is nothing to install.
            Assert-That ($apply.Code -eq 0 -and "$($apply.Finished.reason)".Contains('is up to date')) "$($case.Name): apply finds Agent Harbor up to date (got $($apply.Code): $($apply.Finished.reason))"
            Assert-That ((Get-EventNames $apply) -notcontains 'verified') "$($case.Name): apply verified nothing"
            Assert-NoDownloadLeft $staged
            $reqs = @(Get-RequestsSince $before)
            $downloads = @($reqs | Where-Object { $_.url -notlike '*/latest/SHA256SUMS' })
            Assert-That ($downloads.Count -eq 0) "$($case.Name): only SHA256SUMS was fetched (got $(Join-Property $reqs url))"
            Assert-That ((Get-SingleProduct).Version -like "$VersionN*") "$($case.Name): N is still installed"
        }
    }

    Invoke-Case 'check offers N+1 for the per-user installation' {
        Set-Feed -Version $VersionN1 -Msi $msiN1
        $check = Invoke-Helper -Exe $userHelper -Arguments @('check', '--json')
        Assert-That ($check.Code -eq 0) "check exits 0 (got $($check.Code))"
        $c = $check.Last
        Assert-That ($c.status -eq 'available' -and $c.version -eq $VersionN1) "check offers $VersionN1 (got $($check.Lines -join ' '))"
        Assert-That ($c.installed -eq $VersionN -and $c.scope -eq 'user') "installed $VersionN per user (got $($c.installed), $($c.scope))"
        Assert-That (Test-SameDir $c.installDir $UserDir) "installDir is $UserDir (got $($c.installDir))"
    }

    Invoke-Case 'stage: a private copy whose directory grants only the user, SYSTEM and Administrators' {
        $s = Invoke-Stage -InstallDir $UserDir
        $script:Staged = $s.helper
        $dir = Split-Path -Parent $s.helper
        Assert-That (Test-SameDir (Split-Path -Parent $dir) $UpdatesRoot) "the copy is under $UpdatesRoot (got $dir)"
        Assert-That ((Split-Path -Leaf $dir) -match '^[0-9a-f]{32}$') "its directory name is 128 random bits (got $(Split-Path -Leaf $dir))"
        Assert-That ((Get-FileHash -LiteralPath $s.helper).Hash -eq (Get-FileHash -LiteralPath $userHelper).Hash) 'the copy is the installed helper'
        $acl = Get-Acl -LiteralPath $dir
        Assert-That $acl.AreAccessRulesProtected 'the ACL is protected from inheritance'
        $owner = ([System.Security.Principal.NTAccount] $acl.Owner).Translate([System.Security.Principal.SecurityIdentifier]).Value
        Assert-That ($owner -eq $UserSid) "the owner is the user (got $owner)"
        $rules = @($acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]))
        $sids = @($rules | ForEach-Object { $_.IdentityReference.Value } | Sort-Object -Unique)
        $want = @($UserSid, 'S-1-5-18', 'S-1-5-32-544' | Sort-Object -Unique)
        Assert-That ($rules.Count -eq 3 -and @(Compare-Object $sids $want).Count -eq 0) "exactly three ACEs, for the user, S-1-5-18 and S-1-5-32-544 (got $($rules | ForEach-Object { "$($_.IdentityReference.Value):$($_.AccessControlType):$($_.FileSystemRights)" }))"
        foreach ($r in $rules) {
            Assert-That ($r.AccessControlType -eq 'Allow' -and -not $r.IsInherited -and ($r.FileSystemRights -band [System.Security.AccessControl.FileSystemRights]::FullControl) -eq [System.Security.AccessControl.FileSystemRights]::FullControl) "$($r.IdentityReference.Value) is an explicit FullControl allow"
        }
    }

    Invoke-Case 'apply runs only from the private copy' {
        $before = @(Get-ServerRequests).Count
        $r = Invoke-Helper -Exe $userHelper -Arguments @('apply', '--install-dir', $UserDir, '--version', $VersionN1, '--gui-pid', "$PID")
        Assert-That ($r.Code -eq 11) "apply from the installation exits 11 (got $($r.Code))"
        Assert-That (($r.Lines -join ' ') -match 'private copy') "it names the private copy (got $($r.Lines -join ' '))"
        Assert-That (@(Get-RequestsSince $before).Count -eq 0) 'it sent no request'
    }

    Invoke-Case 'a direct msiexec /i N+1 during a live process exits 1603 and kills nothing' {
        $live = Start-LiveProcess -InstallDir $UserDir
        try {
            $log = Join-Path $LogDir 'direct-install-during-live.log'
            $code = Install-Msi -Msi $msiN1 -Dir $UserDir -Scope user -Log $log
            Assert-That ($code -eq 1603) "msiexec exits 1603 (got $code)"
            $text = Read-MsiLog $log
            Assert-That ($text.Contains('AhRefuseWhileRunning:')) "the log carries the guard's AhRefuseWhileRunning: line"
            Assert-That ($text -match [regex]::Escape("$($live.Process.Id)")) "the log names the live process's PID $($live.Process.Id)"
            Assert-That (Test-LiveProcess $live) 'the live process is alive and its output flows'
            Assert-That ((Get-SingleProduct).Version -like "$VersionN*") 'N is still installed'
        } finally { Stop-Tracked $live }
    }

    Invoke-Case 'corrupt downloads are refused; nothing is closed; the file is deleted' {
        Assert-That ($null -ne $script:Staged) 'a staged helper exists'
        $live = Start-LiveProcess -InstallDir $UserDir
        try {
            foreach ($case in @(
                    @{ Name = 'byte-flipped'; Msi = $flipped; Hash = (Get-Sha256 $msiN1); Reason = 'does not match its published checksum' },
                    @{ Name = 'tampered, line recomputed'; Msi = $flipped; Hash = ''; Reason = "is not signed by $Organization" },
                    @{ Name = 'untrusted signer'; Msi = $untrustedMsi; Hash = ''; Reason = "is not signed by $Organization" },
                    @{ Name = 'N renamed N+1'; Msi = $msiN; Hash = ''; Reason = "but its name says $VersionN1" })) {
                Set-Feed -Version $VersionN1 -Msi $case.Msi -Hash $case.Hash
                $before = @(Get-ServerRequests).Count
                $r = Invoke-Apply -Staged $script:Staged -InstallDir $UserDir -Version $VersionN1
                Assert-That ($r.Code -eq 11) "$($case.Name): apply exits 11 (got $($r.Code))"
                $reason = "$($r.Finished.reason)"
                Assert-That ($reason.Contains($case.Reason)) "$($case.Name): the reason says '$($case.Reason)' (got '$reason')"
                Assert-That ((Get-EventNames $r) -notcontains 'verified') "$($case.Name): nothing was verified"
                $downloads = @(Get-RequestsSince $before | Where-Object { $_.url -like "*/v$VersionN1/*" })
                Assert-That ($downloads.Count -eq 1) "$($case.Name): the package was downloaded once"
                Assert-NoDownloadLeft $script:Staged
                Assert-That (Test-LiveProcess $live) "$($case.Name): the live process is alive and its output flows"
                $others = @(Get-ProcessesUnder @($UserDir) | Where-Object { $_.ProcessId -ne $live.Process.Id })
                Assert-That ($others.Count -eq 0) "$($case.Name): no app was relaunched (found $(Join-Property $others ExecutablePath))"
                Assert-That ((Get-SingleProduct).Version -like "$VersionN*") "$($case.Name): N is still installed"
            }
        } finally { Stop-Tracked $live }
    }

    Invoke-Case 'a live process keeps the update pending and survives; the MSI is held against writing; apply runs from the private copy' {
        Set-Feed -Version $VersionN1 -Msi $msiN1
        $live = Start-LiveProcess -InstallDir $UserDir
        try {
            $gui = Start-StandInGui
            $apply = Start-Apply -Staged $script:Staged -InstallDir $UserDir -Version $VersionN1 -GuiPid $gui.Process.Id
            Assert-That ($null -ne $apply.WaitForLine('"event":"waiting"', 300000, 0)) 'apply verifies the package and waits'
            # The running apply is the private copy.
            $image = (Get-Process -Id $apply.Process.Id).Path
            Assert-That (Test-SameDir $image $script:Staged) "the apply process's image is the staged copy (got $image)"
            # The verified package cannot be opened for writing.
            $msiPath = Join-Path (Split-Path -Parent $script:Staged) "AgentHarbor-$VersionN1-x64.msi"
            Assert-That (Test-Path -LiteralPath $msiPath) "$msiPath was downloaded"
            $denied = $false
            try {
                $fs = [System.IO.File]::Open($msiPath, 'Open', 'ReadWrite', 'ReadWrite')
                $fs.Dispose()
            } catch [System.IO.IOException] {
                $denied = ($_.Exception.HResult -band 0xFFFF) -eq 32
                Write-E2eLog "write-open of the verified MSI: $($_.Exception.Message)"
            }
            Assert-That $denied 'opening the verified MSI for writing fails with a sharing violation'
            $r = Complete-Apply $apply
            Stop-Tracked $gui
            Assert-That ($r.Code -eq 12) "apply exits 12, still running (got $($r.Code))"
            Assert-That ("$($r.Finished.reason)".Contains($LiveName)) "the reason names $LiveName (got '$($r.Finished.reason)')"
            Assert-That ((Get-EventNames $r) -notcontains 'installing') 'msiexec did not run'
            Assert-That (Test-LiveProcess $live) 'the live process is alive and its output flows'
            Assert-That ((Get-SingleProduct).Version -like "$VersionN*") 'N is still installed'
            Assert-NoDownloadLeft $script:Staged
        } finally {
            Stop-Tracked $live
            # apply relaunches the app once the package is verified.
            Stop-ProcessesUnderInstallations
        }
    }

    Invoke-Case 'per user: N -> N+1 once nothing runs, in the same directory' {
        Stop-ProcessesUnderInstallations
        Set-Feed -Version $VersionN1 -Msi $msiN1
        $before = @(Get-ServerRequests).Count
        $r = Invoke-Apply -Staged $script:Staged -InstallDir $UserDir -Version $VersionN1
        Assert-That ($r.Code -eq 0) "apply exits 0 (got $($r.Code): $($r.Finished.reason))"
        Assert-That ($r.Finished.msiexecExitCode -eq 0) "msiexec exited 0 (got $($r.Finished.msiexecExitCode))"
        $names = Get-EventNames $r
        foreach ($e in 'checking', 'verified', 'waiting', 'installing', 'finished') { Assert-That ($names -contains $e) "apply reports $e" }
        $installing = $r.Events | Where-Object { $_.event -eq 'installing' }
        Assert-That ($installing.scope -eq 'user') 'it installs per user'
        $p = Get-SingleProduct
        Assert-That ($p.Version -like "$VersionN1*") "N+1 is installed (got $($p.Version))"
        Assert-That ($p.AssignmentType -eq '0') 'still per user'
        Assert-That (Test-SameDir $p.InstallLocation $UserDir) "the custom directory is kept (got $($p.InstallLocation))"
        Assert-That (Test-Path -LiteralPath $userHelper) 'the helper is in place'
        Assert-NoDownloadLeft $script:Staged
        $result = Get-Content -Raw -LiteralPath (Join-Path $UpdatesRoot 'last-result.json') | ConvertFrom-Json
        Assert-That ($result.version -eq $VersionN1 -and $result.status -eq 0) "last-result.json records $VersionN1, status 0"
        $downloads = @(Get-RequestsSince $before | Where-Object { $_.url -eq "/windows/v$VersionN1/AgentHarbor-$VersionN1-x64.msi" })
        Assert-That ($downloads.Count -eq 1) 'the package was downloaded once from windows/v<N+1>/'
        Copy-Item -LiteralPath $result.log -Destination (Join-Path $LogDir 'apply-user-msiexec.log') -ErrorAction SilentlyContinue
    }

    Invoke-Case "final uninstall with a user interface: the guard's warning, Cancel exits 1602 with every file in place" {
        $p = Get-SingleProduct
        $live = Start-LiveProcess -InstallDir $UserDir
        try {
            $filesBefore = @(Get-ChildItem -LiteralPath $UserDir -Recurse -File -Force | ForEach-Object { "$($_.FullName)|$($_.Length)" })
            $log = Join-Path $LogDir 'uninstall-cancel.log'
            $r = [M2uE2e.Msi]::UninstallAnsweringCancel($p.ProductCode, $log)
            Write-E2eLog "uninstall answering Cancel: $($r.Item1); shown: $($r.Item2 -join ' | ')"
            Assert-That ($r.Item1 -eq 1602) "the uninstall ends with 1602 (got $($r.Item1))"
            $shown = $r.Item2 -join "`n"
            Assert-That ($shown.Contains('Agent Harbor is running') -and $shown.Contains($LiveName)) "the warning names the running $LiveName (got '$shown')"
            $filesAfter = @(Get-ChildItem -LiteralPath $UserDir -Recurse -File -Force | ForEach-Object { "$($_.FullName)|$($_.Length)" })
            Assert-That (@(Compare-Object $filesBefore $filesAfter).Count -eq 0) "every file is in place ($($filesBefore.Count) files)"
            Assert-That ((Get-SingleProduct).Version -like "$VersionN1*") 'N+1 is still installed'
            Assert-That (Test-LiveProcess $live) 'the live process is alive and its output flows'
        } finally { Stop-Tracked $live }
    }

    Invoke-Case 'final msiexec /x /qn during a live process: not refused, kills nothing, keeps its output flowing, logs the processes' {
        $p = Get-SingleProduct
        $live = Start-LiveProcess -InstallDir $UserDir
        $liveExe = Join-Path $UserDir "resources\cli\$LiveName"
        $pendingBefore = @(Get-PendingFileRenames)
        try {
            $log = Join-Path $LogDir 'uninstall-during-live.log'
            $code = Invoke-Msiexec "/x $($p.ProductCode) /qn /norestart /l*v `"$log`""
            # Measured on Windows 11 (win-ci-bare-001, 2026-11-27): Windows
            # Installer moves a loaded image it cannot delete into
            # %SystemDrive%\Config.Msi and deletes it at the next restart, and
            # then exits 0; it exits 3010 only when a file cannot be moved
            # either (one held open without FILE_SHARE_DELETE, such as the
            # GUI's app.asar). Either way nothing is stopped.
            Assert-That ($code -in 0, 3010) "msiexec /x exits 0 or 3010 (got $code)"
            $text = Read-MsiLog $log
            Assert-That ($text -match "AhRefuseWhileRunning:.*$([regex]::Escape("$($live.Process.Id)"))") "the log lists the live process (PID $($live.Process.Id))"
            Assert-That ($text.Contains('AhRefuseWhileRunning: continuing')) 'the guard continued'
            Assert-That ($text.Contains('Agent Harbor is running')) "the log carries the warning's text"
            Assert-That (@(Get-InstalledProducts).Count -eq 0) 'the product is no longer registered'
            Assert-That (Test-LiveProcess $live) 'the live process is alive and its output still flows'
            Assert-That (Test-LiveProcess $live) 'and again'
            # Windows Installer cannot delete a loaded image: it moves it out
            # of the way (to %SystemDrive%\Config.Msi) or leaves it, and
            # deletes it at the next restart through PendingFileRenameOperations.
            $pending = @(Get-PendingFileRenames | Where-Object { $pendingBefore -notcontains $_ })
            Write-E2eLog "deletions scheduled for the restart: $($pending -join ', '); $liveExe $(if (Test-Path -LiteralPath $liveExe) { 'is in place' } else { 'was moved' })"
            Assert-That ($pending.Count -ge 1) 'the uninstall scheduled the loaded files for deletion at the next restart'
            Assert-That ($text -match 'Scheduling reboot operation: Deleting file') 'the log records the deletion at the next restart'
            Assert-That (-not (Test-Path -LiteralPath $userHelper)) "$userHelper, which nothing had loaded, is removed now"
        } finally { Stop-Tracked $live }
        # The file left for the restart, now that nothing has it loaded.
        if (Test-Path -LiteralPath $UserDir) { Remove-Item -LiteralPath $UserDir -Recurse -Force }
    }

    # ==================================================================
    # Per machine
    # ==================================================================
    $machineHelper = Join-Path $MachineDir "resources\cli\$HelperName"

    Invoke-Case 'per machine: N -> N+1 with ALLUSERS=1 /passive, in the same directory' {
        Set-Feed -Version $VersionN1 -Msi $msiN1
        $code = Install-Msi -Msi $msiN -Dir $MachineDir -Scope machine -Log (Join-Path $LogDir 'install-N-machine.log')
        Assert-That ($code -eq 0) "msiexec /i N ALLUSERS=1 exits 0 (got $code)"
        $p = Get-SingleProduct
        Assert-That ($p.AssignmentType -eq '1') "per machine (AssignmentType $($p.AssignmentType))"
        $check = Invoke-Helper -Exe $machineHelper -Arguments @('check', '--json')
        Assert-That ($check.Last.status -eq 'available' -and $check.Last.scope -eq 'machine') "check offers $VersionN1 per machine (got $($check.Lines -join ' '))"
        $staged = (Invoke-Stage -InstallDir $MachineDir).helper
        $logsBefore = @(Get-ChildItem -LiteralPath $UpdateLogsRoot -Filter '*.log' -ErrorAction SilentlyContinue | ForEach-Object FullName)
        $r = Invoke-Apply -Staged $staged -InstallDir $MachineDir -Version $VersionN1
        Assert-That ($r.Code -eq 0) "apply exits 0 (got $($r.Code): $($r.Finished.reason))"
        $installing = $r.Events | Where-Object { $_.event -eq 'installing' }
        Assert-That ($installing.scope -eq 'machine') 'it installs per machine'
        $helperLogs = @(Get-ChildItem -LiteralPath $UpdateLogsRoot -Filter '*.log' | Where-Object { $logsBefore -notcontains $_.FullName -and $_.Name -notlike '*-msiexec.log' })
        $cmd = ($helperLogs | ForEach-Object { Get-Content -LiteralPath $_.FullName }) | Where-Object { $_ -match 'msiexec /i ' } | Select-Object -Last 1
        Write-E2eLog "helper's msiexec line: $cmd"
        Assert-That ($null -ne $cmd) "the helper logged its msiexec command line"
        Assert-That ($cmd -match ' /passive ' -and $cmd -match ' ALLUSERS=1 ' -and $cmd -notmatch 'MSIINSTALLPERUSER' -and $cmd.Contains("APPLICATIONFOLDER=`"$($MachineDir.TrimEnd('\'))`"")) 'msiexec ran with /passive ALLUSERS=1 APPLICATIONFOLDER=<the directory>'
        $p = Get-SingleProduct
        Assert-That ($p.Version -like "$VersionN1*") "N+1 is installed (got $($p.Version))"
        Assert-That ($p.AssignmentType -eq '1') 'still per machine'
        Assert-That (Test-SameDir $p.InstallLocation $MachineDir) "the same directory (got $($p.InstallLocation))"
        Assert-NoDownloadLeft $staged
        Stop-ProcessesUnderInstallations
        $code = Invoke-Msiexec "/x $($p.ProductCode) /qn /norestart /l*v `"$(Join-Path $LogDir 'uninstall-machine.log')`""
        Assert-That ($code -eq 0) "the final uninstall with nothing running exits 0 (got $code)"
    }

    $exitCode = if (Test-E2eAllPassed) { 0 } else { 1 }
} catch {
    Write-E2eLog "ERROR $($_.Exception.Message) ($($_.InvocationInfo.ScriptName):$($_.InvocationInfo.ScriptLineNumber))"
    $exitCode = 1
} finally {
    try { Invoke-Cleanup } catch { Write-E2eLog "cleanup failed: $($_.Exception.Message)"; $exitCode = 1 }
    Write-E2eResults
    foreach ($n in $script:NotAutomated) { Write-E2eLog "N/A  $($n.Case) -- $($n.Why)" }
    Write-E2eLog "logs: $LogDir"
}
exit $exitCode
