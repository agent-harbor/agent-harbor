param(
  [string]$InstallRoot
)

$ErrorActionPreference = "Stop"

function Get-DefaultInstallRoot {
  $envInstallRoot = [Environment]::GetEnvironmentVariable("WINDOWS_DIY_INSTALL_ROOT")
  if (-not [string]::IsNullOrWhiteSpace($envInstallRoot)) {
    return $envInstallRoot.Trim()
  }

  $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
  if ([string]::IsNullOrWhiteSpace($localAppData)) {
    throw "Could not resolve LocalApplicationData for default WINDOWS_DIY_INSTALL_ROOT."
  }

  return (Join-Path (Join-Path $localAppData "agent-harbor") "windows-diy")
}

if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  $InstallRoot = Get-DefaultInstallRoot
}

function Get-Versions {
  param([string]$Path)
  $versions = @{}
  foreach ($line in Get-Content $Path) {
    if ($line -match "^\s*#" -or $line.Trim() -eq "") {
      continue
    }
    $parts = $line.Split("=", 2)
    if ($parts.Count -eq 2) {
      $versions[$parts[0].Trim()] = $parts[1].Trim()
    }
  }
  return $versions
}

function ConvertTo-Hashtable {
  param($Value)
  if ($Value -is [System.Management.Automation.PSObject] -and -not ($Value -is [string])) {
    $out = @{}
    foreach ($prop in $Value.PSObject.Properties) {
      $out[$prop.Name] = ConvertTo-Hashtable $prop.Value
    }
    return $out
  }
  if ($Value -is [System.Collections.IDictionary]) {
    $out = @{}
    foreach ($k in $Value.Keys) {
      $out[$k] = ConvertTo-Hashtable $Value[$k]
    }
    return $out
  }
  if ($Value -is [System.Collections.IEnumerable] -and -not ($Value -is [string])) {
    $arr = @()
    foreach ($item in $Value) {
      $arr += ,(ConvertTo-Hashtable $item)
    }
    return $arr
  }
  return $Value
}

$versions = Get-Versions -Path (Join-Path $PSScriptRoot "toolchain-versions.env")
$nodeVersion = $versions["DIY_NODE_VERSION"]
$rustVersion = $versions["RUST_VERSION"]
$pythonVersion = $versions["PYTHON_VERSION"]
$jqVersion = $versions["DIY_JQ_VERSION"]
$prekVersion = $versions["PREK_VERSION"]
$stateDir = Join-Path $InstallRoot "state"
$stateFile = Join-Path $stateDir "last-used.json"

New-Item -ItemType Directory -Force -Path $stateDir | Out-Null

$state = @{
  node = @{}
  rust = @{}
  python = @{}
  jq = @{}
  prek = @{}
}
if (Test-Path $stateFile) {
  # `Get-Content -Raw` returns $null — not "" — for a zero-byte file, so
  # `$raw.Trim()` throws `InvokeMethodOnNull` and takes the whole script with
  # it. A zero-byte `last-used.json` is a normal outcome: the file is truncated
  # first and rewritten, so any interrupted run (a killed build, a full disk)
  # leaves one behind. Treat it exactly like a missing file and rebuild the
  # state from defaults.
  #
  # The read can also lose a race with a concurrent writer replacing the file,
  # so a failure here falls back to defaults rather than aborting the caller --
  # same reasoning as the write below.
  $raw = $null
  try { $raw = Get-Content -Raw -LiteralPath $stateFile -ErrorAction Stop } catch { $raw = $null }
  if (-not [string]::IsNullOrWhiteSpace($raw)) {
    $parsed = ConvertTo-Hashtable ($raw | ConvertFrom-Json)
    if ($parsed.ContainsKey("node")) { $state.node = $parsed.node }
    if ($parsed.ContainsKey("rust")) { $state.rust = $parsed.rust }
    if ($parsed.ContainsKey("python")) { $state.python = $parsed.python }
    if ($parsed.ContainsKey("jq")) { $state.jq = $parsed.jq }
    if ($parsed.ContainsKey("prek")) { $state.prek = $parsed.prek }
  }
}

$now = (Get-Date).ToString("o")
$state.node[$nodeVersion] = $now
$state.rust[$rustVersion] = $now
$state.python[$pythonVersion] = $now
$state.jq[$jqVersion] = $now
$state.prek[$prekVersion] = $now

$json = $state | ConvertTo-Json -Depth 4

# `last-used.json` is shared bookkeeping, and several `just` recipes can run at
# once -- two test suites, or a suite alongside an interactive build. Writing in
# place made them collide: `WriteAllText` opens the file exclusively, so the
# second writer died with
#   The process cannot access the file '...\last-used.json' because it is being
#   used by another process
# and because this script runs inside the `just` recipe wrapper, that exception
# aborted the entire build or test run it was only keeping notes about.
#
# Write a per-process temp file in the same directory and move it into place.
# The move is atomic on NTFS, so a reader sees either the old file or the new
# one and never a truncated one -- which also removes the zero-byte case the
# reader above has to tolerate. A losing writer just overwrites with its own,
# equally valid, snapshot.
#
# Failing here must never fail the caller: the worst consequence of losing an
# update is a toolchain looking less recently used than it really is.
$tempFile = "$stateFile.$PID.tmp"
$written = $false
foreach ($attempt in 1..5) {
  try {
    [System.IO.File]::WriteAllText($tempFile, $json, [System.Text.Encoding]::UTF8)
    Move-Item -LiteralPath $tempFile -Destination $stateFile -Force -ErrorAction Stop
    $written = $true
    break
  } catch {
    Start-Sleep -Milliseconds (50 * $attempt)
  }
}
if (-not $written) {
  Write-Warning "could not record toolchain use in ${stateFile}; continuing"
  try { Remove-Item -LiteralPath $tempFile -Force -ErrorAction Stop } catch {}
}
