# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words ALLUSERS Authenticode icacls msiexec pscustomobject

<#
.SYNOPSIS
windows_uac_update's in-guest driver (BPP-M2u row (k); specs/Packaging.md,
"Windows Updates"). The host (host/uac_host.nim) runs it over ssh, elevated,
in a VM restored from the warm baseline, one action at a time; between
start-step and finish-step the host reads UAC's prompt from the VM's screen
and answers it with the VM's keyboard.

.DESCRIPTION
What the whole test proves and does not prove is in host/uac_host.nim's
header. This script's part:

  prepare      refuses unless -ThisIsADisposableVm is passed and the guest is
               as the baseline left it (uac-common.ps1); trusts the test
               certificate (signer.cer) in LocalMachine\Root; checks that both
               MSIs are validly signed and timestamped; copies the scripts the
               test account runs; serves the feed (tests/windows-msi-update-e2e
               server.mjs, run by a SYSTEM task so it outlives the ssh
               session) with 0.6.901 as the latest release. Prints the
               publisher name UAC must show (the signer's simple name, as
               Get-AuthenticodeSignature reports it).
  start-step   registers and starts an interactive scheduled task ("run only
               when the user is logged on", unelevated) for the test account,
               which runs user-step.ps1: install (N per machine), decline or
               accept (the update to N+1). Returns at once.
  finish-step  waits for that step's record and asserts on it (the version
               installed, the app running again from the same directory,
               last-result.json's msiexec code 1602 or 1625 on a decline,
               N+1 on an accept); prints the case's result as JSON.
  collect      gathers the evidence (records, logs, last-result.json copies,
               msiexec and helper logs, the feed's request log) under
               <WorkRoot>\evidence.

Nothing is undone: the host discards the VM after the run.

Inputs the host copies in before prepare: <WorkRoot>\build\AgentHarbor-<N>-x64.msi
and -<N+1>-x64.msi, <WorkRoot>\certs\signer.cer, this directory, and
tests/windows-msi-update-e2e (common.ps1, Native.cs, server.mjs) as
<WorkRoot>\e2e.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [ValidateSet('prepare', 'start-step', 'finish-step', 'collect')] [string] $Action,
    [Parameter(Mandatory)] [ValidateSet('uac-admin', 'uac-user')] [string] $Account,
    [switch] $ThisIsADisposableVm,
    [ValidateSet('install', 'decline', 'accept')] [string] $Step = 'install',
    [string] $WorkRoot = 'C:\ah-uac',
    [string] $Node = '',
    [int] $Port = 47613,
    [string] $VersionN = '0.6.900',
    [string] $VersionN1 = '0.6.901',
    # How long one step (one task) may take.
    [int] $StepTimeoutSeconds = 1800
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'uac-common.ps1')

# The refusal that guards everything else comes first, before anything is
# read from the work directory.
if (-not $ThisIsADisposableVm) {
    [Console]::Error.WriteLine("windows_uac_update refuses to run: $UacDisposableVmRefusal")
    exit 2
}

$E2eDir = Join-Path $WorkRoot 'e2e'
. (Join-Path $E2eDir 'common.ps1')

Add-Type -Path (Join-Path $E2eDir 'Native.cs')
$UpgradeCode = $E2eUpgradeCode
$Feed = "http://127.0.0.1:$Port/windows"
$BuildDir = Join-Path $WorkRoot 'build'
$FeedRoot = Join-Path $WorkRoot 'feed'
$ScriptsDir = Join-Path $WorkRoot 'scripts'
$ExchangeDir = Join-Path $WorkRoot 'exchange'
$ResultsDir = Join-Path $WorkRoot 'results'
$EvidenceDir = Join-Path $WorkRoot 'evidence'
$GuiHome = Join-Path $ExchangeDir 'gui-home'
$ServerLog = Join-Path $ExchangeDir 'server-requests.jsonl'
$TaskPath = '\AgentHarborUacTest\'
$InstallDir = Join-Path $env:ProgramFiles 'Agent Harbor'
$MsiN = Join-Path $BuildDir "AgentHarbor-$VersionN-x64.msi"
$MsiN1 = Join-Path $BuildDir "AgentHarbor-$VersionN1-x64.msi"
New-Item -ItemType Directory -Force -Path $ResultsDir | Out-Null
$script:E2eLogFile = Join-Path $ResultsDir 'driver.log'

# icacls with a check; grants are by SID so no account name is parsed.
function Invoke-Icacls {
    param([string[]] $Arguments)
    $out = & icacls @Arguments 2>&1
    if ($LASTEXITCODE -ne 0) { throw "icacls $($Arguments -join ' ') failed ($LASTEXITCODE): $out" }
}

function Get-AccountSid {
    $u = Get-UacLocalAccount $Account
    if (-not $u) { throw "the local account $Account does not exist" }
    "$($u.SID)"
}

# ----------------------------------------------------------------------
# prepare
# ----------------------------------------------------------------------

function Invoke-Prepare {
    $facts = Get-UacDriverFacts -Account $Account -UpgradeCode $UpgradeCode -Node $Node
    $facts.DisposableVm = [bool] $ThisIsADisposableVm
    $refusals = @(Get-UacDriverRefusals $facts)
    if ($refusals.Count) {
        foreach ($r in $refusals) { [Console]::Error.WriteLine("windows_uac_update refuses to run: $r") }
        exit 2
    }
    $sid = $facts.AccountSid

    # The test certificate (its public part only), trusted machine-wide.
    $cer = Join-Path $WorkRoot 'certs\signer.cer'
    $cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($cer)
    Add-E2eTrustedRoot $cert

    # Both packages, validly signed and timestamped now that the root is
    # trusted; the publisher UAC must show for them.
    Assert-E2ePackagesSigned @($MsiN, $MsiN1)
    $sig = Get-AuthenticodeSignature -LiteralPath $MsiN1
    $publisher = $sig.SignerCertificate.GetNameInfo([System.Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
    Write-E2eLog "the packages' signer: $($sig.SignerCertificate.Subject); UAC must show '$publisher'"

    # What the test account reads and writes.
    New-Item -ItemType Directory -Force -Path $ScriptsDir, $ExchangeDir, $GuiHome | Out-Null
    foreach ($f in (Join-Path $E2eDir 'common.ps1'), (Join-Path $E2eDir 'Native.cs'), (Join-Path $PSScriptRoot 'user-step.ps1')) {
        Copy-Item -LiteralPath $f -Destination $ScriptsDir -Force
    }
    Invoke-Icacls @($WorkRoot, '/grant', "*$($sid):(OI)(CI)RX")
    # The PowerShell the tasks run. The golden installs it where only
    # administrators can read it (C:\pwsh), and the test account's
    # unelevated token is not one: its task fails to start with
    # 0x80070005.
    $pwshDir = Split-Path -Parent (Get-Process -Id $PID).Path
    Invoke-Icacls @($pwshDir, '/grant', "*$($sid):(OI)(CI)RX")
    Invoke-Icacls @($ExchangeDir, '/grant', "*$($sid):(OI)(CI)M")

    # The feed, served by server.mjs from a SYSTEM task: a process started
    # in this ssh session ends with it.
    Set-Feed -Version $VersionN1 -Msi $MsiN1
    $node = $facts.NodePath
    $server = Join-Path $E2eDir 'server.mjs'
    $action = New-ScheduledTaskAction -Execute $node -Argument "`"$server`" --root `"$FeedRoot`" --port $Port --log `"$ServerLog`""
    $principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskPath $TaskPath -TaskName 'feed' -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    Start-ScheduledTask -TaskPath $TaskPath -TaskName 'feed'
    $until = [DateTime]::UtcNow.AddSeconds(30)
    $listening = $false
    while (-not $listening -and [DateTime]::UtcNow -lt $until) {
        try { $listening = (Invoke-WebRequest -Uri "$Feed/latest/SHA256SUMS" -UseBasicParsing -TimeoutSec 5).StatusCode -eq 200 } catch { Start-Sleep -Milliseconds 500 }
    }
    if (-not $listening) { throw "the feed server did not answer at $Feed" }
    Write-E2eLog "feed: $Feed (server.mjs as SYSTEM), requests in $ServerLog"

    $out = [ordered]@{ account = $Account; publisher = $publisher; signer = $sig.SignerCertificate.Subject; installDir = $InstallDir; feed = $Feed; computer = $env:COMPUTERNAME }
    ConvertTo-Json -InputObject $out | Set-Content -LiteralPath (Join-Path $ResultsDir 'prepare.json') -Encoding utf8
    ConvertTo-Json -InputObject $out -Compress
}

# ----------------------------------------------------------------------
# The test account's steps
# ----------------------------------------------------------------------

<#
Registers and starts user-step.ps1 as the test account through an
interactive scheduled task. "Run only when the user is logged on" is the
Interactive logon type: the task starts in the user's console session, on
their desktop, with their filtered (unelevated) token.
https://learn.microsoft.com/windows/win32/taskschd/principal-logontype
#>
function Invoke-StartStep {
    $outDir = Join-Path $ExchangeDir $Step
    if (Test-Path -LiteralPath $outDir) { throw "step $Step already ran ($outDir exists)" }
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    $request = [ordered]@{
        Step           = $(if ($Step -eq 'install') { 'install' } else { 'update' })
        OutDir         = $outDir
        ResultPath     = Join-Path $outDir 'result.json'
        CommonPs1      = Join-Path $ScriptsDir 'common.ps1'
        NativeCs       = Join-Path $ScriptsDir 'Native.cs'
        TimeoutSeconds = $StepTimeoutSeconds
        Msi            = $MsiN
        InstallDir     = $InstallDir
        Version        = $VersionN1
        GuiHome        = $GuiHome
    }
    $requestPath = Join-Path $outDir 'request.json'
    ConvertTo-Json -InputObject $request | Set-Content -LiteralPath $requestPath -Encoding utf8
    $pwsh = (Get-Process -Id $PID).Path
    $action = New-ScheduledTaskAction -Execute $pwsh -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$(Join-Path $ScriptsDir 'user-step.ps1')`" -Request `"$requestPath`""
    $principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$Account" -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew `
        -ExecutionTimeLimit ([TimeSpan]::FromSeconds($StepTimeoutSeconds + 300))
    Register-ScheduledTask -TaskPath $TaskPath -TaskName $Step -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    Start-ScheduledTask -TaskPath $TaskPath -TaskName $Step
    Write-E2eLog "step $Step`: task $TaskPath$Step as $Account started"
    ConvertTo-Json -Compress -InputObject ([ordered]@{ step = $Step; outDir = $outDir; startedAt = [DateTime]::UtcNow.ToString('o') })
}

function Wait-StepRecord {
    $outDir = Join-Path $ExchangeDir $Step
    $resultPath = Join-Path $outDir 'result.json'
    $until = [DateTime]::UtcNow.AddSeconds($StepTimeoutSeconds + 60)
    while (-not (Test-Path -LiteralPath $resultPath)) {
        $task = Get-ScheduledTask -TaskPath $TaskPath -TaskName $Step
        $info = Get-ScheduledTaskInfo -TaskPath $TaskPath -TaskName $Step
        if ($task.State -ne 'Running' -and $info.LastRunTime -gt [DateTime]::MinValue -and $info.LastTaskResult -ne 267009) {
            Start-Sleep -Seconds 3
            if (-not (Test-Path -LiteralPath $resultPath)) {
                throw "step $Step ended without a record (task result 0x$('{0:X}' -f $info.LastTaskResult)); see $outDir\user-step.log"
            }
        }
        if ([DateTime]::UtcNow -gt $until) { throw "step $Step did not finish in $StepTimeoutSeconds s" }
        Start-Sleep -Seconds 1
    }
    Get-Content -Raw -LiteralPath $resultPath | ConvertFrom-Json
}

function Assert-StepUnelevated {
    param($Record)
    Assert-That (-not $Record.error) "the step ran to its end (error: $($Record.error))"
    Assert-That ($Record.elevated -eq $false) 'the step ran unelevated'
    Assert-That ($Record.user -like "*\$Account") "the step ran as $Account (got $($Record.user))"
}

function Assert-Relaunched {
    param($Record, [string] $Version)
    Assert-That ($null -ne $Record.guiAfter) 'the app was relaunched'
    Assert-That (Test-SameDir (Split-Path -Parent $Record.guiAfter.path) $InstallDir) "from $InstallDir (got $($Record.guiAfter.path))"
    Assert-That ($Record.guiAfter.version -like "$Version*") "the running app is $Version (got $($Record.guiAfter.version))"
    Assert-That ($Record.lastResultConsumed) 'the relaunched app read and removed last-result.json (it reports the outcome)'
}

function Invoke-FinishStep {
    $extra = [ordered]@{}
    switch ($Step) {
        'install' {
            Invoke-Case "install: $VersionN per machine from $Account's session, through UAC" {
                $rec = Wait-StepRecord
                Assert-StepUnelevated $rec
                Assert-That ($rec.msiexecExitCode -eq 0) "msiexec /i N ALLUSERS=1 exits 0 (got $($rec.msiexecExitCode))"
                $p = Get-SingleProduct
                Assert-That ($p.Version -like "$VersionN*") "$VersionN is installed (got $($p.Version))"
                Assert-That ($p.AssignmentType -eq '1') "per machine (AssignmentType $($p.AssignmentType))"
                Assert-That (Test-SameDir $p.InstallLocation $InstallDir) "in $InstallDir (got $($p.InstallLocation))"
            }
        }
        'decline' {
            Invoke-Case "decline: No leaves $VersionN installed and running; msiexec reports the cancellation" {
                $rec = Wait-StepRecord
                Assert-StepUnelevated $rec
                Assert-That ($rec.check.last.status -eq 'available' -and $rec.check.last.version -eq $VersionN1 -and $rec.check.last.scope -eq 'machine') "check offers $VersionN1 per machine (got $($rec.check.lines -join ' '))"
                $fin = $rec.apply.finished
                Assert-That ($null -ne $fin) "apply reported its end (events: $($rec.apply.events -join ', '))"
                $extra.msiexecExitCode = $fin.msiexecExitCode
                Write-E2eLog "RECORD: declining the prompt made msiexec exit $($fin.msiexecExitCode)"
                Assert-That ($fin.msiexecExitCode -in 1602, 1625) "msiexec exits 1602 or 1625 (got $($fin.msiexecExitCode): $($fin.reason))"
                Assert-That ($null -ne $rec.lastResult) 'last-result.json was written'
                Assert-That ($rec.lastResult.msiexecExitCode -eq $fin.msiexecExitCode -and $rec.lastResult.version -eq $VersionN1) "last-result.json records $VersionN1 and msiexec $($fin.msiexecExitCode) (got $($rec.lastResult.version), $($rec.lastResult.msiexecExitCode))"
                Assert-That ("$($rec.lastResult.reason)".Contains('Update cancelled')) "its reason says the update was cancelled (got '$($rec.lastResult.reason)')"
                $p = Get-SingleProduct
                Assert-That ($p.Version -like "$VersionN*") "$VersionN is still installed (got $($p.Version))"
                Assert-That (Test-SameDir $p.InstallLocation $InstallDir) 'in the same directory'
                Assert-Relaunched $rec $VersionN
            }
        }
        'accept' {
            Invoke-Case "accept: $VersionN1 installs into the same directory and runs" {
                $rec = Wait-StepRecord
                Assert-StepUnelevated $rec
                $fin = $rec.apply.finished
                Assert-That ($null -ne $fin -and $fin.status -eq 0) "apply finishes with status 0 (got $(if ($fin) { "$($fin.status): $($fin.reason)" } else { 'nothing' }))"
                $extra.msiexecExitCode = $fin.msiexecExitCode
                Assert-That ($fin.msiexecExitCode -in 0, 3010) "msiexec exits 0 or 3010 (got $($fin.msiexecExitCode))"
                Assert-That ($null -ne $rec.lastResult -and $rec.lastResult.status -eq 0 -and $rec.lastResult.version -eq $VersionN1) "last-result.json records $VersionN1, status 0"
                $p = Get-SingleProduct
                Assert-That ($p.Version -like "$VersionN1*") "$VersionN1 is installed (got $($p.Version))"
                Assert-That ($p.AssignmentType -eq '1') 'still per machine'
                Assert-That (Test-SameDir $p.InstallLocation $InstallDir) "in the same directory (got $($p.InstallLocation))"
                Assert-Relaunched $rec $VersionN1
            }
        }
    }
    $r = $script:Results[-1]
    $out = [ordered]@{ step = $Step; case = $r.Case; result = $r.Result; detail = $r.Detail; seconds = $r.Seconds; extra = $extra }
    ConvertTo-Json -InputObject $out | Set-Content -LiteralPath (Join-Path $ResultsDir "$Step.json") -Encoding utf8
    ConvertTo-Json -InputObject $out -Compress
    if ($r.Result -ne 'pass') { exit 1 }
}

# ----------------------------------------------------------------------
# collect
# ----------------------------------------------------------------------

function Invoke-Collect {
    New-Item -ItemType Directory -Force -Path $EvidenceDir | Out-Null
    foreach ($d in $ExchangeDir, $ResultsDir) {
        if (Test-Path -LiteralPath $d) { Copy-Item -LiteralPath $d -Destination $EvidenceDir -Recurse -Force -ErrorAction SilentlyContinue }
    }
    $gh = Join-Path $EvidenceDir 'exchange\gui-home'
    if (Test-Path -LiteralPath $gh) { Remove-Item -LiteralPath $gh -Recurse -Force -ErrorAction SilentlyContinue }
    $EvidenceDir
}

switch ($Action) {
    'prepare' { Invoke-Prepare }
    'start-step' { Invoke-StartStep }
    'finish-step' { Invoke-FinishStep }
    'collect' { Invoke-Collect }
}
