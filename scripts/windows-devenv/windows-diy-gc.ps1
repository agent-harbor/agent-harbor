param(
  [string]$InstallRoot,
  [int]$KeepCount = 2,
  [int]$MaxAgeDays = 14,
  [switch]$Force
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

function Parse-DateOrNull {
  param([string]$Text)
  try {
    if (-not $Text) { return $null }
    return [DateTime]::Parse($Text)
  } catch {
    return $null
  }
}

$versions = Get-Versions -Path (Join-Path $PSScriptRoot "toolchain-versions.env")
$desiredNode = $versions["DIY_NODE_VERSION"]
$desiredRust = $versions["RUST_VERSION"]
$desiredPython = $versions["PYTHON_VERSION"]
$desiredJq = $versions["DIY_JQ_VERSION"]
$desiredPrek = $versions["PREK_VERSION"]
$stateFile = Join-Path $InstallRoot "state\last-used.json"
$cutoff = (Get-Date).AddDays(-$MaxAgeDays)

$state = @{
  node = @{}
  rust = @{}
  python = @{}
  jq = @{}
  prek = @{}
}
if (Test-Path $stateFile) {
  $raw = Get-Content -Raw $stateFile
  if ($raw.Trim() -ne "") {
    $parsed = ConvertTo-Hashtable ($raw | ConvertFrom-Json)
    if ($parsed.ContainsKey("node")) { $state.node = $parsed.node }
    if ($parsed.ContainsKey("rust")) { $state.rust = $parsed.rust }
    if ($parsed.ContainsKey("python")) { $state.python = $parsed.python }
    if ($parsed.ContainsKey("jq")) { $state.jq = $parsed.jq }
    if ($parsed.ContainsKey("prek")) { $state.prek = $parsed.prek }
  }
}

# Node GC
$nodeRoot = Join-Path $InstallRoot "node"
if (Test-Path $nodeRoot) {
  $nodeDirs = Get-ChildItem -Directory $nodeRoot -ErrorAction SilentlyContinue
  $recentNode = @($state.node.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $KeepCount | ForEach-Object { $_.Key })
  $protectedNode = @($desiredNode) + $recentNode
  foreach ($dir in $nodeDirs) {
    $version = $dir.Name
    if ($protectedNode -contains $version) {
      continue
    }
    $lastUsed = $null
    if ($state.node.ContainsKey($version)) {
      $lastUsed = Parse-DateOrNull $state.node[$version]
    }
    if ($Force -or -not $lastUsed -or $lastUsed -lt $cutoff) {
      Remove-Item -Recurse -Force $dir.FullName
      if ($state.node.ContainsKey($version)) {
        $state.node.Remove($version)
      }
      Write-Host "Removed Node version $version"
    }
  }
}

# Python GC
$pythonRoot = Join-Path $InstallRoot "python"
if (Test-Path $pythonRoot) {
  $pythonDirs = Get-ChildItem -Directory $pythonRoot -ErrorAction SilentlyContinue
  $recentPython = @($state.python.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $KeepCount | ForEach-Object { $_.Key })
  $protectedPython = @($desiredPython) + $recentPython
  foreach ($dir in $pythonDirs) {
    $version = ""
    $match = [regex]::Match($dir.Name, "^cpython-(\d+\.\d+\.\d+)")
    if ($match.Success) {
      $version = $match.Groups[1].Value
    }
    if (-not $version) {
      continue
    }
    if ($protectedPython -contains $version) {
      continue
    }
    $lastUsed = $null
    if ($state.python.ContainsKey($version)) {
      $lastUsed = Parse-DateOrNull $state.python[$version]
    }
    if ($Force -or -not $lastUsed -or $lastUsed -lt $cutoff) {
      Remove-Item -Recurse -Force $dir.FullName
      if ($state.python.ContainsKey($version)) {
        $state.python.Remove($version)
      }
      Write-Host "Removed Python runtime $version"
    }
  }
}

# Prek GC
$prekRoot = Join-Path $InstallRoot "prek"
if (Test-Path $prekRoot) {
  $prekDirs = Get-ChildItem -Directory $prekRoot -ErrorAction SilentlyContinue
  $recentPrek = @($state.prek.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $KeepCount | ForEach-Object { $_.Key })
  $protectedPrek = @($desiredPrek) + $recentPrek
  foreach ($dir in $prekDirs) {
    $version = $dir.Name
    if ($protectedPrek -contains $version) {
      continue
    }
    $lastUsed = $null
    if ($state.prek.ContainsKey($version)) {
      $lastUsed = Parse-DateOrNull $state.prek[$version]
    }
    if ($Force -or -not $lastUsed -or $lastUsed -lt $cutoff) {
      Remove-Item -Recurse -Force $dir.FullName
      if ($state.prek.ContainsKey($version)) {
        $state.prek.Remove($version)
      }
      Write-Host "Removed Prek version $version"
    }
  }
}

# jq GC
$jqRoot = Join-Path $InstallRoot "jq"
if (Test-Path $jqRoot) {
  $jqDirs = Get-ChildItem -Directory $jqRoot -ErrorAction SilentlyContinue
  $recentJq = @($state.jq.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $KeepCount | ForEach-Object { $_.Key })
  $protectedJq = @($desiredJq) + $recentJq
  foreach ($dir in $jqDirs) {
    $version = $dir.Name
    if ($protectedJq -contains $version) {
      continue
    }
    $lastUsed = $null
    if ($state.jq.ContainsKey($version)) {
      $lastUsed = Parse-DateOrNull $state.jq[$version]
    }
    if ($Force -or -not $lastUsed -or $lastUsed -lt $cutoff) {
      Remove-Item -Recurse -Force $dir.FullName
      if ($state.jq.ContainsKey($version)) {
        $state.jq.Remove($version)
      }
      Write-Host "Removed jq version $version"
    }
  }
}

# Rust toolchain GC
$cargoHome = Join-Path $InstallRoot "cargo"
$rustupHome = Join-Path $InstallRoot "rustup"
$rustupExe = Join-Path $cargoHome "bin\rustup.exe"
if (Test-Path $rustupExe) {
  $env:CARGO_HOME = $cargoHome
  $env:RUSTUP_HOME = $rustupHome
  $toolchains = & $rustupExe toolchain list --verbose 2>$null
  $recentRust = @($state.rust.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $KeepCount | ForEach-Object { $_.Key })
  $protectedRust = @($desiredRust) + $recentRust
  foreach ($line in $toolchains) {
    $toolchain = ($line -split "\s+")[0]
    if (-not $toolchain) { continue }
    $m = [regex]::Match($toolchain, "^(\d+\.\d+\.\d+)-")
    if (-not $m.Success) { continue }
    $version = $m.Groups[1].Value
    if ($protectedRust -contains $version) {
      continue
    }
    $lastUsed = $null
    if ($state.rust.ContainsKey($version)) {
      $lastUsed = Parse-DateOrNull $state.rust[$version]
    }
    if ($Force -or -not $lastUsed -or $lastUsed -lt $cutoff) {
      & $rustupExe toolchain uninstall $toolchain | Out-Null
      if ($state.rust.ContainsKey($version)) {
        $state.rust.Remove($version)
      }
      Write-Host "Removed Rust toolchain $toolchain"
    }
  }
}

$json = $state | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText($stateFile, $json, [System.Text.Encoding]::UTF8)
