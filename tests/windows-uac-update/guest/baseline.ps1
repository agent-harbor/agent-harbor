# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words autologon OOBE uac

<#
.SYNOPSIS
Prepares the windows_uac_update baseline inside a fresh clone of the Windows
golden: the two test accounts, Windows' default UAC policy, and autologon of
the account under test. Run once per baseline, over ssh, as the golden's
administrator; the host (host/uac_host.nim) then reboots the guest, waits for
the account's desktop and takes the warm snapshot every run restores.

.DESCRIPTION
  - uac-admin: a member of Administrators (not the built-in Administrator),
    so that Admin Approval Mode applies and UAC asks it Yes or No.
  - uac-user: a standard user; UAC asks it for an administrator's
    credentials, which the host types (uac-admin's).
  - UAC as Windows ships it, which is what end users run with:
    EnableLUA 1, ConsentPromptBehaviorAdmin 5, ConsentPromptBehaviorUser 3,
    PromptOnSecureDesktop 1. The prompt stays on the secure desktop.
    https://learn.microsoft.com/windows/security/application-security/application-control/user-account-control/settings-and-configuration
  - autologon of -Account at boot, so its desktop exists for the test:
    https://learn.microsoft.com/troubleshoot/windows-server/user-profiles-and-logon/turn-on-automatic-logon
    The password sits in Winlogon's DefaultPassword, readable by
    administrators; acceptable on a throwaway VM only.
  - no first-logon animation and no privacy questions at the first logon
    of a new account, and no display timeout, so the desktop is ready and
    stays visible.

The passwords come in files (one line each) that the host copied in, not
on the command line; this script deletes them.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [ValidateSet('uac-admin', 'uac-user')] [string] $Account,
    [Parameter(Mandatory)] [string] $AdminPasswordFile,
    [Parameter(Mandatory)] [string] $UserPasswordFile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

function Read-OneLine([string] $Path) {
    $v = ([System.IO.File]::ReadAllText($Path)).Split("`n")[0].TrimEnd("`r")
    if (-not $v) { throw "$Path is empty" }
    $v
}

$passwords = @{ 'uac-admin' = (Read-OneLine $AdminPasswordFile); 'uac-user' = (Read-OneLine $UserPasswordFile) }
Remove-Item -LiteralPath $AdminPasswordFile, $UserPasswordFile -Force

# Local accounts through ADSI's WinNT provider: PowerShell 7's
# Microsoft.PowerShell.LocalAccounts fails to load on the golden ("Could not
# load type ...TelemetryAPI").
# https://learn.microsoft.com/windows/win32/adsi/winnt-adsi-provider
$computer = [ADSI]"WinNT://$env:COMPUTERNAME,computer"
$UF_DONT_EXPIRE_PASSWD = 0x10000
foreach ($name in 'uac-admin', 'uac-user') {
    $existing = Get-CimInstance Win32_UserAccount -Filter "LocalAccount = True AND Name = '$name'"
    $u = if ($existing) { [ADSI]"WinNT://$env:COMPUTERNAME/$name,user" } else { $computer.Create('User', $name) }
    $u.SetPassword($passwords[$name])
    $u.Put('Description', 'windows_uac_update test account')
    $u.Put('UserFlags', ([int] $u.UserFlags.Value) -bor $UF_DONT_EXPIRE_PASSWD)
    $u.SetInfo()
}

# Group membership, by the groups' well-known SIDs (their names are
# localized).
function Get-GroupByName([string] $Sid) { (Get-CimInstance Win32_Group -Filter "LocalAccount = True AND SID = '$Sid'").Name }
function Test-Member([string] $Sid, [string] $User) {
    @(Get-CimInstance Win32_Group -Filter "LocalAccount = True AND SID = '$Sid'" | Get-CimAssociatedInstance -ResultClassName Win32_UserAccount | Where-Object Name -eq $User).Count -gt 0
}
function Set-Member([string] $Sid, [string] $User, [bool] $Member) {
    $group = [ADSI]"WinNT://$env:COMPUTERNAME/$(Get-GroupByName $Sid),group"
    $path = "WinNT://$env:COMPUTERNAME/$User,user"
    $is = Test-Member $Sid $User
    if ($Member -and -not $is) { $group.Add($path) }
    if (-not $Member -and $is) { $group.Remove($path) }
}
Set-Member 'S-1-5-32-545' 'uac-admin' $true
Set-Member 'S-1-5-32-545' 'uac-user' $true
Set-Member 'S-1-5-32-544' 'uac-admin' $true
Set-Member 'S-1-5-32-544' 'uac-user' $false

$policy = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
foreach ($kv in @{ EnableLUA = 1; ConsentPromptBehaviorAdmin = 5; ConsentPromptBehaviorUser = 3; PromptOnSecureDesktop = 1; EnableFirstLogonAnimation = 0 }.GetEnumerator()) {
    Set-ItemProperty -LiteralPath $policy -Name $kv.Key -Value $kv.Value -Type DWord
}
$oobe = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE'
New-Item -Path $oobe -Force | Out-Null
Set-ItemProperty -LiteralPath $oobe -Name DisablePrivacyExperience -Value 1 -Type DWord

$winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty -LiteralPath $winlogon -Name AutoAdminLogon -Value '1'
Set-ItemProperty -LiteralPath $winlogon -Name DefaultUserName -Value $Account
Set-ItemProperty -LiteralPath $winlogon -Name DefaultDomainName -Value $env:COMPUTERNAME
Set-ItemProperty -LiteralPath $winlogon -Name DefaultPassword -Value $passwords[$Account]
Remove-ItemProperty -LiteralPath $winlogon -Name AutoLogonCount -ErrorAction SilentlyContinue

& powercfg /change monitor-timeout-ac 0
& powercfg /change standby-timeout-ac 0

[ordered]@{
    account   = $Account
    computer  = $env:COMPUTERNAME
    uacPolicy = Get-ItemProperty -LiteralPath $policy | Select-Object EnableLUA, ConsentPromptBehaviorAdmin, ConsentPromptBehaviorUser, PromptOnSecureDesktop
    admins    = @(Get-CimInstance Win32_Group -Filter "LocalAccount = True AND SID = 'S-1-5-32-544'" | Get-CimAssociatedInstance -ResultClassName Win32_UserAccount | ForEach-Object Name)
} | ConvertTo-Json -Depth 5
