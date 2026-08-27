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
  $raw = Get-Content -Raw $stateFile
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
[System.IO.File]::WriteAllText($stateFile, $json, [System.Text.Encoding]::UTF8)
