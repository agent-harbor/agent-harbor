param(
  [string]$InstallRoot,
  [switch]$Force
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  $InstallRoot = [Environment]::GetEnvironmentVariable("WINDOWS_DIY_INSTALL_ROOT")
}
if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
  if (Test-Path "D:\") {
    $InstallRoot = "D:\blocksense-dev-deps"
  } else {
    $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ([string]::IsNullOrWhiteSpace($localAppData)) {
      throw "Could not resolve LocalApplicationData for default WINDOWS_DIY_INSTALL_ROOT."
    }
    $InstallRoot = (Join-Path (Join-Path $localAppData "agent-harbor") "windows-diy")
  }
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

function Get-HostArchTarget {
  $systemType = (Get-CimInstance Win32_ComputerSystem).SystemType.ToLower()
  switch -Regex ($systemType) {
    "arm64" { return @{ Rust = "aarch64-pc-windows-msvc"; Node = "win-arm64"; Uv = "aarch64-pc-windows-msvc"; Llvm = "aarch64-pc-windows-msvc"; Prek = "aarch64-pc-windows-msvc" } }
    "x64|x86_64" { return @{ Rust = "x86_64-pc-windows-msvc"; Node = "win-x64"; Uv = "x86_64-pc-windows-msvc"; Llvm = "x86_64-pc-windows-msvc"; Prek = "x86_64-pc-windows-msvc" } }
    default { throw "Unsupported OS architecture: $systemType" }
  }
}

function Ensure-Dir {
  param([string]$Path)
  New-Item -ItemType Directory -Force -Path $Path | Out-Null
}

function Download-File {
  param(
    [string]$Url,
    [string]$OutFile
  )
  Write-Host "Downloading $Url"
  Invoke-WebRequest -Uri $Url -OutFile $OutFile
}

function Get-RequiredSha256 {
  param(
    [hashtable]$Versions,
    [string]$Key
  )
  if (-not $Versions.ContainsKey($Key)) {
    throw "Missing required SHA256 entry '$Key' in toolchain-versions.env"
  }
  $value = $Versions[$Key]
  if ([string]::IsNullOrWhiteSpace($value)) {
    throw "SHA256 entry '$Key' in toolchain-versions.env is empty"
  }
  return $value.Trim().ToLower()
}

function Assert-FileSha256 {
  param(
    [string]$Path,
    [string]$Expected,
    [string]$Label
  )
  if (-not (Test-Path $Path)) {
    throw "File not found for SHA256 verification: $Path"
  }
  $actual = (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLower()
  if ($actual -ne $Expected.ToLower()) {
    throw "SHA256 mismatch for $Label. Expected $Expected, got $actual."
  }
}

function Get-WindowsArchFromRustTarget {
  param([string]$RustTarget)
  if ($RustTarget -like "aarch64-*") { return "arm64" }
  if ($RustTarget -like "x86_64-*") { return "x64" }
  throw "Unsupported Rust target for Windows arch mapping: $RustTarget"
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
  # Try component-filtered query first
  $json = & $vswherePath -products * -requires @($RequiresComponents) -format json
  if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($json)) {
    try {
      $result = $json | ConvertFrom-Json
      if ($result -and $result.Count -gt 0) {
        return $result
      }
    } catch {}
  }
  # Fall back to finding any VS installation (some runners register components
  # differently but still have the required tools on disk)
  $json = & $vswherePath -products * -format json
  if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($json)) {
    throw "vswhere failed to enumerate Visual Studio installations."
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
    [string]$RustTarget,
    [string]$LlvmBinDir,
    [string]$MsvcToolsVersion,
    [string]$WindowsSdkVersion
  )

  $targetArch = Get-WindowsArchFromRustTarget -RustTarget $RustTarget
  $hostArch = $targetArch
  # Only require VCTools workload and VC.Tools component via vswhere.
  # Windows SDK availability is verified by directory check in Resolve-VsInstallPath,
  # since the SDK may be installed independently (e.g., on CI runners).
  $requiresComponents = @("Microsoft.VisualStudio.Workload.VCTools")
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
  $vcBin = Join-Path $vcRoot "bin\Host$hostArch\$targetArch"
  $vcInclude = Join-Path $vcRoot "include"
  $vcLib = Join-Path $vcRoot "lib\$targetArch"
  if (-not (Test-Path (Join-Path $vcBin "link.exe"))) {
    throw "MSVC linker not found at $vcBin\link.exe."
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
  $env:CC = "clang-cl"
  $env:CXX = "clang-cl"
}

$versions = Get-Versions -Path (Join-Path $PSScriptRoot "toolchain-versions.env")
$rustVersion = $versions["RUST_VERSION"]
$rustupInitVersion = $versions["RUSTUP_INIT_VERSION"]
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
$cargoSortVersion = $versions["DIY_CARGO_SORT_VERSION"]
$taploCliVersion = $versions["DIY_TAPLO_CLI_VERSION"]
$nixpkgsFmtRnixVersion = $versions["DIY_NIXPKGS_FMT_RNIX_VERSION"]
$shfmtVersion = $versions["DIY_SHFMT_VERSION"]
$addlicenseVersion = $versions["DIY_ADDLICENSE_VERSION"]
$cspellVersion = $versions["DIY_CSPELL_VERSION"]
$markdownlintCli2Version = $versions["DIY_MARKDOWNLINT_CLI2_VERSION"]
$prettierVersion = $versions["DIY_PRETTIER_VERSION"]
$justVersion = $versions["JUST_VERSION"]
$nextestVersion = $versions["CARGO_NEXTEST_VERSION"]
if ([string]::IsNullOrWhiteSpace($rustupInitVersion)) {
  throw "RUSTUP_INIT_VERSION is missing from toolchain-versions.env"
}
if ([string]::IsNullOrWhiteSpace($msvcToolsVersion)) {
  throw "WINDOWS_VCTOOLS_VERSION is missing from toolchain-versions.env"
}
if ([string]::IsNullOrWhiteSpace($windowsSdkVersion)) {
  throw "WINDOWS_SDK_VERSION is missing from toolchain-versions.env"
}
if ([string]::IsNullOrWhiteSpace($pythonRuntimeX64)) {
  throw "WINDOWS_PYTHON_RUNTIME_X64 is missing from toolchain-versions.env"
}
if ([string]::IsNullOrWhiteSpace($pythonRuntimeArm64)) {
  throw "WINDOWS_PYTHON_RUNTIME_ARM64 is missing from toolchain-versions.env"
}

$targets = Get-HostArchTarget
$nodeDir = Join-Path $InstallRoot "node\$nodeVersion"
$rustupHome = Join-Path $InstallRoot "rustup"
$cargoHome = Join-Path $InstallRoot "cargo"
$pythonRoot = Join-Path $InstallRoot "python"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\\..")).Path
$worktreeEnvDir = Join-Path $repoRoot ".windows-diy"
$pythonToolsDir = Join-Path $worktreeEnvDir "python-tools"
$pythonToolsSourceDir = Join-Path $PSScriptRoot "python-tools"
$uvDir = Join-Path $InstallRoot "uv\$uvVersion"
$llvmDir = Join-Path $InstallRoot "llvm\$llvmVersion"
$jqDir = Join-Path $InstallRoot "jq\$jqVersion"
$prekDir = Join-Path $InstallRoot "prek\$prekVersion"
$neovimDir = Join-Path $InstallRoot "neovim\$neovimVersion"
$windowsTerminalDir = Join-Path $InstallRoot "windows-terminal\$windowsTerminalVersion"
$corepackHome = Join-Path $InstallRoot "corepack"
$nodeToolsDir = Join-Path $worktreeEnvDir "node-tools"
$nodeToolsSourceDir = Join-Path $PSScriptRoot "node-tools"
$customToolsBinDir = Join-Path $InstallRoot "bin"
$tempDir = Join-Path $InstallRoot "tmp"

Ensure-Dir $nodeDir
Ensure-Dir $rustupHome
Ensure-Dir $cargoHome
Ensure-Dir $pythonRoot
Ensure-Dir $pythonToolsDir
Ensure-Dir $uvDir
Ensure-Dir $llvmDir
Ensure-Dir $jqDir
Ensure-Dir $prekDir
Ensure-Dir $neovimDir
Ensure-Dir $windowsTerminalDir
Ensure-Dir $corepackHome
Ensure-Dir $worktreeEnvDir
Ensure-Dir $nodeToolsDir
Ensure-Dir $customToolsBinDir
Ensure-Dir $tempDir

# Ensure rustup shims resolve against the project-local DIY toolchain state.
$env:RUSTUP_HOME = $rustupHome
$env:CARGO_HOME = $cargoHome

$nodeFile = "node-v$nodeVersion-$($targets.Node).zip"
$nodeZip = Join-Path $tempDir ("node-" + [Guid]::NewGuid().ToString("N") + ".zip")
$nodeUrl = "https://nodejs.org/dist/v$nodeVersion/$nodeFile"
$nodeExe = Join-Path $nodeDir "node-v$nodeVersion-$($targets.Node)\node.exe"
if ($Force -or -not (Test-Path $nodeExe)) {
  Download-File -Url $nodeUrl -OutFile $nodeZip
  $nodeShaKey = if ($targets.Node -eq "win-arm64") { "DIY_NODE_SHA256_WIN_ARM64" } else { "DIY_NODE_SHA256_WIN_X64" }
  $nodeSha = Get-RequiredSha256 -Versions $versions -Key $nodeShaKey
  Assert-FileSha256 -Path $nodeZip -Expected $nodeSha -Label $nodeFile
  Expand-Archive -Path $nodeZip -DestinationPath $nodeDir -Force
}

$nodeInstallDir = Split-Path -Parent $nodeExe
$corepackCmd = Join-Path $nodeInstallDir "corepack.cmd"
$yarnCmd = Join-Path $nodeInstallDir "yarn.cmd"
if (-not (Test-Path $corepackCmd)) {
  throw "corepack.cmd not found at $corepackCmd after Node sync."
}
$env:COREPACK_HOME = $corepackHome
if ($Force -or -not (Test-Path $yarnCmd)) {
  # Corepack resolves its own binary by name; ensure nodeInstallDir is discoverable.
  $previousPath = $env:PATH
  $env:PATH = "$nodeInstallDir;$previousPath"
  try {
    & $corepackCmd enable
    if ($LASTEXITCODE -ne 0) {
      throw "corepack enable failed with exit code $LASTEXITCODE"
    }
    & $corepackCmd prepare "yarn@$yarnVersion" --activate
    if ($LASTEXITCODE -ne 0) {
      throw "corepack prepare yarn@$yarnVersion failed with exit code $LASTEXITCODE"
    }
  } finally {
    $env:PATH = $previousPath
  }
}

# Some Windows/Corepack combinations do not materialize yarn.cmd even after prepare+activate.
# Provide a local shim that routes through Corepack so downstream scripts can rely on yarn.cmd.
if (-not (Test-Path $yarnCmd)) {
  $yarnShim = "@echo off`r`n`"%~dp0corepack.cmd`" yarn %*`r`n"
  [System.IO.File]::WriteAllText($yarnCmd, $yarnShim, [System.Text.Encoding]::ASCII)
}

if (-not (Test-Path $yarnCmd)) {
  throw "yarn.cmd not found at $yarnCmd after Corepack sync."
}
$npmCmd = Join-Path $nodeInstallDir "npm.cmd"
if (-not (Test-Path $npmCmd)) {
  throw "npm.cmd not found at $npmCmd after Node sync."
}
$nodeToolsPackageJson = Join-Path $nodeToolsSourceDir "package.json"
$nodeToolsPackageLock = Join-Path $nodeToolsSourceDir "package-lock.json"
if (-not (Test-Path $nodeToolsPackageJson) -or -not (Test-Path $nodeToolsPackageLock)) {
  throw "Node tools lock files are missing under $nodeToolsSourceDir."
}
$nodeToolsSpec = Get-Content -Raw -Path $nodeToolsPackageJson | ConvertFrom-Json
if ($nodeToolsSpec.dependencies.cspell -ne $cspellVersion -or
  $nodeToolsSpec.dependencies.'markdownlint-cli2' -ne $markdownlintCli2Version -or
  $nodeToolsSpec.dependencies.prettier -ne $prettierVersion) {
  throw "Node tools versions in $nodeToolsPackageJson do not match toolchain-versions.env."
}
$nodeToolsBinDir = Join-Path $nodeToolsDir "node_modules\\.bin"
$cspellCmd = Join-Path $nodeToolsBinDir "cspell.cmd"
$markdownlintCmd = Join-Path $nodeToolsBinDir "markdownlint-cli2.cmd"
$prettierCmd = Join-Path $nodeToolsBinDir "prettier.cmd"
if ($Force -or -not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd)) {
  Copy-Item -Path $nodeToolsPackageJson -Destination (Join-Path $nodeToolsDir "package.json") -Force
  Copy-Item -Path $nodeToolsPackageLock -Destination (Join-Path $nodeToolsDir "package-lock.json") -Force
  & $npmCmd ci --prefix $nodeToolsDir --ignore-scripts --no-audit --no-fund
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to install Node hook tools into $nodeToolsDir"
  }
}

$rustcExe = Join-Path $cargoHome "bin\rustc.exe"
$needsRust = $Force
if (-not $needsRust) {
  if (-not (Test-Path $rustcExe)) {
    $needsRust = $true
  } else {
    # rustup can leave rustc present but unusable until a default toolchain is set.
    # Probe through cmd.exe so this stays a normal exit-code check.
    $currentRust = cmd /d /c "`"$rustcExe`" --version 2>nul"
    $needsRust = ($LASTEXITCODE -ne 0) -or [string]::IsNullOrWhiteSpace($currentRust) -or ($currentRust -notmatch [regex]::Escape("rustc $rustVersion"))
  }
}

if ($needsRust) {
  $rustupInit = Join-Path $tempDir ("rustup-init-" + [Guid]::NewGuid().ToString("N") + ".exe")
  $rustupUrl = "https://static.rust-lang.org/rustup/archive/$rustupInitVersion/$($targets.Rust)/rustup-init.exe"
  Download-File -Url $rustupUrl -OutFile $rustupInit
  $rustupShaKey = "RUSTUP_INIT_SHA256_" + $targets.Rust.Replace("-", "_").ToUpperInvariant()
  $rustupSha = Get-RequiredSha256 -Versions $versions -Key $rustupShaKey
  Assert-FileSha256 -Path $rustupInit -Expected $rustupSha -Label "rustup-init.exe"
  $env:RUSTUP_HOME = $rustupHome
  $env:CARGO_HOME = $cargoHome
  & $rustupInit -y --default-toolchain $rustVersion --profile minimal --no-modify-path
}

$rustupExe = Join-Path $cargoHome "bin\rustup.exe"
if (-not (Test-Path $rustupExe)) {
  throw "rustup.exe not found at $rustupExe after Rust sync."
}

$packagingTarget = "x86_64-pc-windows-msvc"
$installedTargets = & $rustupExe target list --installed --toolchain $rustVersion 2>$null
if ($LASTEXITCODE -ne 0 -or -not ($installedTargets -contains $packagingTarget)) {
  & $rustupExe target add $packagingTarget --toolchain $rustVersion
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to add Rust target $packagingTarget for toolchain $rustVersion"
  }
}

$uvExe = Join-Path $uvDir "uv.exe"
if ($Force -or -not (Test-Path $uvExe)) {
  $uvZipName = "uv-$($targets.Uv).zip"
  $uvZip = Join-Path $tempDir ("uv-" + [Guid]::NewGuid().ToString("N") + ".zip")
  $uvUrl = "https://github.com/astral-sh/uv/releases/download/$uvVersion/$uvZipName"
  Download-File -Url $uvUrl -OutFile $uvZip
  $uvShaKey = "UV_SHA256_" + $targets.Uv.Replace("-", "_").ToUpperInvariant()
  $uvSha = Get-RequiredSha256 -Versions $versions -Key $uvShaKey
  Assert-FileSha256 -Path $uvZip -Expected $uvSha -Label $uvZipName
  Expand-Archive -Path $uvZip -DestinationPath $uvDir -Force
}

$pythonRuntimeTarget = if ($targets.Rust -like "aarch64-*") { $pythonRuntimeArm64 } else { $pythonRuntimeX64 }
$pythonExePrimary = Join-Path $pythonRoot "cpython-$pythonVersion-$pythonRuntimeTarget\python.exe"
$needsPython = $Force -or (-not (Test-Path $pythonExePrimary))
if ($needsPython) {
  & $uvExe python install "cpython-$pythonVersion-$pythonRuntimeTarget" --install-dir $pythonRoot
  $primaryOk = ($LASTEXITCODE -eq 0) -and (Test-Path $pythonExePrimary)
  if (-not $primaryOk) {
    throw "Failed to install Python runtime cpython-$pythonVersion-$pythonRuntimeTarget"
  }
}
$pythonToolsLock = Join-Path $pythonToolsSourceDir "requirements.lock"
if (-not (Test-Path $pythonToolsLock)) {
  throw "Python tools lockfile is missing at $pythonToolsLock."
}
$pythonToolsVenv = Join-Path $pythonToolsDir ".venv"
$pythonToolsPython = Join-Path $pythonToolsVenv "Scripts\\python.exe"
if ($Force -or -not (Test-Path $pythonToolsPython)) {
  & $pythonExePrimary -m venv $pythonToolsVenv
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to create Python tools venv at $pythonToolsVenv"
  }
}
& $pythonToolsPython -m pip install --require-hashes --no-input --disable-pip-version-check -r $pythonToolsLock
if ($LASTEXITCODE -ne 0) {
  throw "Failed to sync Python tools from $pythonToolsLock"
}

$llvmPackage = "clang+llvm-$llvmVersion-$($targets.Llvm)"
$llvmExe = Join-Path $llvmDir "$llvmPackage\bin\clang.exe"
if ($Force -or -not (Test-Path $llvmExe)) {
  $llvmArchive = Join-Path $tempDir ("llvm-" + [Guid]::NewGuid().ToString("N") + ".tar.xz")
  $llvmUrl = "https://github.com/llvm/llvm-project/releases/download/llvmorg-$llvmVersion/$llvmPackage.tar.xz"
  Download-File -Url $llvmUrl -OutFile $llvmArchive
  $llvmShaKey = "LLVM_SHA256_" + $targets.Llvm.Replace("-", "_").ToUpperInvariant()
  $llvmSha = Get-RequiredSha256 -Versions $versions -Key $llvmShaKey
  Assert-FileSha256 -Path $llvmArchive -Expected $llvmSha -Label "$llvmPackage.tar.xz"
  $tarExe = Join-Path $env:WINDIR "System32\tar.exe"
  if (-not (Test-Path $tarExe)) {
    throw "Windows tar.exe not found at $tarExe"
  }
  & $tarExe -xf $llvmArchive -C $llvmDir
}

if (-not (Test-Path $llvmExe)) {
  throw "clang.exe not found at $llvmExe after LLVM sync."
}
$llvmBinDir = Split-Path -Parent $llvmExe

# Set up MSVC SDK environment so cargo install can link.
# In CI, env.ps1 ensures VS components are installed before calling this script.
# Skip if VS Build Tools with required components are not yet available.
$syncMsvcOk = $true
try {
  Ensure-MsvcSdkEnvironment `
    -RustTarget $targets.Rust `
    -LlvmBinDir $llvmBinDir `
    -MsvcToolsVersion $msvcToolsVersion `
    -WindowsSdkVersion $windowsSdkVersion
  $rustLinkerEnv = "CARGO_TARGET_{0}_LINKER" -f (($targets.Rust -replace "-", "_").ToUpperInvariant())
  Set-Item -Path ("Env:" + $rustLinkerEnv) -Value "lld-link.exe"
} catch {
  Write-Host "WARNING: MSVC SDK environment not available yet: $_"
  Write-Host "Skipping cargo install steps that require a linker."
  $syncMsvcOk = $false
}

$cargoExe = Join-Path $cargoHome "bin\cargo.exe"
if (-not (Test-Path $cargoExe)) {
  throw "cargo.exe not found at $cargoExe after Rust sync."
}
$nextestTarget = $targets.Rust
$nextestHashKey = "CARGO_NEXTEST_SHA256_" + $nextestTarget.Replace("-", "_").ToUpper()
$nextestSha = ""
if ($versions.ContainsKey($nextestHashKey)) {
  $nextestSha = $versions[$nextestHashKey]
}
$nextestExe = Join-Path $cargoHome "bin\cargo-nextest.exe"
$needsNextest = $Force
if (-not $needsNextest) {
  if (-not (Test-Path $nextestExe)) {
    $needsNextest = $true
  } else {
    $currentNextest = & $nextestExe --version 2>$null
    $currentNextestLine = $null
    if ($currentNextest) {
      $currentNextestLine = $currentNextest | Select-Object -First 1
    }
    $needsNextest = ($LASTEXITCODE -ne 0) -or [string]::IsNullOrWhiteSpace($currentNextestLine) -or ($currentNextestLine -notmatch [regex]::Escape("cargo-nextest $nextestVersion"))
  }
}
if ($needsNextest) {
  if ([string]::IsNullOrWhiteSpace($nextestVersion)) {
    throw "CARGO_NEXTEST_VERSION is missing from toolchain-versions.env"
  }
  $nextestArgs = @(
    "-DestinationDir", (Join-Path $cargoHome "bin"),
    "-Version", $nextestVersion,
    "-Target", $nextestTarget
  )
  if (-not [string]::IsNullOrWhiteSpace($nextestSha)) {
    $nextestArgs += @("-Sha256", $nextestSha)
  }
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot "..\\install-cargo-nextest.ps1") @nextestArgs
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to install cargo-nextest $nextestVersion"
  }
}
if ($syncMsvcOk) {
  $justExe = Join-Path $cargoHome "bin\just.exe"
  $needsJust = $Force
  if (-not $needsJust) {
    if (-not (Test-Path $justExe)) {
      $needsJust = $true
    } else {
      $currentJust = cmd /d /c "`"$justExe`" --version 2>nul"
      $needsJust = ($LASTEXITCODE -ne 0) -or [string]::IsNullOrWhiteSpace($currentJust) -or ($currentJust -notmatch [regex]::Escape("just $justVersion"))
    }
  }
  if ($needsJust) {
    if ([string]::IsNullOrWhiteSpace($justVersion)) {
      throw "JUST_VERSION is missing from toolchain-versions.env"
    }
    & $cargoExe install --locked just --version $justVersion
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install just $justVersion"
    }
  }
  $cargoSortExe = Join-Path $cargoHome "bin\cargo-sort.exe"
  if ($Force -or -not (Test-Path $cargoSortExe)) {
    & $cargoExe install --locked cargo-sort --version $cargoSortVersion
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install cargo-sort $cargoSortVersion"
    }
  }
  $taploExe = Join-Path $cargoHome "bin\taplo.exe"
  if ($Force -or -not (Test-Path $taploExe)) {
    & $cargoExe install --locked taplo-cli --version $taploCliVersion
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install taplo-cli $taploCliVersion"
    }
  }
  $nixpkgsFmtRnixExe = Join-Path $cargoHome "bin\nixpkgs-fmt-rnix.exe"
  if ($Force -or -not (Test-Path $nixpkgsFmtRnixExe)) {
    & $cargoExe install --locked nixpkgs-fmt-rnix --version $nixpkgsFmtRnixVersion
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install nixpkgs-fmt-rnix $nixpkgsFmtRnixVersion"
    }
  }
  $ahStatusLintDir = Join-Path $repoRoot "crates\ah-status-lint"
  $ahStatusLintExe = Join-Path $cargoHome "bin\ah-status-lint.exe"
  if ($Force -or -not (Test-Path $ahStatusLintExe)) {
    & $cargoExe install --locked --path $ahStatusLintDir --bin ah-status-lint
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install ah-status-lint from $ahStatusLintDir"
    }
  }
} # end if ($syncMsvcOk)

$jqExe = Join-Path $jqDir "jq.exe"
if ($Force -or -not (Test-Path $jqExe)) {
  $jqTag = if ($jqVersion.StartsWith("jq-")) { $jqVersion } else { "jq-$jqVersion" }
  $jqAsset = "jq-win64.exe"
  $jqUrl = "https://github.com/jqlang/jq/releases/download/$jqTag/$jqAsset"
  $jqDownload = Join-Path $tempDir ("jq-" + [Guid]::NewGuid().ToString("N") + ".exe")
  Download-File -Url $jqUrl -OutFile $jqDownload
  $jqSha = Get-RequiredSha256 -Versions $versions -Key "JQ_SHA256_WIN64"
  Assert-FileSha256 -Path $jqDownload -Expected $jqSha -Label $jqAsset
  Copy-Item $jqDownload $jqExe -Force
}
if (-not (Test-Path $jqExe)) {
  throw "jq.exe not found at $jqExe after jq sync."
}

$shfmtExe = Join-Path $customToolsBinDir "shfmt.exe"
if ($Force -or -not (Test-Path $shfmtExe)) {
  $shfmtTag = if ($shfmtVersion.StartsWith("v")) { $shfmtVersion } else { "v$shfmtVersion" }
  $shfmtVersionClean = $shfmtTag.TrimStart("v")
  $shfmtAsset = "shfmt_v$shfmtVersionClean" + "_windows_amd64.exe"
  $shfmtUrl = "https://github.com/mvdan/sh/releases/download/$shfmtTag/$shfmtAsset"
  $shfmtDownload = Join-Path $tempDir ("shfmt-" + [Guid]::NewGuid().ToString("N") + ".exe")
  Download-File -Url $shfmtUrl -OutFile $shfmtDownload
  $shfmtSha = Get-RequiredSha256 -Versions $versions -Key "SHFMT_SHA256_WINDOWS_AMD64"
  Assert-FileSha256 -Path $shfmtDownload -Expected $shfmtSha -Label $shfmtAsset
  Copy-Item $shfmtDownload $shfmtExe -Force
}
if (-not (Test-Path $shfmtExe)) {
  throw "shfmt.exe not found at $shfmtExe after shfmt sync."
}

$addlicenseExe = Join-Path $customToolsBinDir "addlicense.exe"
if ($Force -or -not (Test-Path $addlicenseExe)) {
  $addlicenseTag = if ($addlicenseVersion.StartsWith("v")) { $addlicenseVersion } else { "v$addlicenseVersion" }
  $addlicenseVersionClean = $addlicenseTag.TrimStart("v")
  $addlicenseAsset =
    if ($targets.Rust -eq "aarch64-pc-windows-msvc") {
      "addlicense_v$addlicenseVersionClean" + "_Windows_arm64.zip"
    } else {
      "addlicense_v$addlicenseVersionClean" + "_Windows_x86_64.zip"
    }
  $addlicenseUrl = "https://github.com/google/addlicense/releases/download/$addlicenseTag/$addlicenseAsset"
  $addlicenseZip = Join-Path $tempDir ("addlicense-" + [Guid]::NewGuid().ToString("N") + ".zip")
  Download-File -Url $addlicenseUrl -OutFile $addlicenseZip
  $addlicenseShaKey =
    if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "ADDLICENSE_SHA256_WINDOWS_ARM64" } else { "ADDLICENSE_SHA256_WINDOWS_X86_64" }
  $addlicenseSha = Get-RequiredSha256 -Versions $versions -Key $addlicenseShaKey
  Assert-FileSha256 -Path $addlicenseZip -Expected $addlicenseSha -Label $addlicenseAsset
  $extractDir = Join-Path $tempDir ("addlicense-extract-" + [Guid]::NewGuid().ToString("N"))
  Ensure-Dir $extractDir
  Expand-Archive -Path $addlicenseZip -DestinationPath $extractDir -Force
  $nestedAddlicenseExe = Get-ChildItem -Path $extractDir -Filter "addlicense.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  if (-not $nestedAddlicenseExe) {
    throw "addlicense.exe was not found in archive $addlicenseAsset"
  }
  Copy-Item $nestedAddlicenseExe.FullName $addlicenseExe -Force
}
if (-not (Test-Path $addlicenseExe)) {
  throw "addlicense.exe not found at $addlicenseExe after addlicense sync."
}

$prekExe = Join-Path $prekDir "prek.exe"
if ($Force -or -not (Test-Path $prekExe)) {
  $prekTag = if ($prekVersion.StartsWith("v")) { $prekVersion } else { "v$prekVersion" }
  $prekAsset = "prek-$($targets.Prek).zip"
  $prekZip = Join-Path $tempDir ("prek-" + [Guid]::NewGuid().ToString("N") + ".zip")
  $prekUrl = "https://github.com/j178/prek/releases/download/$prekTag/$prekAsset"
  Download-File -Url $prekUrl -OutFile $prekZip
  $prekShaKey = "PREK_SHA256_" + $targets.Prek.Replace("-", "_").ToUpperInvariant()
  $prekSha = Get-RequiredSha256 -Versions $versions -Key $prekShaKey
  Assert-FileSha256 -Path $prekZip -Expected $prekSha -Label $prekAsset
  Expand-Archive -Path $prekZip -DestinationPath $prekDir -Force
  $nestedPrekExe = Get-ChildItem -Path $prekDir -Filter "prek.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($nestedPrekExe -and $nestedPrekExe.FullName -ne $prekExe) {
    Copy-Item $nestedPrekExe.FullName $prekExe -Force
  }
}

if (-not (Test-Path $prekExe)) {
  throw "prek.exe not found at $prekExe after prek sync."
}

# ── WinFsp driver (required for AgentFS WinFsp host) ─────────────────────
$winfspVersion = $versions["DIY_WINFSP_VERSION"]
if (-not [string]::IsNullOrWhiteSpace($winfspVersion)) {
  # WinFsp installs to "Program Files (x86)\WinFsp" on x64 and "Program Files\WinFsp" on ARM64.
  $winfspInstalled = $false
  foreach ($candidate in @(
    (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "WinFsp"),
    (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)) "WinFsp")
  )) {
    if (Test-Path (Join-Path $candidate "bin")) {
      $winfspInstalled = $true
      break
    }
  }

  if ($Force -or -not $winfspInstalled) {
    $winfspMsiName = "winfsp-$winfspVersion.msi"
    $winfspMsi = Join-Path $tempDir ("winfsp-" + [Guid]::NewGuid().ToString("N") + ".msi")
    $winfspUrl = "https://github.com/winfsp/winfsp/releases/download/v2.1/$winfspMsiName"
    Download-File -Url $winfspUrl -OutFile $winfspMsi
    $winfspSha = Get-RequiredSha256 -Versions $versions -Key "WINFSP_SHA256_MSI"
    Assert-FileSha256 -Path $winfspMsi -Expected $winfspSha -Label $winfspMsiName
    Write-Host "Installing WinFsp $winfspVersion (requires elevation)..."
    $msiArgs = "/i `"$winfspMsi`" /qn /norestart"
    $proc = Start-Process msiexec -ArgumentList $msiArgs -Wait -PassThru -Verb RunAs
    if ($proc.ExitCode -ne 0) {
      throw "WinFsp MSI installation failed with exit code $($proc.ExitCode)"
    }
    Write-Host "WinFsp $winfspVersion installed."
  }
}

$neovimTarget = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "nvim-win-arm64.zip" } else { "nvim-win64.zip" }
$neovimExe = Get-ChildItem -Path $neovimDir -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
if ($Force -or -not $neovimExe) {
  $neovimTag = if ($neovimVersion.StartsWith("v")) { $neovimVersion } else { "v$neovimVersion" }
  $neovimZip = Join-Path $tempDir ("neovim-" + [Guid]::NewGuid().ToString("N") + ".zip")
  $neovimUrl = "https://github.com/neovim/neovim/releases/download/$neovimTag/$neovimTarget"
  Download-File -Url $neovimUrl -OutFile $neovimZip
  $neovimShaKey = if ($neovimTarget -eq "nvim-win-arm64.zip") { "NEOVIM_SHA256_WIN_ARM64" } else { "NEOVIM_SHA256_WIN64" }
  $neovimSha = Get-RequiredSha256 -Versions $versions -Key $neovimShaKey
  Assert-FileSha256 -Path $neovimZip -Expected $neovimSha -Label $neovimTarget
  Expand-Archive -Path $neovimZip -DestinationPath $neovimDir -Force
  $neovimExe = Get-ChildItem -Path $neovimDir -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
}
if (-not $neovimExe) {
  throw "nvim.exe not found under $neovimDir after Neovim sync."
}

$windowsTerminalArch = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "arm64" } else { "x64" }
$windowsTerminalAsset = "Microsoft.WindowsTerminal_$windowsTerminalVersion" + "_$windowsTerminalArch.zip"
$wtExe = Get-ChildItem -Path $windowsTerminalDir -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
if ($Force -or -not $wtExe) {
  $windowsTerminalTag = if ($windowsTerminalVersion.StartsWith("v")) { $windowsTerminalVersion } else { "v$windowsTerminalVersion" }
  $windowsTerminalZip = Join-Path $tempDir ("windows-terminal-" + [Guid]::NewGuid().ToString("N") + ".zip")
  $windowsTerminalUrl = "https://github.com/microsoft/terminal/releases/download/$windowsTerminalTag/$windowsTerminalAsset"
  Download-File -Url $windowsTerminalUrl -OutFile $windowsTerminalZip
  $wtShaKey = if ($windowsTerminalArch -eq "arm64") { "WINDOWS_TERMINAL_SHA256_ARM64" } else { "WINDOWS_TERMINAL_SHA256_X64" }
  $wtSha = Get-RequiredSha256 -Versions $versions -Key $wtShaKey
  Assert-FileSha256 -Path $windowsTerminalZip -Expected $wtSha -Label $windowsTerminalAsset
  Expand-Archive -Path $windowsTerminalZip -DestinationPath $windowsTerminalDir -Force
  $wtExe = Get-ChildItem -Path $windowsTerminalDir -Filter "wt.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
}
if (-not $wtExe) {
  throw "wt.exe not found under $windowsTerminalDir after Windows Terminal sync."
}
if (-not (Test-Path $cspellCmd)) {
  throw "cspell.cmd not found at $cspellCmd after Node tool sync."
}
if (-not (Test-Path $markdownlintCmd)) {
  throw "markdownlint-cli2.cmd not found at $markdownlintCmd after Node tool sync."
}
if (-not (Test-Path $prettierCmd)) {
  throw "prettier.cmd not found at $prettierCmd after Node tool sync."
}
if ($syncMsvcOk) {
  if (-not (Test-Path $cargoSortExe)) {
    throw "cargo-sort.exe not found at $cargoSortExe after cargo-sort sync."
  }
  if (-not (Test-Path $taploExe)) {
    throw "taplo.exe not found at $taploExe after taplo sync."
  }
  if (-not (Test-Path $nixpkgsFmtRnixExe)) {
    throw "nixpkgs-fmt-rnix.exe not found at $nixpkgsFmtRnixExe after nixfmt sync."
  }
  if (-not (Test-Path $ahStatusLintExe)) {
    throw "ah-status-lint.exe not found at $ahStatusLintExe after ah-status-lint sync."
  }
}

Write-Host "DIY toolchain synced under: $InstallRoot"
Write-Host "Rust: $rustVersion"
Write-Host "Node: $nodeVersion"
Write-Host "Yarn: $yarnVersion"
Write-Host "Python: $pythonVersion"
Write-Host "LLVM/Clang: $llvmVersion"
Write-Host "jq: $jqVersion"
Write-Host "Prek: $prekVersion"
Write-Host "Neovim: $neovimVersion"
Write-Host "Windows Terminal: $windowsTerminalVersion"
Write-Host "MSVC Tools: $msvcToolsVersion"
Write-Host "Windows SDK: $windowsSdkVersion"
Write-Host "Node hooks: cspell=$cspellVersion markdownlint-cli2=$markdownlintCli2Version prettier=$prettierVersion"
Write-Host "Rust hooks: cargo-sort=$cargoSortVersion taplo-cli=$taploCliVersion nixpkgs-fmt-rnix=$nixpkgsFmtRnixVersion"
Write-Host "Standalone hooks: shfmt=$shfmtVersion addlicense=$addlicenseVersion"
if (-not [string]::IsNullOrWhiteSpace($winfspVersion)) {
  Write-Host "WinFsp: $winfspVersion"
}
