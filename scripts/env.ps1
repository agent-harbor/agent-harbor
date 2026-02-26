param(
  [switch]$Sync,
  [switch]$Gc,
  [Parameter(ValueFromRemainingArguments = $true)]
  [string[]]$Command
)

$ErrorActionPreference = "Stop"
$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$envScriptsDir = Join-Path $scriptRoot "windows-devenv"
$repoRoot = (Resolve-Path (Join-Path $scriptRoot "..")).Path
$worktreeEnvDir = Join-Path $repoRoot ".windows-diy"

# Design principle: the dev environment must be fully reproducible and deterministic.
# Fail fast if any required input/tool/version is missing or ambiguous; do not fall back
# to "latest" or heuristic defaults that could drift over time.
#
# Why this exists:
# - We support multiple worktrees and branches that may pin different tool or package versions.
# - A shared Windows DIY install root acts as a content-addressable cache of immutable artifacts,
#   primarily to speed up worktree creation by avoiding redundant downloads.
# - Worktree-local environments allow each worktree to change pinned dependencies independently
#   by updating references into the shared cache without mutating other worktrees' state.
# - Treating the cache as read-only and environments as local avoids cross-worktree contamination
#   while keeping cold-starts fast.
# - Environment state that can vary per worktree (venvs, node_modules, lockfile-derived installs)
#   must live under the worktree so it can diverge safely and be recreated deterministically.
#
# Policy:
# - WINDOWS_DIY_INSTALL_ROOT is cache-only and must never contain mutable, worktree-specific envs.
# - Worktree-specific environments are stored under .windows-diy in the repo root.
# - Any mismatch between pinned versions/locks and installed artifacts is a hard error.

$InstallRoot = $env:WINDOWS_DIY_INSTALL_ROOT
if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
  if ([string]::IsNullOrWhiteSpace($localAppData)) {
    throw "Could not resolve LocalApplicationData for default WINDOWS_DIY_INSTALL_ROOT."
  }
  $InstallRoot = (Join-Path (Join-Path $localAppData "agent-harbor") "windows-diy")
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

function Get-HostArch {
  $systemType = (Get-CimInstance Win32_ComputerSystem).SystemType.ToLower()
  switch -Regex ($systemType) {
    "arm64" { return "arm64" }
    "x64|x86_64" { return "x64" }
    default { throw "Unsupported OS architecture: $systemType" }
  }
}

function Get-VswherePath {
  $vswhereFromPath = Get-Command "vswhere.exe" -ErrorAction SilentlyContinue
  if ($vswhereFromPath) {
    return $vswhereFromPath.Source
  }
  $programFilesX86 = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)
  $candidate = Join-Path $programFilesX86 "Microsoft Visual Studio\Installer\vswhere.exe"
  if (Test-Path $candidate) {
    return $candidate
  }
  return $null
}

function Get-VsInstallCandidates {
  param([string[]]$RequiresComponents)
  $vswherePath = Get-VswherePath
  if (-not $vswherePath) {
    throw "vswhere.exe not found. Install Visual Studio Build Tools first."
  }
  $json = & $vswherePath -products * -requires @($RequiresComponents) -format json
  if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($json)) {
    throw "vswhere failed to enumerate Visual Studio Build Tools installations."
  }
  try {
    return $json | ConvertFrom-Json
  } catch {
    throw "Failed to parse vswhere output as JSON."
  }
}

function Resolve-VsInstallPath {
  param(
    [string]$MsvcToolsVersion,
    [string]$WindowsSdkVersion,
    [string[]]$RequiresComponents
  )
  $candidates = Get-VsInstallCandidates -RequiresComponents $RequiresComponents
  if (-not $candidates) {
    throw "No Visual Studio Build Tools installations with required components were found."
  }

  $availableVctools = @()
  foreach ($candidate in $candidates) {
    $vsInstallPath = $candidate.installationPath
    if ([string]::IsNullOrWhiteSpace($vsInstallPath)) {
      continue
    }
    $vctoolsVersionFile = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
    if (Test-Path $vctoolsVersionFile) {
      $availableVctools += (Get-Content $vctoolsVersionFile | Select-Object -First 1).Trim()
    }
  }
  $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
  $sdkIncludeRoot = Join-Path $sdkRoot "Include"
  $availableSdks = @()
  if (Test-Path $sdkIncludeRoot) {
    $availableSdks = Get-ChildItem -Path $sdkIncludeRoot -Directory | Select-Object -ExpandProperty Name
  }

  foreach ($candidate in $candidates) {
    $vsInstallPath = $candidate.installationPath
    if ([string]::IsNullOrWhiteSpace($vsInstallPath)) {
      continue
    }
    $vctoolsVersionFile = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
    if (-not (Test-Path $vctoolsVersionFile)) {
      continue
    }
    $vctoolsVersion = (Get-Content $vctoolsVersionFile | Select-Object -First 1).Trim()
    if ($vctoolsVersion -ne $MsvcToolsVersion) {
      continue
    }
    $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
    $sdkIncludeRoot = Join-Path $sdkRoot "Include"
    $sdkLibRoot = Join-Path $sdkRoot "Lib"
    $sdkIncludeDir = Join-Path $sdkIncludeRoot $WindowsSdkVersion
    $sdkLibDir = Join-Path $sdkLibRoot $WindowsSdkVersion
    if ((Test-Path $sdkIncludeDir) -and (Test-Path $sdkLibDir)) {
      return $vsInstallPath
    }
  }

  $availableVctools = ($availableVctools | Where-Object { $_ } | Sort-Object -Unique)
  $availableSdks = ($availableSdks | Where-Object { $_ } | Sort-Object -Unique)
  $vctoolsList = if ($availableVctools.Count -gt 0) { $availableVctools -join ", " } else { "<none>" }
  $sdkList = if ($availableSdks.Count -gt 0) { $availableSdks -join ", " } else { "<none>" }
  throw "No Visual Studio Build Tools installation matched MSVC tools $MsvcToolsVersion and Windows SDK $WindowsSdkVersion. Installed MSVC tools: $vctoolsList. Installed Windows SDKs: $sdkList."
}

function Ensure-MsvcSdkEnvironment {
  param(
    [string]$LlvmBinDir,
    [string]$MsvcToolsVersion,
    [string]$WindowsSdkVersion
  )

  $targetArch = Get-HostArch
  $requiresComponents = @("Microsoft.VisualStudio.Workload.VCTools", "Microsoft.VisualStudio.Component.Windows11SDK.26100")
  if ($targetArch -eq "arm64") {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  } else {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
  }
  $vsInstallPath = Resolve-VsInstallPath `
    -MsvcToolsVersion $MsvcToolsVersion `
    -WindowsSdkVersion $WindowsSdkVersion `
    -RequiresComponents $requiresComponents

  $vcRoot = Join-Path $vsInstallPath "VC\Tools\MSVC\$MsvcToolsVersion"
  $vcBin = Join-Path $vcRoot "bin\Host$targetArch\$targetArch"
  $vcInclude = Join-Path $vcRoot "include"
  $vcLib = Join-Path $vcRoot "lib\$targetArch"
  if (-not (Test-Path (Join-Path $vcBin "link.exe"))) {
    throw "MSVC linker not found at $vcBin\\link.exe."
  }

  $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
  $sdkIncludeRoot = Join-Path $sdkRoot "Include"
  $sdkLibRoot = Join-Path $sdkRoot "Lib"
  $sdkVersion = $WindowsSdkVersion

  $sdkIncludeDirs = @(
    (Join-Path $sdkIncludeRoot "$sdkVersion\ucrt"),
    (Join-Path $sdkIncludeRoot "$sdkVersion\um"),
    (Join-Path $sdkIncludeRoot "$sdkVersion\shared"),
    (Join-Path $sdkIncludeRoot "$sdkVersion\winrt"),
    (Join-Path $sdkIncludeRoot "$sdkVersion\cppwinrt")
  )
  $sdkLibDirs = @(
    (Join-Path $sdkLibRoot "$sdkVersion\ucrt\$targetArch"),
    (Join-Path $sdkLibRoot "$sdkVersion\um\$targetArch")
  )
  foreach ($dir in ($sdkIncludeDirs + $sdkLibDirs)) {
    if (-not (Test-Path $dir)) {
      throw "Required Windows SDK path is missing: $dir"
    }
  }

  $env:PATH = "$LlvmBinDir;$vcBin;$env:PATH"
  $env:INCLUDE = (@($vcInclude) + $sdkIncludeDirs) -join ";"
  $env:LIB = (@($vcLib) + $sdkLibDirs) -join ";"
  $clExe = Join-Path $vcBin "cl.exe"
  $clangClExe = Join-Path $LlvmBinDir "clang-cl.exe"
  if ($targetArch -eq "arm64" -and (Test-Path $clangClExe)) {
    # aws-lc-sys prefers clang-cl on Windows ARM64 to build ARM assembly sources correctly.
    $env:CC = "clang-cl.exe"
    $env:CXX = "clang-cl.exe"
  } elseif (Test-Path $clExe) {
    $env:CC = "cl.exe"
    $env:CXX = "cl.exe"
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
$pythonRuntimeX64 = $versions["WINDOWS_PYTHON_RUNTIME_X64"]
$pythonRuntimeArm64 = $versions["WINDOWS_PYTHON_RUNTIME_ARM64"]
$uvVersion = $versions["UV_VERSION"]
$llvmVersion = $versions["DIY_LLVM_VERSION"]
$jqVersion = $versions["DIY_JQ_VERSION"]
$prekVersion = $versions["PREK_VERSION"]
$neovimVersion = $versions["DIY_NEOVIM_VERSION"]
$windowsTerminalVersion = $versions["DIY_WINDOWS_TERMINAL_VERSION"]
$msvcToolsVersion = $versions["WINDOWS_VCTOOLS_VERSION"]
$windowsSdkVersion = $versions["WINDOWS_SDK_VERSION"]
if ([string]::IsNullOrWhiteSpace($msvcToolsVersion)) {
  throw "WINDOWS_VCTOOLS_VERSION is missing from toolchain-versions.env."
}
if ([string]::IsNullOrWhiteSpace($windowsSdkVersion)) {
  throw "WINDOWS_SDK_VERSION is missing from toolchain-versions.env."
}
if ([string]::IsNullOrWhiteSpace($pythonRuntimeX64)) {
  throw "WINDOWS_PYTHON_RUNTIME_X64 is missing from toolchain-versions.env."
}
if ([string]::IsNullOrWhiteSpace($pythonRuntimeArm64)) {
  throw "WINDOWS_PYTHON_RUNTIME_ARM64 is missing from toolchain-versions.env."
}

$cargoBin = Join-Path $InstallRoot "cargo\bin"
$rustupHome = Join-Path $InstallRoot "rustup"
$nodeRoot = Join-Path $InstallRoot "node\$nodeVersion"
$pythonRoot = Join-Path $InstallRoot "python"
$pythonToolsDir = Join-Path $worktreeEnvDir "python-tools"
$pythonToolsBin = Join-Path $pythonToolsDir ".venv\\Scripts"
$pythonToolsPython = Join-Path $pythonToolsBin "python.exe"
$uvBin = Join-Path $InstallRoot "uv\$uvVersion"
$llvmRoot = Join-Path $InstallRoot "llvm\$llvmVersion"
$jqDir = Join-Path $InstallRoot "jq\$jqVersion"
$prekDir = Join-Path $InstallRoot "prek\$prekVersion"
$neovimRoot = Join-Path $InstallRoot "neovim\$neovimVersion"
$windowsTerminalRoot = Join-Path $InstallRoot "windows-terminal\$windowsTerminalVersion"
$nodeToolsDir = Join-Path $worktreeEnvDir "node-tools"
$customToolsDir = Join-Path $InstallRoot "bin"
$hostArch = Get-HostArch
$nodeTarget = if ($hostArch -eq "arm64") { "win-arm64" } else { "win-x64" }
$nodeDir = Join-Path $nodeRoot "node-v$nodeVersion-$nodeTarget"
$yarnCmd = Join-Path $nodeDir "yarn.cmd"
$clangDir = Get-ChildItem -Directory $llvmRoot -Filter "clang+llvm-$llvmVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
$neovimExe = Get-ChildItem -Path $neovimRoot -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
$wtExe = Get-ChildItem -Path $windowsTerminalRoot -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
$nodeToolsBinDir = Join-Path $nodeToolsDir "node_modules\\.bin"
$cspellCmd = Join-Path $nodeToolsBinDir "cspell.cmd"
$markdownlintCmd = Join-Path $nodeToolsBinDir "markdownlint-cli2.cmd"
$prettierCmd = Join-Path $nodeToolsBinDir "prettier.cmd"
$nodeExe = Join-Path $nodeDir "node.exe"
$justExe = Join-Path $cargoBin "just.exe"
$nextestExe = Join-Path $cargoBin "cargo-nextest.exe"
$cargoSortExe = Join-Path $cargoBin "cargo-sort.exe"
$taploExe = Join-Path $cargoBin "taplo.exe"
$nixpkgsFmtRnixExe = Join-Path $cargoBin "nixpkgs-fmt-rnix.exe"
$ahStatusLintExe = Join-Path $cargoBin "ah-status-lint.exe"
$shfmtExe = Join-Path $customToolsDir "shfmt.exe"
$addlicenseExe = Join-Path $customToolsDir "addlicense.exe"
$pythonRuntimeTarget = if ($hostArch -eq "arm64") { $pythonRuntimeArm64 } else { $pythonRuntimeX64 }
$pythonExe = Join-Path $pythonRoot "cpython-$pythonVersion-$pythonRuntimeTarget\\python.exe"

if ($Sync -or -not (Test-Path (Join-Path $cargoBin "rustc.exe")) -or -not (Test-Path $nodeExe) -or -not (Test-Path $yarnCmd) -or -not (Test-Path $pythonExe) -or -not (Test-Path $pythonToolsPython) -or -not $clangDir -or -not (Test-Path (Join-Path $jqDir "jq.exe")) -or -not (Test-Path (Join-Path $prekDir "prek.exe")) -or -not $neovimExe -or -not $wtExe -or -not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd) -or -not (Test-Path $justExe) -or -not (Test-Path $nextestExe) -or -not (Test-Path $cargoSortExe) -or -not (Test-Path $taploExe) -or -not (Test-Path $nixpkgsFmtRnixExe) -or -not (Test-Path $ahStatusLintExe) -or -not (Test-Path $shfmtExe) -or -not (Test-Path $addlicenseExe)) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-sync.ps1") -InstallRoot $InstallRoot
  $nodeDir = Join-Path $nodeRoot "node-v$nodeVersion-$nodeTarget"
  $yarnCmd = Join-Path $nodeDir "yarn.cmd"
  $nodeExe = Join-Path $nodeDir "node.exe"
  $clangDir = Get-ChildItem -Directory $llvmRoot -Filter "clang+llvm-$llvmVersion-*" -ErrorAction SilentlyContinue | Select-Object -First 1
  $neovimExe = Get-ChildItem -Path $neovimRoot -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  $wtExe = Get-ChildItem -Path $windowsTerminalRoot -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  $pythonRuntimeTarget = if ($hostArch -eq "arm64") { $pythonRuntimeArm64 } else { $pythonRuntimeX64 }
  $pythonExe = Join-Path $pythonRoot "cpython-$pythonVersion-$pythonRuntimeTarget\\python.exe"
  $pythonToolsPython = Join-Path $pythonToolsBin "python.exe"
}

if (-not (Test-Path $nodeExe)) {
  throw "Node $nodeVersion not found under $nodeRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $yarnCmd)) {
  throw "Yarn $yarnVersion not found under $nodeRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $pythonExe)) {
  throw "Python $pythonVersion not found under $pythonRoot. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $pythonToolsPython)) {
  throw "Python tools venv not found under $pythonToolsDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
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
if (-not (Test-Path $justExe)) {
  throw "just not found under $cargoBin. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $nextestExe)) {
  throw "cargo-nextest not found under $cargoBin. Run scripts/windows-devenv/windows-diy-sync.ps1."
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
$env:PATH = (($customToolsDir, $nodeToolsBinDir, $cargoBin, $nodeDir, $pythonToolsBin, $pythonBin, $uvBin, $llvmBin, $jqDir, $prekDir, $neovimBin, $wtBin) -join ";") + ";" + $env:PATH
Ensure-MsvcSdkEnvironment -LlvmBinDir $llvmBin -MsvcToolsVersion $msvcToolsVersion -WindowsSdkVersion $windowsSdkVersion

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
