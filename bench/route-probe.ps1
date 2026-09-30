# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Out-of-process activation route baseline probe (artifact-free).
#
# Records whether each out-of-process activation broker relevant to
# `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 2.1 actually ACTIVATES
# for the current token, WITHOUT creating a process, service or scheduled task.
# It also reports the token's user, elevation and integrity level, because
# elevation widens the SCM route (service creation) but not the COM/WMI ones.
#
# It is safe to run on any host: COM objects are created and immediately
# released; the WMI probe passes a deliberately-invalid command line so the
# provider returns an error code instead of spawning; the SCM probe only asks
# whether the manager can be opened with the create-service right.
#
# This is the probe whose results are recorded in
# `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-30). It measures route
# *availability*; whether the resulting process is confined is determined by its
# parent (the broker), which is never in the sandbox's injected process tree.

$ErrorActionPreference = 'SilentlyContinue'
function line($k, $v) { "{0,-42} {1}" -f $k, $v }

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$pr = [Security.Principal.WindowsPrincipal]$id
line "Token: user" $id.Name
line "Token: elevated(admin-role)" ($pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))
$il = & "$env:SystemRoot\System32\whoami.exe" /groups 2>$null | Select-String 'Mandatory Label'
line "Token: integrity" (($il | Out-String).Trim() -replace '\s+', ' ')
"----"

# --- COM local-server / in-proc-proxy brokers: create, release, record HRESULT ---
$clsids = [ordered]@{
  'WbemScripting.SWbemLocator (WMI)'  = '76A64158-CB41-11D1-8B02-00600806D9B6'
  'Schedule.Service (Task Scheduler)' = '0F87369F-A4E5-4CFC-BD3E-73E6154572DD'
  'Shell.Application'                 = '13709620-C279-11CE-A49E-444553540000'
  'ShellWindows'                      = '9BA05972-F6A8-11CF-A442-00A0C90A8F39'
  'ShellBrowserWindow'                = 'C08AFD90-F2A1-11D1-8455-00A0C91F3880'
  'MMC20.Application'                 = '49B2791A-B1AE-4C90-9B8E-E860BA07F889'
}
foreach ($name in $clsids.Keys) {
  $g = [Guid]$clsids[$name]
  try {
    $t = [Type]::GetTypeFromCLSID($g)
    $o = [Activator]::CreateInstance($t)
    line "COM $name" ("ACTIVATED=" + ($null -ne $o))
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o)
  } catch {
    line "COM $name" ("DENIED/FAILED: " + ($_.Exception.Message -replace '\s+', ' '))
  }
}
"----"

# --- WMI Win32_Process.Create with a DELIBERATELY INVALID command so nothing spawns ---
# ReturnValue: 0=ok(would spawn), 2=access denied, 21=invalid parameter.
try {
  $cls = [wmiclass]'\\.\root\cimv2:Win32_Process'
  $r = $cls.Create('')
  line "WMI Win32_Process.Create('')" ("reachable=YES ReturnValue=" + $r.ReturnValue + " (0=would-spawn,2=denied,21=invalid)")
} catch {
  line "WMI Win32_Process.Create" ("reachable=NO: " + ($_.Exception.Message -replace '\s+', ' '))
}
"----"

# --- SCM: probe whether the manager can be opened with the create-service right ---
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Scm {
 [DllImport("advapi32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
 public static extern IntPtr OpenSCManagerW(string machine, string database, uint access);
 [DllImport("advapi32.dll", SetLastError=true)]
 public static extern bool CloseServiceHandle(IntPtr h);
}
'@
$SC_MANAGER_CONNECT = 0x0001
$SC_MANAGER_CREATE_SERVICE = 0x0002
foreach ($pair in @(@('CONNECT', $SC_MANAGER_CONNECT), @('CREATE_SERVICE', $SC_MANAGER_CREATE_SERVICE))) {
  $h = [Scm]::OpenSCManagerW($null, $null, [uint32]$pair[1])
  $err = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
  if ($h -ne [IntPtr]::Zero) {
    line "SCM OpenSCManager($($pair[0]))" "GRANTED"
    [void][Scm]::CloseServiceHandle($h)
  } else {
    line "SCM OpenSCManager($($pair[0]))" "DENIED win32err=$err (5=access denied)"
  }
}
"----DONE"
