# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words ALLUSERS msiexec norestart pscustomobject uiAccess

<#
.SYNOPSIS
One step of windows_uac_update (run.ps1), run as the test account on its
own desktop, unelevated, by an interactive scheduled task ("run only when
the user is logged on").

.DESCRIPTION
run.ps1 writes a request (JSON) and registers a task that runs this script
with it; this script writes its result (JSON) to the request's ResultPath
and exits. It asserts nothing: it records what happened, and run.ps1
asserts on the record.

Steps:

  install  msiexec /i <N> ALLUSERS=1 /passive, as the user would install
           Agent Harbor for all users. UAC's prompt is answered from the
           host (host/uac_host.nim), through the VM's virtual keyboard.

  update   The update, as the installed app runs it when the user chooses
           Help > Install (electron-app/src/main/windows-updater.ts,
           requestInstall), through the helper's own contract and nothing
           else:
             1. start Agent Harbor from the installation, unless it runs;
             2. `ah-update-helper.exe check --json` from the installation;
             3. `stage --json`, then the private copy's
                `apply --install-dir <dir> --version <N+1> --gui-pid <app>`;
             4. on apply's `verified` event, stop the app's processes: the
                app's part here is app.quit(), which this stands in for
                (the packaged app cannot be driven, see run.ps1's header);
             5. apply runs msiexec ALLUSERS=1 /passive; Windows Installer
                asks UAC on the secure desktop; the host reads the prompt
                from the VM's screen and answers it with its keyboard;
             6. apply writes last-result.json and relaunches the app, which
                reads it, reports it and removes it.
           This script copies last-result.json as soon as it appears
           (the relaunched app removes it), and records the relaunched
           app's image and version and whether it consumed the result.

The step writes `prompt-wait` into its directory just before the action
that makes UAC prompt, so the host knows a prompt is due.
#>
[CmdletBinding()]
param([Parameter(Mandatory)] [string] $Request)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

$req = Get-Content -Raw -LiteralPath $Request | ConvertFrom-Json
. $req.CommonPs1
Add-Type -Path $req.NativeCs
New-Item -ItemType Directory -Force -Path $req.OutDir | Out-Null
$script:E2eLogFile = Join-Path $req.OutDir 'user-step.log'

$result = [ordered]@{
    step      = $req.Step
    user      = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    elevated  = ([System.Security.Principal.WindowsPrincipal]::new([System.Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    sessionId = (Get-Process -Id $PID).SessionId
    startedAt = [DateTime]::UtcNow.ToString('o')
    error     = $null
}

$GuiName = 'Agent Harbor.exe'
$HelperName = 'ah-update-helper.exe'

function Write-Result {
    $result.finishedAt = [DateTime]::UtcNow.ToString('o')
    $tmp = "$($req.ResultPath).tmp"
    ConvertTo-Json -InputObject $result -Depth 30 | Set-Content -LiteralPath $tmp -Encoding utf8
    Move-Item -LiteralPath $tmp -Destination $req.ResultPath -Force
}

# Tells the host a UAC prompt is due from now on.
function Write-PromptDue {
    param([string] $What)
    Set-Content -LiteralPath (Join-Path $req.OutDir 'prompt-due') -Value "$What $([DateTime]::UtcNow.ToString('o'))" -Encoding utf8
    Write-E2eLog "prompt due: $What"
}

function Get-ProcessesFrom {
    param([string] $Dir)
    $key = ([System.IO.Path]::GetFullPath($Dir)).TrimEnd('\') + '\'
    @(Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($key, [StringComparison]::OrdinalIgnoreCase) })
}

# The app's main process among its processes: the one whose parent is not
# itself one of them (Electron's helpers are its children).
function Get-MainGui {
    param([string] $Dir)
    $gui = @(Get-ProcessesFrom $Dir | Where-Object { $_.Path -like "*\$GuiName" })
    if (-not $gui.Count) { return $null }
    $ids = @($gui | ForEach-Object Id)
    $cim = @(Get-CimInstance Win32_Process -Filter "Name = '$GuiName'" | Where-Object { $ids -contains [int] $_.ProcessId })
    $main = $cim | Where-Object { $ids -notcontains [int] $_.ParentProcessId } | Select-Object -First 1
    if (-not $main) { return $null }
    $proc = $gui | Where-Object Id -eq ([int] $main.ProcessId)
    [pscustomobject]@{
        pid     = [int] $main.ProcessId
        path    = $proc.Path
        version = (Get-Item -LiteralPath $proc.Path).VersionInfo.ProductVersion
        started = $proc.StartTime.ToUniversalTime().ToString('o')
    }
}

function Wait-Until {
    param([scriptblock] $Condition, [int] $TimeoutSeconds, [int] $PollMs = 250)
    $until = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([DateTime]::UtcNow -lt $until) {
        $v = & $Condition
        if ($v) { return $v }
        Start-Sleep -Milliseconds $PollMs
    }
    $null
}

function Invoke-Collect {
    param([string] $Exe, [string] $Arguments, [string] $Cwd, [int] $TimeoutSeconds = 300)
    Write-E2eLog "run: $Exe $Arguments"
    $p = Start-Tracked -File $Exe -Arguments $Arguments -Cwd $Cwd
    if (-not $p.WaitExit($TimeoutSeconds * 1000)) { Stop-Tracked $p; throw "$Exe $Arguments did not finish in $TimeoutSeconds s" }
    $out = @($p.Output)
    foreach ($l in $out) { Write-E2eLog "  > $l" }
    $json = @($out | Where-Object { $_.StartsWith('{') } | ForEach-Object { $_ | ConvertFrom-Json })
    [ordered]@{ exitCode = $p.Process.ExitCode; lines = $out; errors = @($p.Errors); last = $(if ($json.Count) { $json[-1] } else { $null }) }
}

function Invoke-InstallStep {
    $log = Join-Path $req.OutDir 'install-msiexec.log'
    Write-PromptDue 'install'
    $result.msiexecExitCode = Invoke-Msiexec "/i `"$($req.Msi)`" /passive /norestart /l*v `"$log`" ALLUSERS=1" -TimeoutSeconds $req.TimeoutSeconds
    $result.msiexecLog = $log
}

function Invoke-UpdateStep {
    $dir = $req.InstallDir
    $updates = Join-Path $env:LOCALAPPDATA 'Agent Harbor\updates'
    $lastResult = Join-Path $updates 'last-result.json'
    # The app, the helper and the relaunched app keep their profile under the
    # work directory and register no protocol handler (as the end-to-end
    # test runs them).
    $env:AH_HOME = $req.GuiHome
    $env:NODE_ENV = 'test'

    # 1. The app, as the user left it running, or started now.
    $gui = Get-MainGui $dir
    if ($gui) { $result.guiStartedByStep = $false }
    else {
        $exe = Join-Path $dir $GuiName
        Write-E2eLog "starting $exe"
        Start-Process -FilePath $exe -WorkingDirectory $dir | Out-Null
        $gui = Wait-Until { Get-MainGui $dir } 60
        if (-not $gui) { throw "$exe did not start" }
        # Let it finish starting; its start-up housekeeping reads
        # last-result.json, and the step must not race it.
        Start-Sleep -Seconds 10
        $gui = Get-MainGui $dir
        if (-not $gui) { throw "$exe exited after starting" }
        $result.guiStartedByStep = $true
    }
    $result.guiBefore = $gui
    Write-E2eLog "app: PID $($gui.pid), $($gui.path) $($gui.version)"

    # 2. check, as the app does at start.
    $helper = Join-Path $dir "resources\cli\$HelperName"
    $result.check = Invoke-Collect $helper 'check --json' $req.OutDir

    # 3. stage and apply; apply's msiexec makes UAC prompt.
    $stage = Invoke-Collect $helper 'stage --json' $req.OutDir
    $result.stage = $stage
    if ($stage.exitCode -ne 0 -or -not $stage.last -or $stage.last.status -ne 'staged') { throw "stage failed: $($stage.lines -join ' ')" }
    $staged = $stage.last.helper
    $applyArgs = "apply --install-dir `"$($dir.TrimEnd('\'))`" --version $($req.Version) --gui-pid $($gui.pid)"
    Write-E2eLog "apply: $staged $applyArgs"
    Write-PromptDue 'update'
    $apply = Start-Tracked -File $staged -Arguments $applyArgs -Cwd $stage.last.dir

    # 4. Follow it: copy last-result.json the moment it appears, and stop the
    # app on `verified`.
    $captured = $null
    $stoppedApp = $false
    $deadline = [DateTime]::UtcNow.AddSeconds($req.TimeoutSeconds)
    while (-not $apply.Process.HasExited -and [DateTime]::UtcNow -lt $deadline) {
        if (-not $stoppedApp -and ($apply.Output | Where-Object { $_ -like '*"event":"verified"*' })) {
            foreach ($p in Get-ProcessesFrom $dir) {
                Write-E2eLog "verified: stopping $($p.Path) (PID $($p.Id)), as the app quits itself"
                Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
            }
            $stoppedApp = $true
            $result.appStoppedAt = [DateTime]::UtcNow.ToString('o')
        }
        if (-not $captured -and (Test-Path -LiteralPath $lastResult)) {
            try { $captured = Get-Content -Raw -LiteralPath $lastResult } catch { }
        }
        Start-Sleep -Milliseconds 100
    }
    if (-not $apply.Process.HasExited) { Stop-Tracked $apply; throw "apply did not finish in $($req.TimeoutSeconds) s" }
    if (-not $captured -and (Test-Path -LiteralPath $lastResult)) {
        try { $captured = Get-Content -Raw -LiteralPath $lastResult } catch { }
    }
    $lines = @($apply.Output)
    foreach ($l in $lines) { Write-E2eLog "  > $l" }
    $events = @($lines | Where-Object { $_.StartsWith('{') } | ForEach-Object { $_ | ConvertFrom-Json })
    $result.apply = [ordered]@{
        exitCode = $apply.Process.ExitCode
        lines    = $lines
        errors   = @($apply.Errors)
        finished = ($events | Where-Object { $_.PSObject.Properties['event'] -and $_.event -eq 'finished' } | Select-Object -Last 1)
        events   = @($events | ForEach-Object { $_.event })
    }
    $result.appStopped = $stoppedApp
    if ($captured) {
        Set-Content -LiteralPath (Join-Path $req.OutDir 'last-result.json') -Value $captured -Encoding utf8
        $result.lastResult = $captured | ConvertFrom-Json
    } else { $result.lastResult = $null }

    # 5. The relaunched app, and whether it read and removed the result.
    $result.guiAfter = Wait-Until { Get-MainGui $dir } 120
    $consumed = Wait-Until { -not (Test-Path -LiteralPath $lastResult) } 120
    $result.lastResultConsumed = [bool] $consumed
    # The notice it shows ("Updated to ..." or the cancellation) is on
    # screen now; the host takes the screenshot once the step's record
    # exists.

    # The helper's logs, for the evidence.
    $logs = Join-Path $env:LOCALAPPDATA 'Agent Harbor\update-logs'
    if (Test-Path -LiteralPath $logs) { Copy-Item -LiteralPath $logs -Destination (Join-Path $req.OutDir 'update-logs') -Recurse -Force }
}

try {
    switch ($req.Step) {
        'install' { Invoke-InstallStep }
        'update' { Invoke-UpdateStep }
        default { throw "unknown step '$($req.Step)'" }
    }
} catch {
    $result.error = "$($_.Exception.Message) ($($_.InvocationInfo.ScriptName):$($_.InvocationInfo.ScriptLineNumber))"
    Write-E2eLog "ERROR $($result.error)"
} finally {
    foreach ($p in $script:Started) { Stop-Tracked $p }
    Write-Result
}
