# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words HKLM PromptOnSecureDesktop

# The parts of windows_uac_update's in-guest driver (driver.ps1) that its
# self-test calls on their own: what the driver must find in the guest before
# it changes anything, and the refusals that follow. Dot-sourced.
#
# Get-UacDriverRefusals is a pure function of a facts table, so
# self-test.ps1 proves every refusal without the machine it describes;
# Get-UacDriverFacts reads those facts from this machine and changes nothing.

# The UAC policy the test needs, which is Windows' default: the test runs
# with UAC exactly as end users have it, the prompt on the secure desktop.
# https://learn.microsoft.com/windows/security/application-security/application-control/user-account-control/settings-and-configuration
$UacPolicyKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
$UacDefaultPolicy = [ordered]@{ EnableLUA = 1; ConsentPromptBehaviorAdmin = 5; ConsentPromptBehaviorUser = 3; PromptOnSecureDesktop = 1 }

$UacDisposableVmRefusal = '-ThisIsADisposableVm was not passed. windows_uac_update trusts a test root certificate machine-wide, installs Agent Harbor per machine and registers tasks for another account; it runs only in a throwaway VM, and changes nothing without that switch.'

<#
.SYNOPSIS
The reasons the in-guest driver refuses to run, from facts about the guest.
An empty result means it may run.

.DESCRIPTION
Facts (a hashtable; a missing key counts as false or absent):
  IsWindows, DisposableVm, Elevated              booleans
  Account                                        uac-admin or uac-user
  AccountExists, AccountIsAdmin,
  AccountIsBuiltinAdministrator (RID 500),
  AccountIsCurrentUser, AccountLoggedOn          booleans
  AdminAccountExists, AdminAccountIsAdmin        booleans (uac-admin, whose
                                                 credentials uac-user's
                                                 prompt is given)
  UacPolicy                                      the four values of
                                                 $UacDefaultPolicy as read
  InstalledProducts                              ProductCodes of Agent Harbor
  DisabledBy                                     where DISABLE_AUTOUPDATER is
                                                 set (machine, user)
  PwshPath, NodePath                             what the tasks and the feed run
#>
function Get-UacDriverRefusals {
    param([Parameter(Mandatory)] [hashtable] $Facts)
    $f = { param($k) if ($Facts.ContainsKey($k)) { $Facts[$k] } else { $null } }
    $out = [System.Collections.Generic.List[string]]::new()
    if (-not (& $f 'IsWindows')) { $out.Add('windows_uac_update runs on Windows only'); return $out.ToArray() }
    # First, and alone: without the switch nothing else is even looked at.
    if (-not (& $f 'DisposableVm')) { $out.Add($UacDisposableVmRefusal); return $out.ToArray() }
    if (-not (& $f 'Elevated')) { $out.Add('run it elevated: it trusts a certificate in LocalMachine\Root and registers tasks for another account') }

    $account = & $f 'Account'
    if ($account -notin 'uac-admin', 'uac-user') {
        $out.Add("-Account must be uac-admin or uac-user, not '$account'")
    } elseif (-not (& $f 'AccountExists')) {
        $out.Add("the local account $account does not exist; the baseline creates it (guest/baseline.ps1)")
    } else {
        if (& $f 'AccountIsCurrentUser') { $out.Add("$account is the account running this script; the update must run in another account's unelevated session") }
        if (-not (& $f 'AccountLoggedOn')) { $out.Add("$account is not logged on at the console (no explorer.exe of it runs); the baseline logs it on automatically, so that its desktop exists") }
        if ($account -eq 'uac-admin') {
            if (-not (& $f 'AccountIsAdmin')) { $out.Add('uac-admin must be a member of Administrators, so that UAC asks it Yes or No') }
            if (& $f 'AccountIsBuiltinAdministrator') { $out.Add('uac-admin must not be the built-in Administrator (RID 500), which Admin Approval Mode exempts from UAC') }
        } else {
            if (& $f 'AccountIsAdmin') { $out.Add('uac-user must be a standard user, not a member of Administrators, so that UAC asks it for credentials') }
            if (-not (& $f 'AdminAccountExists') -or -not (& $f 'AdminAccountIsAdmin')) { $out.Add("uac-admin, whose credentials uac-user's prompt is given, must exist and be a member of Administrators") }
        }
    }

    $policy = & $f 'UacPolicy'
    foreach ($name in $UacDefaultPolicy.Keys) {
        $v = if ($policy -and $policy.Contains($name)) { $policy[$name] } else { $null }
        if ($v -ne $UacDefaultPolicy[$name]) { $out.Add("UAC policy $name is '$v', not Windows' default $($UacDefaultPolicy[$name]); the test checks the prompt end users get") }
    }
    $installed = @(& $f 'InstalledProducts' | Where-Object { $_ })
    if ($installed.Count) { $out.Add("Agent Harbor is installed ($($installed -join ', ')); the test installs, upgrades and removes it, so it runs only where none is installed") }
    $disabled = @(& $f 'DisabledBy' | Where-Object { $_ })
    if ($disabled.Count) { $out.Add("DISABLE_AUTOUPDATER is set in the $($disabled -join ' and ') environment; the updater would make no request") }
    $pwsh = & $f 'PwshPath'
    if (-not $pwsh) { $out.Add('the PowerShell running this script cannot be found') }
    elseif ($pwsh -like "$env:SystemDrive\Users\*") { $out.Add("the PowerShell running this script ($pwsh) is under a user profile; the test account's tasks run it, so it must be installed for all users") }
    if (-not (& $f 'NodePath')) { $out.Add('node.exe (for the feed server, tests/windows-msi-update-e2e/server.mjs) was not found; pass -Node') }
    $out.ToArray()
}

# The local account (Win32_UserAccount), or $null. Through CIM: PowerShell
# 7's Microsoft.PowerShell.LocalAccounts fails to load on the golden.
function Get-UacLocalAccount {
    param([string] $Name)
    Get-CimInstance Win32_UserAccount -Filter "LocalAccount = True AND Name = '$Name'"
}

function Test-UacGroupMember {
    param([string] $GroupSid, [string] $UserSid)
    @(Get-CimInstance Win32_Group -Filter "LocalAccount = True AND SID = '$GroupSid'" |
            Get-CimAssociatedInstance -ResultClassName Win32_UserAccount |
            Where-Object SID -eq $UserSid).Count -gt 0
}

# The accounts that own a running explorer.exe: those logged on with a
# desktop.
function Get-UacDesktopUsers {
    @(Get-CimInstance Win32_Process -Filter "Name = 'explorer.exe'" | ForEach-Object {
            $o = Invoke-CimMethod -InputObject $_ -MethodName GetOwner
            if ($o.ReturnValue -eq 0) { $o.User }
        } | Sort-Object -Unique)
}

<#
.SYNOPSIS
Reads Get-UacDriverRefusals' facts from this machine. Changes nothing.
#>
function Get-UacDriverFacts {
    param(
        [Parameter(Mandatory)] [string] $Account,
        [Parameter(Mandatory)] [string] $UpgradeCode,
        [string] $Node = ''
    )
    $f = @{ IsWindows = [bool] $IsWindows; Account = $Account }
    if (-not $IsWindows) { return $f }
    $me = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $f.Elevated = ([System.Security.Principal.WindowsPrincipal]::new($me)).IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    $user = Get-UacLocalAccount $Account
    $f.AccountExists = $null -ne $user
    if ($user) {
        $sid = "$($user.SID)"
        $f.AccountSid = $sid
        $f.AccountIsAdmin = Test-UacGroupMember 'S-1-5-32-544' $sid
        $f.AccountIsBuiltinAdministrator = $sid -like '*-500'
        $f.AccountIsCurrentUser = $sid -eq $me.User.Value
        $f.AccountLoggedOn = (Get-UacDesktopUsers) -contains $Account
        # The user's own environment, from the hive loaded while he is
        # logged on.
        $userEnv = Get-ItemProperty -LiteralPath "Registry::HKEY_USERS\$sid\Environment" -Name DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue
        if ($userEnv -and "$($userEnv.DISABLE_AUTOUPDATER)" -in '1', 'true') { $f.DisabledBy = @('user') }
    }
    $admin = Get-UacLocalAccount 'uac-admin'
    $f.AdminAccountExists = $null -ne $admin
    if ($admin) { $f.AdminAccountIsAdmin = Test-UacGroupMember 'S-1-5-32-544' "$($admin.SID)" }
    $p = Get-ItemProperty -LiteralPath $UacPolicyKey -ErrorAction SilentlyContinue
    $f.UacPolicy = [ordered]@{}
    foreach ($name in $UacDefaultPolicy.Keys) { $f.UacPolicy[$name] = if ($p -and $p.PSObject.Properties[$name]) { [int] $p.$name } else { $null } }
    $f.InstalledProducts = @([M2uE2e.Msi]::RelatedProducts($UpgradeCode))
    $machineEnv = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment' -Name DISABLE_AUTOUPDATER -ErrorAction SilentlyContinue
    if ($machineEnv -and "$($machineEnv.DISABLE_AUTOUPDATER)" -in '1', 'true') { $f.DisabledBy = @('machine') + @($f['DisabledBy'] | Where-Object { $_ }) }
    $f.PwshPath = (Get-Process -Id $PID).Path
    $f.NodePath = if ($Node -and (Test-Path -LiteralPath $Node)) { $Node } else { (Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source }
    $f
}
