# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words HKLM PromptOnSecureDesktop

<#
.SYNOPSIS
Self-test of windows_uac_update's in-guest driver: every refusal, and that a
refused run changes nothing. Safe on any Windows machine, including a
shared one: it never passes -ThisIsADisposableVm to the driver, and checks
the other refusals through the pure Get-UacDriverRefusals with made-up
facts.

.DESCRIPTION
Plain PowerShell, no Pester: Windows ships Pester 3, and CI jobs install no
modules of their own. Exits 0 when every case passes, 1 otherwise.

Run: pwsh -NoProfile -File tests/windows-uac-update/guest/self-test.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'uac-common.ps1')

$script:Failures = 0
function Test-Case {
    param([string] $Name, [scriptblock] $Body)
    try {
        $problem = & $Body
        if ($problem) { throw $problem }
        Write-Host "PASS $Name"
    } catch {
        $script:Failures++
        Write-Host "FAIL $Name -- $($_.Exception.Message)"
    }
}

# The facts of a guest the driver accepts.
function Get-GoodFacts {
    param([string] $Account = 'uac-admin')
    @{
        IsWindows = $true; DisposableVm = $true; Elevated = $true; Account = $Account
        AccountExists = $true; AccountIsAdmin = ($Account -eq 'uac-admin'); AccountIsBuiltinAdministrator = $false
        AccountIsCurrentUser = $false; AccountLoggedOn = $true
        AdminAccountExists = $true; AdminAccountIsAdmin = $true
        UacPolicy = [ordered]@{ EnableLUA = 1; ConsentPromptBehaviorAdmin = 5; ConsentPromptBehaviorUser = 3; PromptOnSecureDesktop = 1 }
        InstalledProducts = @(); DisabledBy = @()
        PwshPath = 'C:\pwsh\pwsh.exe'; NodePath = 'C:\ah-uac\node\node.exe'
    }
}

# Exactly one refusal, and it contains $Text.
function Assert-OneRefusal {
    param([hashtable] $Facts, [string] $Text)
    $r = @(Get-UacDriverRefusals $Facts)
    if ($r.Count -ne 1) { return "expected one refusal, got $($r.Count): $($r -join ' | ')" }
    if (-not $r[0].Contains($Text)) { return "the refusal does not say '$Text': $($r[0])" }
}

Test-Case 'an accepted guest: no refusal, for either account' {
    foreach ($a in 'uac-admin', 'uac-user') {
        $r = @(Get-UacDriverRefusals (Get-GoodFacts $a))
        if ($r.Count) { return "$a`: $($r -join ' | ')" }
    }
}

Test-Case 'without -ThisIsADisposableVm, that is the only refusal, whatever else is wrong' {
    $f = Get-GoodFacts
    $f.DisposableVm = $false; $f.Elevated = $false; $f.AccountExists = $false; $f.InstalledProducts = @('{X}')
    Assert-OneRefusal $f '-ThisIsADisposableVm'
}

Test-Case 'off Windows, that is the only refusal' {
    $f = Get-GoodFacts
    $f.IsWindows = $false; $f.DisposableVm = $false
    Assert-OneRefusal $f 'Windows only'
}

$single = @(
    @{ Name = 'not elevated'; Account = 'uac-admin'; Set = { param($f) $f.Elevated = $false }; Text = 'elevated' }
    @{ Name = 'an unknown account'; Account = 'uac-admin'; Set = { param($f) $f.Account = 'someone' }; Text = 'uac-admin or uac-user' }
    @{ Name = 'the account does not exist'; Account = 'uac-admin'; Set = { param($f) $f.AccountExists = $false }; Text = 'does not exist' }
    @{ Name = 'the account runs the driver'; Account = 'uac-admin'; Set = { param($f) $f.AccountIsCurrentUser = $true }; Text = 'running this script' }
    @{ Name = 'the account is not logged on'; Account = 'uac-admin'; Set = { param($f) $f.AccountLoggedOn = $false }; Text = 'not logged on' }
    @{ Name = 'uac-admin is no administrator'; Account = 'uac-admin'; Set = { param($f) $f.AccountIsAdmin = $false }; Text = 'member of Administrators' }
    @{ Name = 'uac-admin is the built-in Administrator'; Account = 'uac-admin'; Set = { param($f) $f.AccountIsBuiltinAdministrator = $true }; Text = 'RID 500' }
    @{ Name = 'uac-user is an administrator'; Account = 'uac-user'; Set = { param($f) $f.AccountIsAdmin = $true }; Text = 'standard user' }
    @{ Name = 'uac-user, and uac-admin is missing'; Account = 'uac-user'; Set = { param($f) $f.AdminAccountExists = $false }; Text = "uac-user's prompt" }
    @{ Name = 'the prompt is off the secure desktop'; Account = 'uac-admin'; Set = { param($f) $f.UacPolicy.PromptOnSecureDesktop = 0 }; Text = 'PromptOnSecureDesktop' }
    @{ Name = 'administrators elevate without prompting'; Account = 'uac-admin'; Set = { param($f) $f.UacPolicy.ConsentPromptBehaviorAdmin = 0 }; Text = 'ConsentPromptBehaviorAdmin' }
    @{ Name = 'UAC is off'; Account = 'uac-admin'; Set = { param($f) $f.UacPolicy.EnableLUA = 0 }; Text = 'EnableLUA' }
    @{ Name = 'Agent Harbor is installed'; Account = 'uac-admin'; Set = { param($f) $f.InstalledProducts = @('{P}') }; Text = 'is installed' }
    @{ Name = 'DISABLE_AUTOUPDATER is set'; Account = 'uac-admin'; Set = { param($f) $f.DisabledBy = @('machine') }; Text = 'DISABLE_AUTOUPDATER' }
    @{ Name = 'PowerShell is under a profile'; Account = 'uac-admin'; Set = { param($f) $f.PwshPath = "$env:SystemDrive\Users\x\pwsh.exe" }; Text = 'user profile' }
    @{ Name = 'no node.exe'; Account = 'uac-admin'; Set = { param($f) $f.NodePath = $null }; Text = 'node.exe' }
)
foreach ($c in $single) {
    Test-Case "one bad fact, one refusal: $($c.Name)" {
        $f = Get-GoodFacts $c.Account
        & $c.Set $f
        Assert-OneRefusal $f $c.Text
    }.GetNewClosure()
}

# The driver itself, without the switch: exit 2, the refusal on stderr, and
# nothing changed (no work directory, no task folder, no new trusted root).
$driver = Join-Path $PSScriptRoot 'driver.ps1'
$pwsh = (Get-Process -Id $PID).Path
Test-Case 'driver.ps1 without -ThisIsADisposableVm exits 2 and changes nothing' {
    $work = Join-Path ([System.IO.Path]::GetTempPath()) "ah-uac-selftest-$([guid]::NewGuid().ToString('N'))"
    $rootsBefore = @(Get-ChildItem Cert:\LocalMachine\Root).Count
    $taskBefore = @(Get-ScheduledTask -TaskPath '\AgentHarborUacTest\' -ErrorAction SilentlyContinue).Count
    foreach ($action in 'prepare', 'start-step', 'finish-step', 'collect') {
        $err = Join-Path ([System.IO.Path]::GetTempPath()) "ah-uac-selftest-$([guid]::NewGuid().ToString('N')).err"
        try {
            $p = Start-Process -FilePath $pwsh -ArgumentList @('-NoProfile', '-NonInteractive', '-File', "`"$driver`"", '-Action', $action, '-Account', 'uac-admin', '-WorkRoot', "`"$work`"") -Wait -PassThru -NoNewWindow -RedirectStandardError $err
            $stderr = Get-Content -Raw -LiteralPath $err -ErrorAction SilentlyContinue
        } finally { Remove-Item -LiteralPath $err -Force -ErrorAction SilentlyContinue }
        if ($p.ExitCode -ne 2) { return "$action`: exit $($p.ExitCode), not 2 ($stderr)" }
        if ("$stderr" -notmatch 'ThisIsADisposableVm') { return "$action`: stderr does not name the switch: $stderr" }
    }
    if (Test-Path -LiteralPath $work) { return "$work was created" }
    if (@(Get-ChildItem Cert:\LocalMachine\Root).Count -ne $rootsBefore) { return 'LocalMachine\Root changed' }
    if (@(Get-ScheduledTask -TaskPath '\AgentHarborUacTest\' -ErrorAction SilentlyContinue).Count -ne $taskBefore) { return 'the task folder changed' }
}

Test-Case 'driver.ps1 refuses an unknown account before anything else' {
    $p = Start-Process -FilePath $pwsh -ArgumentList @('-NoProfile', '-NonInteractive', '-File', "`"$driver`"", '-Action', 'prepare', '-Account', 'someone') -Wait -PassThru -NoNewWindow -RedirectStandardError ([System.IO.Path]::GetTempFileName())
    if ($p.ExitCode -eq 0) { return 'it exited 0' }
}

if ($script:Failures) { Write-Host "$script:Failures case(s) failed"; exit 1 }
Write-Host 'all cases passed'
exit 0
