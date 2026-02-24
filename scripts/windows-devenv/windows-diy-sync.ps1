param(
  [string]$InstallRoot,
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

function Get-HostArchTarget {
  $systemType = (Get-CimInstance Win32_ComputerSystem).SystemType.ToLower()
  switch -Regex ($systemType) {
    "arm64" { return @{ Rust = "aarch64-pc-windows-msvc"; Node = "win-arm64"; Uv = "aarch64-pc-windows-msvc"; UvPythonPrimary = "windows-aarch64-none"; UvPythonFallback = "windows-x86_64-none"; Llvm = "aarch64-pc-windows-msvc"; Prek = "aarch64-pc-windows-msvc" } }
    "x64|x86_64" { return @{ Rust = "x86_64-pc-windows-msvc"; Node = "win-x64"; Uv = "x86_64-pc-windows-msvc"; UvPythonPrimary = "windows-x86_64-none"; UvPythonFallback = ""; Llvm = "x86_64-pc-windows-msvc"; Prek = "x86_64-pc-windows-msvc" } }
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

function Get-LatestDirectoryName {
  param([string]$Path)
  $dir = Get-ChildItem -Path $Path -Directory -ErrorAction SilentlyContinue |
    Sort-Object Name -Descending |
    Select-Object -First 1
  if (-not $dir) { return $null }
  return $dir.Name
}

function Ensure-VsBuildToolsInstalled {
  param([string]$TargetArch)
  $vswherePath = Get-VswherePath
  $requiresComponents = @("Microsoft.VisualStudio.Workload.VCTools", "Microsoft.VisualStudio.Component.Windows11SDK.26100")
  if ($TargetArch -eq "arm64") {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  } else {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
  }

  $hasRequiredInstall = $false
  if ($vswherePath) {
    $installPath = & $vswherePath -latest -products * -requires @($requiresComponents) -property installationPath
    if ($installPath) {
      $hasRequiredInstall = $true
    }
  }
  if ($hasRequiredInstall) {
    return $vswherePath
  }

  $winget = Get-Command "winget.exe" -ErrorAction SilentlyContinue
  if (-not $winget) {
    throw "Missing Visual Studio Build Tools and winget.exe is unavailable to install them automatically."
  }

  Write-Host "Visual Studio Build Tools not detected. Installing via winget..."
  $overrideArgs = @(
    "--wait",
    "--quiet",
    "--norestart",
    "--add Microsoft.VisualStudio.Workload.VCTools",
    "--add Microsoft.VisualStudio.Component.Windows11SDK.26100"
  )
  if ($TargetArch -eq "arm64") {
    $overrideArgs += "--add Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  } else {
    $overrideArgs += "--add Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
  }

  $overrideJoined = ($overrideArgs -join " ")
  & $winget.Source install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget --accept-source-agreements --accept-package-agreements --override $overrideJoined
  if ($LASTEXITCODE -ne 0) {
    throw "Automatic installation of Visual Studio Build Tools failed (exit $LASTEXITCODE)."
  }

  $vswherePath = Get-VswherePath
  if (-not $vswherePath) {
    throw "Visual Studio Build Tools installation completed, but vswhere.exe was not found."
  }
  return $vswherePath
}

function Ensure-MsvcSdkEnvironment {
  param(
    [string]$RustTarget,
    [string]$LlvmBinDir
  )

  $targetArch = Get-WindowsArchFromRustTarget -RustTarget $RustTarget
  $hostArch = $targetArch
  $vswherePath = Ensure-VsBuildToolsInstalled -TargetArch $targetArch
  $requiresComponents = @("Microsoft.VisualStudio.Workload.VCTools", "Microsoft.VisualStudio.Component.Windows11SDK.26100")
  if ($targetArch -eq "arm64") {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  } else {
    $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
  }
  $vsInstallPath = & $vswherePath -latest -products * -requires @($requiresComponents) -property installationPath
  if (-not $vsInstallPath) {
    throw "Visual Studio Build Tools installation is missing required VC/SDK components."
  }

  $vctoolsVersionFile = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
  $vctoolsVersion = ""
  if (Test-Path $vctoolsVersionFile) {
    $vctoolsVersion = (Get-Content $vctoolsVersionFile | Select-Object -First 1).Trim()
  }
  if ([string]::IsNullOrWhiteSpace($vctoolsVersion)) {
    $vctoolsVersion = Get-LatestDirectoryName -Path (Join-Path $vsInstallPath "VC\Tools\MSVC")
  }
  if ([string]::IsNullOrWhiteSpace($vctoolsVersion)) {
    throw "Could not resolve VC tools version under $vsInstallPath."
  }

  $vcRoot = Join-Path $vsInstallPath "VC\Tools\MSVC\$vctoolsVersion"
  $vcBin = Join-Path $vcRoot "bin\Host$hostArch\$targetArch"
  $vcInclude = Join-Path $vcRoot "include"
  $vcLib = Join-Path $vcRoot "lib\$targetArch"
  if (-not (Test-Path (Join-Path $vcBin "link.exe"))) {
    throw "MSVC linker not found at $vcBin\link.exe."
  }

  $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
  $sdkIncludeRoot = Join-Path $sdkRoot "Include"
  $sdkLibRoot = Join-Path $sdkRoot "Lib"
  $sdkVersion = Get-LatestDirectoryName -Path $sdkIncludeRoot
  if ([string]::IsNullOrWhiteSpace($sdkVersion)) {
    throw "Windows SDK include directory not found under $sdkIncludeRoot."
  }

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
$nodeVersion = $versions["DIY_NODE_VERSION"]
$yarnVersion = $versions["DIY_YARN_VERSION"]
$pythonVersion = $versions["PYTHON_VERSION"]
$uvVersion = $versions["UV_VERSION"]
$llvmVersion = $versions["DIY_LLVM_VERSION"]
$jqVersion = $versions["DIY_JQ_VERSION"]
$prekVersion = $versions["PREK_VERSION"]
$neovimVersion = $versions["DIY_NEOVIM_VERSION"]
$windowsTerminalVersion = $versions["DIY_WINDOWS_TERMINAL_VERSION"]
$cargoSortVersion = $versions["DIY_CARGO_SORT_VERSION"]
$taploCliVersion = $versions["DIY_TAPLO_CLI_VERSION"]
$nixpkgsFmtRnixVersion = $versions["DIY_NIXPKGS_FMT_RNIX_VERSION"]
$shfmtVersion = $versions["DIY_SHFMT_VERSION"]
$addlicenseVersion = $versions["DIY_ADDLICENSE_VERSION"]
$cspellVersion = $versions["DIY_CSPELL_VERSION"]
$markdownlintCli2Version = $versions["DIY_MARKDOWNLINT_CLI2_VERSION"]
$prettierVersion = $versions["DIY_PRETTIER_VERSION"]

$targets = Get-HostArchTarget
$nodeDir = Join-Path $InstallRoot "node\$nodeVersion"
$rustupHome = Join-Path $InstallRoot "rustup"
$cargoHome = Join-Path $InstallRoot "cargo"
$pythonRoot = Join-Path $InstallRoot "python"
$uvDir = Join-Path $InstallRoot "uv\$uvVersion"
$llvmDir = Join-Path $InstallRoot "llvm\$llvmVersion"
$jqDir = Join-Path $InstallRoot "jq\$jqVersion"
$prekDir = Join-Path $InstallRoot "prek\$prekVersion"
$neovimDir = Join-Path $InstallRoot "neovim\$neovimVersion"
$windowsTerminalDir = Join-Path $InstallRoot "windows-terminal\$windowsTerminalVersion"
$corepackHome = Join-Path $InstallRoot "corepack"
$nodeToolsDir = Join-Path $InstallRoot "node-tools"
$customToolsBinDir = Join-Path $InstallRoot "bin"
$tempDir = Join-Path $InstallRoot "tmp"

Ensure-Dir $nodeDir
Ensure-Dir $rustupHome
Ensure-Dir $cargoHome
Ensure-Dir $pythonRoot
Ensure-Dir $uvDir
Ensure-Dir $llvmDir
Ensure-Dir $jqDir
Ensure-Dir $prekDir
Ensure-Dir $neovimDir
Ensure-Dir $windowsTerminalDir
Ensure-Dir $corepackHome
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
$cspellCmd = Join-Path $nodeToolsDir "cspell.cmd"
$markdownlintCmd = Join-Path $nodeToolsDir "markdownlint-cli2.cmd"
$prettierCmd = Join-Path $nodeToolsDir "prettier.cmd"
if ($Force -or -not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd)) {
  & $npmCmd install --global --prefix $nodeToolsDir "cspell@$cspellVersion" "markdownlint-cli2@$markdownlintCli2Version" "prettier@$prettierVersion"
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
  $rustupUrl = "https://static.rust-lang.org/rustup/dist/$($targets.Rust)/rustup-init.exe"
  Download-File -Url $rustupUrl -OutFile $rustupInit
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
  Expand-Archive -Path $uvZip -DestinationPath $uvDir -Force
}

$pythonExePrimary = Join-Path $pythonRoot "cpython-$pythonVersion-$($targets.UvPythonPrimary)\python.exe"
$pythonExeFallback = $null
if ($targets.UvPythonFallback) {
  $pythonExeFallback = Join-Path $pythonRoot "cpython-$pythonVersion-$($targets.UvPythonFallback)\python.exe"
}
$needsPython = $Force -or (-not (Test-Path $pythonExePrimary) -and (-not $pythonExeFallback -or -not (Test-Path $pythonExeFallback)))
if ($needsPython) {
  & $uvExe python install "cpython-$pythonVersion-$($targets.UvPythonPrimary)" --install-dir $pythonRoot
  $primaryOk = ($LASTEXITCODE -eq 0) -and (Test-Path $pythonExePrimary)

  if (-not $primaryOk) {
    if (-not $targets.UvPythonFallback) {
      throw "Failed to install Python runtime cpython-$pythonVersion-$($targets.UvPythonPrimary)"
    }

    Write-Host "Primary Python runtime unavailable, falling back to $($targets.UvPythonFallback)"
    & $uvExe python install "cpython-$pythonVersion-$($targets.UvPythonFallback)" --install-dir $pythonRoot
    $fallbackOk = ($LASTEXITCODE -eq 0) -and (Test-Path $pythonExeFallback)
    if (-not $fallbackOk) {
      throw "Failed to install Python runtime fallback cpython-$pythonVersion-$($targets.UvPythonFallback)"
    }
  }
}

$llvmPackage = "clang+llvm-$llvmVersion-$($targets.Llvm)"
$llvmExe = Join-Path $llvmDir "$llvmPackage\bin\clang.exe"
if ($Force -or -not (Test-Path $llvmExe)) {
  $llvmArchive = Join-Path $tempDir ("llvm-" + [Guid]::NewGuid().ToString("N") + ".tar.xz")
  $llvmUrl = "https://github.com/llvm/llvm-project/releases/download/llvmorg-$llvmVersion/$llvmPackage.tar.xz"
  Download-File -Url $llvmUrl -OutFile $llvmArchive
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
Ensure-MsvcSdkEnvironment -RustTarget $targets.Rust -LlvmBinDir $llvmBinDir
$rustLinkerEnv = "CARGO_TARGET_{0}_LINKER" -f (($targets.Rust -replace "-", "_").ToUpperInvariant())
Set-Item -Path ("Env:" + $rustLinkerEnv) -Value "lld-link.exe"

$cargoExe = Join-Path $cargoHome "bin\cargo.exe"
if (-not (Test-Path $cargoExe)) {
  throw "cargo.exe not found at $cargoExe after Rust sync."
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
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$ahStatusLintDir = Join-Path $repoRoot "crates\ah-status-lint"
$ahStatusLintExe = Join-Path $cargoHome "bin\ah-status-lint.exe"
if ($Force -or -not (Test-Path $ahStatusLintExe)) {
  & $cargoExe install --locked --path $ahStatusLintDir --bin ah-status-lint
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to install ah-status-lint from $ahStatusLintDir"
  }
}

$jqExe = Join-Path $jqDir "jq.exe"
if ($Force -or -not (Test-Path $jqExe)) {
  $jqTag = if ($jqVersion.StartsWith("jq-")) { $jqVersion } else { "jq-$jqVersion" }
  $jqAsset = "jq-win64.exe"
  $jqUrl = "https://github.com/jqlang/jq/releases/download/$jqTag/$jqAsset"
  $jqDownload = Join-Path $tempDir ("jq-" + [Guid]::NewGuid().ToString("N") + ".exe")
  Download-File -Url $jqUrl -OutFile $jqDownload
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
  Expand-Archive -Path $prekZip -DestinationPath $prekDir -Force
  $nestedPrekExe = Get-ChildItem -Path $prekDir -Filter "prek.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($nestedPrekExe -and $nestedPrekExe.FullName -ne $prekExe) {
    Copy-Item $nestedPrekExe.FullName $prekExe -Force
  }
}

if (-not (Test-Path $prekExe)) {
  throw "prek.exe not found at $prekExe after prek sync."
}

$neovimTarget = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "nvim-win-arm64.zip" } else { "nvim-win64.zip" }
$neovimExe = Get-ChildItem -Path $neovimDir -Filter "nvim.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
if ($Force -or -not $neovimExe) {
  $neovimTag = if ($neovimVersion.StartsWith("v")) { $neovimVersion } else { "v$neovimVersion" }
  $neovimZip = Join-Path $tempDir ("neovim-" + [Guid]::NewGuid().ToString("N") + ".zip")
  $neovimUrl = "https://github.com/neovim/neovim/releases/download/$neovimTag/$neovimTarget"
  Download-File -Url $neovimUrl -OutFile $neovimZip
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
Write-Host "Node hooks: cspell=$cspellVersion markdownlint-cli2=$markdownlintCli2Version prettier=$prettierVersion"
Write-Host "Rust hooks: cargo-sort=$cargoSortVersion taplo-cli=$taploCliVersion nixpkgs-fmt-rnix=$nixpkgsFmtRnixVersion"
Write-Host "Standalone hooks: shfmt=$shfmtVersion addlicense=$addlicenseVersion"
