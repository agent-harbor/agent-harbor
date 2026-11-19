# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Companion to scripts/winfsp-rebaseall.bat.
#
# `rebaseall` needs write access to every msys-*.dll / cyg*.dll under a
# single Git-Bash install's usr\bin, and Windows will not let any process
# rewrite a DLL file that is still mapped into ANY process's address space
# (not just processes the caller started). The previous implementation
# approximated "every process that could have the DLL mapped" with
# `taskkill /F /IM bash.exe` (and mintty.exe, dash.exe, sh.exe,
# ssh-agent.exe, ssh-pageant.exe) -- a bare image-name match that hits
# every such process on the whole machine, including other concurrent
# sessions' shells that have nothing to do with the install being rebased
# (agent-harbor-pm issues/2026-10-29-winfsp-rebaseall-taskkills-msys-
# processes-host-wide.md).
#
# This script replaces the name guess with evidence: it enumerates every
# running process's loaded modules and reports only the ones that actually
# have a module file loaded from underneath the target install's
# `usr\bin` (see specs/AgentHarborFS/Cygwin-Binary-Rebasing.md for why the
# DLLs there must be unloaded before `rebaseall` can rewrite them). That
# already drops any collateral match against a same-named process from a
# *different* Git-Bash/MSYS2 install (e.g. a second scoop/winget copy on
# another drive) or an unrelated program that merely happens to be named
# `sh.exe`.
#
# It does NOT, and cannot, avoid the case where a *different* session on
# this machine is running a shell against the very SAME install: that
# shell genuinely has the DLL mapped and genuinely must exit for the
# rebase to succeed. For that reason this script never kills anything by
# default -- it only lists what it found (exit code 10) -- and the caller
# (winfsp-rebaseall.bat) is responsible for getting the operator's
# explicit consent before re-invoking it with -Force.
#
# Exit codes:
#   0  -- no process has a module loaded from the target usr\bin (nothing
#         to kill), or -Force was passed and every match was killed.
#   1  -- -Force was passed and at least one match could not be killed.
#   10 -- matches were found and -Force was NOT passed (list-only mode);
#         the caller must obtain consent and re-invoke with -Force.

[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [string]$GitBashRoot,

  [switch]$Force
)

$ErrorActionPreference = 'Stop'

$usrBinRaw = Join-Path $GitBashRoot 'usr\bin'
try {
  $usrBin = (Resolve-Path -LiteralPath $usrBinRaw -ErrorAction Stop).Path
} catch {
  Write-Host "FAIL: $usrBinRaw does not exist; cannot scope the kill to it."
  exit 2
}
if (-not $usrBin.EndsWith('\')) { $usrBin += '\' }

$matches = New-Object System.Collections.Generic.List[object]

foreach ($proc in Get-Process -ErrorAction SilentlyContinue) {
  $hitModule = $null
  try {
    foreach ($m in $proc.Modules) {
      if ($m.FileName -and $m.FileName.StartsWith($usrBin, [System.StringComparison]::OrdinalIgnoreCase)) {
        $hitModule = $m.FileName
        break
      }
    }
  } catch {
    # Can't enumerate this process's modules (bitness mismatch, protected
    # process, insufficient rights, or it exited mid-scan). We have no
    # evidence it holds the DLL, so it is excluded rather than guessed
    # into the kill list -- the same reasoning the old `taskkill /IM`
    # inverted (it guessed every same-named process IN, with no evidence
    # at all). This can under-detect a process we lack rights to inspect;
    # `rebaseall` itself still reports a clear failure if that happens
    # (see winfsp-rebaseall.bat's errorlevel handling), so under-detection
    # fails loudly rather than silently.
    continue
  }
  if ($hitModule) {
    $cmdLine = $null
    try {
      $cim = Get-CimInstance Win32_Process -Filter "ProcessId=$($proc.Id)" -ErrorAction Stop
      $cmdLine = $cim.CommandLine
    } catch {
      # Best-effort only; absence of a command line never excludes a match.
    }
    $matches.Add([pscustomobject]@{
        Pid         = $proc.Id
        Name        = $proc.ProcessName
        Module      = $hitModule
        CommandLine = $cmdLine
      })
  }
}

if ($matches.Count -eq 0) {
  Write-Host "No process has a module loaded from $usrBin"
  exit 0
}

Write-Host "Processes with a module loaded from ${usrBin}:"
foreach ($m in $matches) {
  Write-Host ("  PID {0,-7} {1,-20} {2}" -f $m.Pid, $m.Name, $m.Module)
  if ($m.CommandLine) {
    Write-Host ("           cmd: {0}" -f $m.CommandLine)
  }
}

if (-not $Force) {
  exit 10
}

$failures = 0
foreach ($m in $matches) {
  try {
    Stop-Process -Id $m.Pid -Force -ErrorAction Stop
    Write-Host "Killed PID $($m.Pid) ($($m.Name))"
  } catch {
    Write-Host "FAILED to kill PID $($m.Pid) ($($m.Name)): $_"
    $failures++
  }
}

if ($failures -gt 0) { exit 1 }
exit 0
