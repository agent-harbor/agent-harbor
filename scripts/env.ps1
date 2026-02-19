param(
  [switch]$Sync,
  [switch]$Gc,
  [Parameter(ValueFromRemainingArguments = $true)]
  [string[]]$Command
)

$ErrorActionPreference = "Stop"
$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$envScriptsDir = Join-Path $scriptRoot "windows-devenv"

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

$InstallRoot = $env:WINDOWS_DIY_INSTALL_ROOT
if (-not $InstallRoot) {
  $InstallRoot = Get-DefaultInstallRoot
}
$env:WINDOWS_DIY_INSTALL_ROOT = $InstallRoot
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

function Get-PythonPlatformSuffixes {
  $systemType = (Get-CimInstance Win32_ComputerSystem).SystemType.ToLower()
  switch -Regex ($systemType) {
    "arm64" { return @("windows-aarch64-none", "windows-x86_64-none") }
    "x64|x86_64" { return @("windows-x86_64-none") }
    default { return @("windows") }
  }
}

function Convert-ToPosixPath {
  param([string]$Path)
  if (Get-Command cygpath -ErrorAction SilentlyContinue) {
    return (& cygpath -u $Path).Trim()
  }
  $normalized = $Path -replace "\\", "/"
  return [regex]::Replace($normalized, "^([A-Za-z]):", {
    param($m)
    "/" + $m.Groups[1].Value.ToLower()
  })
}

function Convert-WindowsPathsInCommandToPosix {
  param([string]$CommandText)
  $normalized = $CommandText -replace "\\", "/"
  return [regex]::Replace($normalized, "([A-Za-z]):/", {
    param($m)
    "/" + $m.Groups[1].Value.ToLower() + "/"
  })
}

$versions = Get-Versions -Path (Join-Path $envScriptsDir "toolchain-versions.env")
$nodeVersion = $versions["DIY_NODE_VERSION"]
$yarnVersion = $versions["DIY_YARN_VERSION"]
$pythonVersion = $versions["PYTHON_VERSION"]
$uvVersion = $versions["UV_VERSION"]
$llvmVersion = $versions["DIY_LLVM_VERSION"]
$jqVersion = $versions["DIY_JQ_VERSION"]
$prekVersion = $versions["PREK_VERSION"]
$neovimVersion = $versions["DIY_NEOVIM_VERSION"]
$windowsTerminalVersion = $versions["DIY_WINDOWS_TERMINAL_VERSION"]

$cargoBin = Join-Path $InstallRoot "cargo\bin"
$rustupHome = Join-Path $InstallRoot "rustup"
$nodeRoot = Join-Path $InstallRoot "node\$nodeVersion"
$pythonRoot = Join-Path $InstallRoot "python"
$uvBin = Join-Path $InstallRoot "uv\$uvVersion"
$llvmRoot = Join-Path $InstallRoot "llvm\$llvmVersion"
$jqDir = Join-Path $InstallRoot "jq\$jqVersion"
$prekDir = Join-Path $InstallRoot "prek\$prekVersion"
$neovimRoot = Join-Path $InstallRoot "neovim\$neovimVersion"
$windowsTerminalRoot = Join-Path $InstallRoot "windows-terminal\$windowsTerminalVersion"
$nodeToolsDir = Join-Path $InstallRoot "node-tools"
$customToolsDir = Join-Path $InstallRoot "bin"
$nodeDir = Get-ChildItem -Directory $nodeRoot -Filter "node-v$nodeVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
$yarnCmd = $null
if ($nodeDir) {
  $yarnCmd = Join-Path $nodeDir.FullName "yarn.cmd"
}
$clangDir = Get-ChildItem -Directory $llvmRoot -Filter "clang+llvm-$llvmVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
$neovimExe = Get-ChildItem -Path $neovimRoot -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
$wtExe = Get-ChildItem -Path $windowsTerminalRoot -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
$cspellCmd = Join-Path $nodeToolsDir "cspell.cmd"
$markdownlintCmd = Join-Path $nodeToolsDir "markdownlint-cli2.cmd"
$prettierCmd = Join-Path $nodeToolsDir "prettier.cmd"
$cargoSortExe = Join-Path $cargoBin "cargo-sort.exe"
$taploExe = Join-Path $cargoBin "taplo.exe"
$nixpkgsFmtRnixExe = Join-Path $cargoBin "nixpkgs-fmt-rnix.exe"
$ahStatusLintExe = Join-Path $cargoBin "ah-status-lint.exe"
$shfmtExe = Join-Path $customToolsDir "shfmt.exe"
$addlicenseExe = Join-Path $customToolsDir "addlicense.exe"
$pySuffixes = Get-PythonPlatformSuffixes
$pythonExe = $null
foreach ($suffix in $pySuffixes) {
  $candidate = Join-Path $pythonRoot "cpython-$pythonVersion-$suffix\python.exe"
  if (Test-Path $candidate) {
    $pythonExe = $candidate
    break
  }
}
if (-not $pythonExe) {
  $pythonExe = Join-Path $pythonRoot "cpython-$pythonVersion-$($pySuffixes[0])\python.exe"
}

if ($Sync -or -not (Test-Path (Join-Path $cargoBin "rustc.exe")) -or -not $nodeDir -or -not (Test-Path $yarnCmd) -or -not (Test-Path $pythonExe) -or -not $clangDir -or -not (Test-Path (Join-Path $jqDir "jq.exe")) -or -not (Test-Path (Join-Path $prekDir "prek.exe")) -or -not $neovimExe -or -not $wtExe -or -not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd) -or -not (Test-Path $cargoSortExe) -or -not (Test-Path $taploExe) -or -not (Test-Path $nixpkgsFmtRnixExe) -or -not (Test-Path $ahStatusLintExe) -or -not (Test-Path $shfmtExe) -or -not (Test-Path $addlicenseExe)) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-sync.ps1") -InstallRoot $InstallRoot
  $nodeDir = Get-ChildItem -Directory $nodeRoot -Filter "node-v$nodeVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
  $yarnCmd = $null
  if ($nodeDir) {
    $yarnCmd = Join-Path $nodeDir.FullName "yarn.cmd"
  }
  $clangDir = Get-ChildItem -Directory $llvmRoot -Filter "clang+llvm-$llvmVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
  $neovimExe = Get-ChildItem -Path $neovimRoot -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  $wtExe = Get-ChildItem -Path $windowsTerminalRoot -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  $pythonExe = $null
  foreach ($suffix in $pySuffixes) {
    $candidate = Join-Path $pythonRoot "cpython-$pythonVersion-$suffix\python.exe"
    if (Test-Path $candidate) {
      $pythonExe = $candidate
      break
    }
  }
  if (-not $pythonExe) {
    $pythonExe = Join-Path $pythonRoot "cpython-$pythonVersion-$($pySuffixes[0])\python.exe"
  }
}

if (-not $nodeDir) {
  throw "Node directory not found under $nodeRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $yarnCmd)) {
  throw "Yarn $yarnVersion not found under $nodeRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $pythonExe)) {
  throw "Python $pythonVersion not found under $pythonRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not $clangDir) {
  throw "LLVM/clang $llvmVersion not found under $llvmRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path (Join-Path $jqDir "jq.exe"))) {
  throw "jq $jqVersion not found under $jqDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not $neovimExe) {
  throw "Neovim $neovimVersion not found under $neovimRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not $wtExe) {
  throw "Windows Terminal $windowsTerminalVersion not found under $windowsTerminalRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd)) {
  throw "Node hook tools not found under $nodeToolsDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $cargoSortExe) -or -not (Test-Path $taploExe) -or -not (Test-Path $nixpkgsFmtRnixExe) -or -not (Test-Path $ahStatusLintExe)) {
  throw "Cargo hook tools not found under $cargoBin. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $shfmtExe) -or -not (Test-Path $addlicenseExe)) {
  throw "Custom hook tools not found under $customToolsDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
}

$env:RUSTUP_HOME = $rustupHome
$env:CARGO_HOME = Join-Path $InstallRoot "cargo"
$pythonBin = Split-Path -Parent $pythonExe
$llvmBin = Join-Path $clangDir.FullName "bin"
$neovimBin = Split-Path -Parent $neovimExe.FullName
$wtBin = Split-Path -Parent $wtExe.FullName
$env:PATH = (($customToolsDir, $nodeToolsDir, $cargoBin, $nodeDir.FullName, $pythonBin, $uvBin, $llvmBin, $jqDir, $prekDir, $neovimBin, $wtBin) -join ";") + ";" + $env:PATH
if (-not $env:CC) { $env:CC = "clang-cl" }
if (-not $env:CXX) { $env:CXX = "clang-cl" }

& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-mark-used.ps1") -InstallRoot $InstallRoot | Out-Null
if ($Gc) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-gc.ps1") -InstallRoot $InstallRoot | Out-Null
}

if ($Command.Count -gt 0) {
  if ($Command.Count -eq 1) {
    $bash = Get-Command bash.exe -ErrorAction SilentlyContinue
    if ($bash) {
      $repoRootPosix = Convert-ToPosixPath (Join-Path $scriptRoot "..")
      $commandText = Convert-WindowsPathsInCommandToPosix $Command[0]
      & $bash.Source -lc "cd '$repoRootPosix' && source ./scripts/windows-devenv/env.sh && $commandText"
    } else {
      Invoke-Expression -Command $Command[0]
    }
  } else {
    $cmd = $Command[0]
    $args = $Command[1..($Command.Count - 1)]
    & $cmd @args
  }
  exit $LASTEXITCODE
}

Write-Host "DIY environment active."
Write-Host "RUSTUP_HOME=$env:RUSTUP_HOME"
Write-Host "CARGO_HOME=$env:CARGO_HOME"
