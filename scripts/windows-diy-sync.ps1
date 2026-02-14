param(
  [string]$InstallRoot = (Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")).Path ".tools\windows-diy"),
  [switch]$Force
)

$ErrorActionPreference = "Stop"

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
Ensure-Dir $tempDir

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
  & $corepackCmd enable
  if ($LASTEXITCODE -ne 0) {
    throw "corepack enable failed with exit code $LASTEXITCODE"
  }
  & $corepackCmd prepare "yarn@$yarnVersion" --activate
  if ($LASTEXITCODE -ne 0) {
    throw "corepack prepare yarn@$yarnVersion failed with exit code $LASTEXITCODE"
  }
}
if (-not (Test-Path $yarnCmd)) {
  throw "yarn.cmd not found at $yarnCmd after Corepack sync."
}

$rustcExe = Join-Path $cargoHome "bin\rustc.exe"
$needsRust = $Force
if (-not $needsRust) {
  if (-not (Test-Path $rustcExe)) {
    $needsRust = $true
  } else {
    $currentRust = (& $rustcExe --version) 2>$null
    $needsRust = $currentRust -notmatch [regex]::Escape("rustc $rustVersion")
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
  try {
    & $uvExe python install "cpython-$pythonVersion-$($targets.UvPythonPrimary)" --install-dir $pythonRoot
  } catch {
    if (-not $targets.UvPythonFallback) {
      throw
    }
    Write-Host "Primary Python runtime unavailable, falling back to $($targets.UvPythonFallback)"
    & $uvExe python install "cpython-$pythonVersion-$($targets.UvPythonFallback)" --install-dir $pythonRoot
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
