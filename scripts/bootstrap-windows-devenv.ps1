param(
  [ValidateSet("diy", "pixi", "winget", "spack")]
  [string]$Devenv = "diy",
  [switch]$EnablePowerShellDirenv
)

$ErrorActionPreference = "Stop"

function Test-Command {
  param([string]$Name)
  $null -ne (Get-Command $Name -ErrorAction SilentlyContinue)
}

function Ensure-WingetPackage {
  param(
    [string]$Id,
    [string]$CommandName
  )

  if (Test-Command $CommandName) {
    Write-Host "OK: $CommandName found in PATH"
    return
  }

  Write-Host "Installing $Id via winget..."
  winget install --id $Id -e --source winget
}

Ensure-WingetPackage -Id "Git.Git" -CommandName "git"

$gitBashExeCandidates = @(
  "C:\\Program Files\\Git\\bin\\bash.exe",
  "C:\\Program Files\\Git\\usr\\bin\\bash.exe",
  "C:\\Program Files (x86)\\Git\\bin\\bash.exe",
  "C:\\Program Files (x86)\\Git\\usr\\bin\\bash.exe"
)

$gitBashExe = $gitBashExeCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $gitBashExe) {
  throw "Git Bash not found after Git installation. Expected bash.exe under Program Files."
}

$scriptPath = Join-Path $PSScriptRoot "bootstrap-windows-devenv.sh"
if (-not (Test-Path $scriptPath)) {
  throw "Missing $scriptPath"
}

$flags = @("--devenv", $Devenv)
if ($EnablePowerShellDirenv) {
  $flags += "--enable-powershell-direnv"
}

$escapedRoot = $PSScriptRoot -replace "\\", "/"
$joinedFlags = [string]::Join(" ", $flags)
& $gitBashExe -lc "cd '$escapedRoot' && ./bootstrap-windows-devenv.sh $joinedFlags"
