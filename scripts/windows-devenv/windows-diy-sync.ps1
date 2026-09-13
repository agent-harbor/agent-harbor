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
    [string[]]$Url,
    [string]$OutFile,
    [int]$PerUrlAttempts = 3
  )
  # Try each candidate URL (mirror), with exponential-backoff retries per URL.
  #
  # Why a mirror LIST and not just retries: the MSYS2 packages (tmux/libevent/
  # ncurses) come from mirror.msys2.org, a load balancer that 302-redirects to a
  # *random* community mirror. From CI we saw a deterministic 403 Forbidden - the
  # runner kept getting redirected to a mirror that refuses its egress, so retrying
  # the same URL can't help (the same URL returns 206 from other networks). Passing
  # several *specific* mirrors lets us fall through to a healthy one. Single-URL
  # callers (GitHub releases, etc.) still work - a lone string coerces to a 1-element
  # array. A browser User-Agent avoids mirrors that block scripted UAs.
  # -MaximumRetryCount/-RetryIntervalSec are PowerShell 6+ only, so retry manually
  # to stay compatible with Windows PowerShell 5.1.
  $browserUa = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36"
  $lastError = $null
  foreach ($candidate in $Url) {
    for ($attempt = 1; $attempt -le $PerUrlAttempts; $attempt++) {
      try {
        Write-Host "Downloading $candidate (attempt $attempt/$PerUrlAttempts)"
        Invoke-WebRequest -Uri $candidate -OutFile $OutFile -UseBasicParsing -TimeoutSec 180 -UserAgent $browserUa
        return
      }
      catch {
        $lastError = $_.Exception.Message
        Write-Warning "Download failed [$candidate] (attempt $attempt/$PerUrlAttempts): $lastError"
        if ($attempt -lt $PerUrlAttempts) {
          Start-Sleep -Seconds ([Math]::Min(15, [Math]::Pow(2, $attempt)))
        }
      }
    }
    if ($Url.Count -gt 1) { Write-Warning "Mirror exhausted: $candidate - trying next mirror." }
  }
  throw "Failed to download $OutFile after trying $($Url.Count) URL(s): $($Url -join ', '). Last error: $lastError"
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
  $actual = Get-FileSha256Hex -Path $Path
  if ($actual -ne $Expected.ToLower()) {
    throw "SHA256 mismatch for $Label. Expected $Expected, got $actual."
  }
}

function Get-FileSha256Hex {
  param([string]$Path)
  $getFileHash = Get-Command Get-FileHash -ErrorAction SilentlyContinue
  if ($getFileHash) {
    try {
      return (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLower()
    } catch {
      Write-Host "Get-FileHash failed for $Path, falling back to .NET SHA256: $_"
    }
  }

  $stream = [System.IO.File]::OpenRead($Path)
  try {
    $sha256 = [System.Security.Cryptography.SHA256]::Create()
    try {
      return ([System.BitConverter]::ToString($sha256.ComputeHash($stream)) -replace "-", "").ToLowerInvariant()
    } finally {
      $sha256.Dispose()
    }
  } finally {
    $stream.Dispose()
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

  $fallbackPath = $null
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
    $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
    $sdkIncludeRoot = Join-Path $sdkRoot "Include"
    $sdkLibRoot = Join-Path $sdkRoot "Lib"
    $sdkIncludeDir = Join-Path $sdkIncludeRoot $WindowsSdkVersion
    $sdkLibDir = Join-Path $sdkLibRoot $WindowsSdkVersion
    if (-not ((Test-Path $sdkIncludeDir) -and (Test-Path $sdkLibDir))) {
      continue
    }
    # Prefer the exact pinned MSVC toolset for reproducibility.
    if ($vctoolsVersion -eq $MsvcToolsVersion) {
      return $vsInstallPath
    }
    # Otherwise remember this install as a fallback: GitHub-hosted windows-latest
    # periodically bumps its bundled MSVC toolset (e.g. 14.44 -> 14.51), so a hard
    # pin breaks CI on every image refresh. We pin the Windows SDK (checked above)
    # and accept whatever MSVC toolset the SDK-matching install ships.
    if (-not $fallbackPath) {
      $fallbackPath = $vsInstallPath
    }
  }
  if ($fallbackPath) {
    Write-Warning "Pinned MSVC tools $MsvcToolsVersion not installed; using the MSVC toolset available under $fallbackPath."
    return $fallbackPath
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

  # Use the toolset version actually installed under this VS (the pinned version
  # may be absent on a GitHub-hosted runner whose image has moved on; Resolve-
  # VsInstallPath already fell back to it).
  $vctoolsDefault = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
  $effectiveMsvcVersion = if (Test-Path $vctoolsDefault) {
    (Get-Content $vctoolsDefault | Select-Object -First 1).Trim()
  } else {
    $MsvcToolsVersion
  }
  $vcRoot = Join-Path $vsInstallPath "VC\Tools\MSVC\$effectiveMsvcVersion"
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

# Download and extract the WinLibs MinGW-w64 zip (gcc + g++ + binutils +
# MinGW-w64 runtime) into $InstallDir. Idempotent: a second call with
# gcc.exe already present is a no-op. Used by two call sites:
#   1) The dendrite (Matrix-Channel fixture) build, which uses gcc to
#      compile CGO sources.
#   2) The bench-nim install block, which additionally drops PATH shims
#      for gcc/g++/ld/ar/mingw32-make so the Nim csources build.bat can
#      find them by bare name.
# Returns the path to gcc.exe so callers can derive the bin dir.
function Ensure-MinGwGcc {
  param(
    [hashtable]$Versions,
    [string]$InstallDir,
    [string]$Version,
    [string]$TempDir,
    [switch]$Force
  )
  $zipName = "winlibs-x86_64-posix-seh-gcc-$Version.zip"
  # Map WinLibs version tag (e.g. "16.1.0posix-14.0.0-ucrt-r2") to the GCC
  # major.minor.patch prefix used in the asset filename. WinLibs filename
  # pattern uses "r<N>" not "ucrt-r<N>", so strip the prefix.
  if ($Version -match "^([0-9]+\.[0-9]+\.[0-9]+)posix-([0-9]+\.[0-9]+\.[0-9]+)-(ucrt-r[0-9]+)$") {
    $gccVer = $matches[1]
    $mingwVer = $matches[2]
    $relSuffix = $matches[3]
    $zipName = "winlibs-x86_64-posix-seh-gcc-$gccVer-mingw-w64ucrt-$mingwVer-" + ($relSuffix -replace "^ucrt-","") + ".zip"
  }
  $url = "https://github.com/brechtsanders/winlibs_mingw/releases/download/$Version/$zipName"
  $gccExe = Join-Path $InstallDir "mingw64\bin\gcc.exe"
  if ($Force -or -not (Test-Path $gccExe)) {
    Ensure-Dir $InstallDir
    Ensure-Dir $TempDir
    $archive = Join-Path $TempDir ("mingw-" + [Guid]::NewGuid().ToString("N") + ".zip")
    Download-File -Url $url -OutFile $archive
    $sha = Get-RequiredSha256 -Versions $Versions -Key "MINGW_GCC_SHA256_X86_64"
    Assert-FileSha256 -Path $archive -Expected $sha -Label $zipName
    Expand-Archive -Path $archive -DestinationPath $InstallDir -Force
  }
  if (-not (Test-Path $gccExe)) {
    throw "gcc.exe not found at $gccExe after MinGW sync."
  }
  return $gccExe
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
$tmuxVersion = $versions["DIY_TMUX_VERSION"]
$tmuxLibeventVersion = $versions["DIY_TMUX_LIBEVENT_VERSION"]
$tmuxNcursesVersion = $versions["DIY_TMUX_NCURSES_VERSION"]
$wixVersion = $versions["DIY_WIX_VERSION"]
$piperVersion = $versions["DIY_PIPER_VERSION"]
$msvcToolsVersion = $versions["WINDOWS_VCTOOLS_VERSION"]
$windowsSdkVersion = $versions["WINDOWS_SDK_VERSION"]
$cargoSortVersion = $versions["DIY_CARGO_SORT_VERSION"]
$taploCliVersion = $versions["DIY_TAPLO_CLI_VERSION"]
$nixpkgsFmtRnixVersion = $versions["DIY_NIXPKGS_FMT_RNIX_VERSION"]
$shfmtVersion = $versions["DIY_SHFMT_VERSION"]
$addlicenseVersion = $versions["DIY_ADDLICENSE_VERSION"]
$mailpitVersion = $versions["DIY_MAILPIT_VERSION"]
$ergoVersion = $versions["DIY_ERGO_VERSION"]
$postgresqlVersion = $versions["DIY_POSTGRESQL_VERSION"]
$goVersion = $versions["DIY_GO_VERSION"]
$dendriteVersion = $versions["DIY_DENDRITE_VERSION"]
$cspellVersion = $versions["DIY_CSPELL_VERSION"]
$markdownlintCli2Version = $versions["DIY_MARKDOWNLINT_CLI2_VERSION"]
$prettierVersion = $versions["DIY_PRETTIER_VERSION"]
$justVersion = $versions["JUST_VERSION"]
$nextestVersion = $versions["CARGO_NEXTEST_VERSION"]
$opencodeVersion = $versions["DIY_OPENCODE_VERSION"]
$codexVersion = $versions["DIY_CODEX_VERSION"]
$codexAcpVersion = $versions["DIY_CODEX_ACP_VERSION"]
$claudeCodeVersion = $versions["DIY_CLAUDE_CODE_VERSION"]
$claudeCodeAcpVersion = $versions["DIY_CLAUDE_CODE_ACP_VERSION"]
# M2 (Multi-Version Agent Compatibility) — parse the plural version LISTS.
# DIY_CODEX_VERSIONS / DIY_CLAUDE_CODE_VERSIONS enumerate the rolling
# two-month superset of installed versions; the singular DIY_*_VERSION
# above stays the "default shim" that PATH resolves for interactive use.
# The plural list drives the multi-install loop below. It MUST always
# contain the singular pin — if it doesn't, we prepend it defensively so
# the singular install/shim path stays populated even on a stale env file.
function Get-VersionList {
  param(
    [hashtable]$Versions,
    [string]$Key,
    [string]$SingularValue
  )
  $result = @()
  if ($Versions.ContainsKey($Key) -and -not [string]::IsNullOrWhiteSpace($Versions[$Key])) {
    $result = @($Versions[$Key].Split(",") | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne "" })
  }
  if (-not [string]::IsNullOrWhiteSpace($SingularValue) -and ($result -notcontains $SingularValue)) {
    $result = @($SingularValue) + $result
  }
  return $result
}
$codexVersions = Get-VersionList -Versions $versions -Key "DIY_CODEX_VERSIONS" -SingularValue $codexVersion
$claudeCodeVersions = Get-VersionList -Versions $versions -Key "DIY_CLAUDE_CODE_VERSIONS" -SingularValue $claudeCodeVersion
$gooseVersion = $versions["DIY_GOOSE_VERSION"]
$gooseVersions = Get-VersionList -Versions $versions -Key "DIY_GOOSE_VERSIONS" -SingularValue $gooseVersion
$opencodeVersions = Get-VersionList -Versions $versions -Key "DIY_OPENCODE_VERSIONS" -SingularValue $opencodeVersion
# npm-distributed agents (M2x). Each rolling version is `npm install`ed into
# its own worktree-local prefix so multi-version tests can point at explicit
# paths without polluting a global node_modules.
$geminiVersion = $versions["DIY_GEMINI_VERSION"]
$geminiVersions = Get-VersionList -Versions $versions -Key "DIY_GEMINI_VERSIONS" -SingularValue $geminiVersion
$qwenVersion = $versions["DIY_QWEN_VERSION"]
$qwenVersions = Get-VersionList -Versions $versions -Key "DIY_QWEN_VERSIONS" -SingularValue $qwenVersion
$copilotVersion = $versions["DIY_COPILOT_VERSION"]
$copilotVersions = Get-VersionList -Versions $versions -Key "DIY_COPILOT_VERSIONS" -SingularValue $copilotVersion
$ampVersion = $versions["DIY_AMP_VERSION"]
$ampVersions = Get-VersionList -Versions $versions -Key "DIY_AMP_VERSIONS" -SingularValue $ampVersion
# Built-in compilation benchmarks: MinGW gcc (Nim csources), Ninja
# (LLVM subset / Chromium autoninja), depot_tools (Chromium). These are
# only required by `just bench-nim`, `bench-llvm-subset`, `bench-chromium`;
# omitting the pins gracefully skips the install step so contributors who
# don't run the bench suite don't pay for the (large) GCC download.
$mingwGccVersion = $versions["DIY_MINGW_GCC_VERSION"]
$ninjaVersion = $versions["DIY_NINJA_VERSION"]
$depotToolsCommit = $versions["DIY_DEPOT_TOOLS_COMMIT"]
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
# tmux: a single cache entry keyed by all three MSYS2 package versions so a
# bump to any of tmux / libevent / ncurses produces a distinct, content-stable
# install directory.
$tmuxDir = Join-Path $InstallRoot "tmux\$tmuxVersion-libevent$tmuxLibeventVersion-ncurses$tmuxNcursesVersion"
# WiX toolset: content-addressable cache keyed by the electron-builder-binaries
# packaging version so a bump produces a distinct install directory.
$wixDir = Join-Path $InstallRoot "wix\$wixVersion"
# Piper TTS Windows runtime: content-addressable cache keyed by the upstream
# release tag.
$piperDir = if (-not [string]::IsNullOrWhiteSpace($piperVersion)) { Join-Path $InstallRoot "piper\$piperVersion" } else { $null }
# PostgreSQL: content-addressable cache keyed by the EnterpriseDB asset id
# ("<postgres-version>-<edb-build>"). The zip carries its own top-level
# `pgsql\` directory, which we keep verbatim.
$postgresqlDir = if (-not [string]::IsNullOrWhiteSpace($postgresqlVersion)) { Join-Path $InstallRoot "postgresql\$postgresqlVersion" } else { $null }
$corepackHome = Join-Path $InstallRoot "corepack"
$nodeToolsDir = Join-Path $worktreeEnvDir "node-tools"
$nodeToolsSourceDir = Join-Path $PSScriptRoot "node-tools"
$customToolsBinDir = Join-Path $InstallRoot "bin"
$tempDir = Join-Path $InstallRoot "tmp"

# AI coding-agent CLIs (mirror the Nix dev-shell's aiCodingAgents).
# Each agent is pinned and installed under $InstallRoot/<tool>/<version>/,
# then exposed via `.cmd` shims under $InstallRoot/bin so they show up on PATH.
$mingwGccDir = if (-not [string]::IsNullOrWhiteSpace($mingwGccVersion)) { Join-Path $InstallRoot "mingw-gcc\$mingwGccVersion" } else { $null }
$ninjaDir = if (-not [string]::IsNullOrWhiteSpace($ninjaVersion)) { Join-Path $InstallRoot "ninja\$ninjaVersion" } else { $null }
$depotToolsDir = if (-not [string]::IsNullOrWhiteSpace($depotToolsCommit)) { Join-Path $InstallRoot "depot_tools" } else { $null }

$opencodeDir = if (-not [string]::IsNullOrWhiteSpace($opencodeVersion)) { Join-Path $InstallRoot "opencode\$opencodeVersion" } else { $null }
$codexDir = if (-not [string]::IsNullOrWhiteSpace($codexVersion)) { Join-Path $InstallRoot "codex\$codexVersion" } else { $null }
$codexAcpDir = if (-not [string]::IsNullOrWhiteSpace($codexAcpVersion)) { Join-Path $InstallRoot "codex-acp\$codexAcpVersion" } else { $null }
$claudeCodeDir = if (-not [string]::IsNullOrWhiteSpace($claudeCodeVersion)) { Join-Path $InstallRoot "claude-code\$claudeCodeVersion" } else { $null }
$claudeCodeAcpDir = if (-not [string]::IsNullOrWhiteSpace($claudeCodeAcpVersion)) { Join-Path $InstallRoot "claude-code-acp\$claudeCodeAcpVersion" } else { $null }
$gooseDir = if (-not [string]::IsNullOrWhiteSpace($gooseVersion)) { Join-Path $InstallRoot "goose\$gooseVersion" } else { $null }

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
Ensure-Dir $tmuxDir
Ensure-Dir $wixDir
if ($piperDir) { Ensure-Dir $piperDir }
if ($postgresqlDir) { Ensure-Dir $postgresqlDir }
Ensure-Dir $corepackHome
Ensure-Dir $worktreeEnvDir
Ensure-Dir $nodeToolsDir
Ensure-Dir $customToolsBinDir
Ensure-Dir $tempDir
if ($mingwGccDir) { Ensure-Dir $mingwGccDir }
if ($ninjaDir) { Ensure-Dir $ninjaDir }
# depot_tools is a self-managing git checkout; the parent dir is enough,
# the inner .git layout is materialised by `git clone` below.
if ($depotToolsDir) { Ensure-Dir (Split-Path -Parent $depotToolsDir) }

if ($opencodeDir) { Ensure-Dir $opencodeDir }
if ($codexDir) { Ensure-Dir $codexDir }
if ($codexAcpDir) { Ensure-Dir $codexAcpDir }
if ($claudeCodeDir) { Ensure-Dir $claudeCodeDir }
if ($claudeCodeAcpDir) { Ensure-Dir $claudeCodeAcpDir }
if ($gooseDir) { Ensure-Dir $gooseDir }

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

# rustup-init runs with `--profile minimal`, which omits rustfmt and clippy.
# Several workspace tests shell out to `cargo fmt` (e.g. the Codex session
# agreement tests format seeded workspaces) and `just lint-rust` runs
# `cargo clippy`, so both components must be present in the DIY toolchain.
$installedComponents = & $rustupExe component list --installed --toolchain $rustVersion 2>$null
foreach ($component in @("rustfmt", "clippy")) {
  $present = $false
  if ($LASTEXITCODE -eq 0) {
    foreach ($line in $installedComponents) {
      if ($line -like "$component*") {
        $present = $true
        break
      }
    }
  }
  if (-not $present) {
    & $rustupExe component add $component --toolchain $rustVersion
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to add Rust component $component for toolchain $rustVersion"
    }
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

# The CPython Windows build only ships `python.exe`, but unix-authored code
# and test scenarios routinely invoke `python3` (e.g. the file-edit / mode-
# change matrix scenarios run `python3 -c ...` to verify agent edits). With
# no `python3.exe` on PATH, Windows' App Execution Alias intercepts `python3`
# and prints "Python was not found ... Microsoft Store" with exit code 49.
# Provide a real `python3.exe` next to `python.exe` so the name resolves to
# the DIY interpreter on every platform.
$pythonExeDir = Split-Path -Parent $pythonExePrimary
$python3Exe = Join-Path $pythonExeDir "python3.exe"
if ($Force -or -not (Test-Path $python3Exe)) {
  Copy-Item -Path $pythonExePrimary -Destination $python3Exe -Force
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

# `python -m venv` only produces `python.exe`, but hooks and scripts invoke
# `python3` (the POSIX spelling). Without this alias `python3` skips the venv
# entirely and resolves to the primary interpreter, which has NONE of the
# packages pinned in requirements.lock — that is exactly how the
# `verify-rust-gates-locked` hook ended up failing with
# `ModuleNotFoundError: No module named 'yaml'` while the venv had PyYAML
# installed all along. Mirrors the `$python3Exe` copy made for the primary
# interpreter above.
$pythonToolsPython3 = Join-Path $pythonToolsVenv "Scripts\\python3.exe"
if ($Force -or -not (Test-Path $pythonToolsPython3)) {
  Copy-Item -Path $pythonToolsPython -Destination $pythonToolsPython3 -Force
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
  # The milestone-file linter is folded into the `ah` CLI (`ah lint`); the
  # pre-commit hook runs it via `cargo run -p ah-cli`, so there is no separate
  # linter binary to install here.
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

# -- Mailpit (Email-Channel test fixture) ---------------------------------
# Single Go binary used by `crates/ah-rest-server/tests/email_m{1,2,3}.rs`.
# The fixture (`tests/email_fixtures/mod.rs:75`) spawns it and panics with
# an install hint if missing - mirrors `nix/devshell.nix` `pkgs.mailpit`.
$mailpitDir = Join-Path $installRoot "mailpit/$mailpitVersion"
Ensure-Dir $mailpitDir
$mailpitExe = Join-Path $mailpitDir "mailpit.exe"
if ($Force -or -not (Test-Path $mailpitExe)) {
  $mailpitArch =
    if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "arm64" } else { "amd64" }
  $mailpitAsset = "mailpit-windows-$mailpitArch.zip"
  $mailpitUrl = "https://github.com/axllent/mailpit/releases/download/v$mailpitVersion/$mailpitAsset"
  $mailpitZip = Join-Path $tempDir ("mailpit-" + [Guid]::NewGuid().ToString("N") + ".zip")
  Download-File -Url $mailpitUrl -OutFile $mailpitZip
  $mailpitShaKey =
    if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "MAILPIT_SHA256_WINDOWS_ARM64" } else { "MAILPIT_SHA256_WINDOWS_X86_64" }
  $mailpitSha = Get-RequiredSha256 -Versions $versions -Key $mailpitShaKey
  Assert-FileSha256 -Path $mailpitZip -Expected $mailpitSha -Label $mailpitAsset
  $mailpitExtractDir = Join-Path $tempDir ("mailpit-extract-" + [Guid]::NewGuid().ToString("N"))
  Ensure-Dir $mailpitExtractDir
  Expand-Archive -Path $mailpitZip -DestinationPath $mailpitExtractDir -Force
  $nestedMailpitExe = Get-ChildItem -Path $mailpitExtractDir -Filter "mailpit.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  if (-not $nestedMailpitExe) {
    throw "mailpit.exe was not found in archive $mailpitAsset"
  }
  Copy-Item $nestedMailpitExe.FullName $mailpitExe -Force
}
if (-not (Test-Path $mailpitExe)) {
  throw "mailpit.exe not found at $mailpitExe after mailpit sync."
}

# -- Ergo (IRC-Channel test fixture) --------------------------------------
# Go-based IRC server used by `crates/ah-rest-server/tests/irc_m{1,2,3}.rs`.
# The fixture (`tests/irc_fixtures/mod.rs:79`) spawns it and panics with an
# install hint if missing - mirrors `nix/devshell.nix` `pkgs.ergochat`. Note
# that upstream publishes only x86_64 Windows binaries; ARM64 falls back to
# the same asset (Windows runs it via x86_64 emulation).
$ergoDir = Join-Path $installRoot "ergo/$ergoVersion"
Ensure-Dir $ergoDir
$ergoExe = Join-Path $ergoDir "ergo.exe"
if ($Force -or -not (Test-Path $ergoExe)) {
  $ergoAsset = "ergo-$ergoVersion-windows-x86_64.zip"
  $ergoUrl = "https://github.com/ergochat/ergo/releases/download/v$ergoVersion/$ergoAsset"
  $ergoZip = Join-Path $tempDir ("ergo-" + [Guid]::NewGuid().ToString("N") + ".zip")
  Download-File -Url $ergoUrl -OutFile $ergoZip
  $ergoSha = Get-RequiredSha256 -Versions $versions -Key "ERGO_SHA256_WINDOWS_X86_64"
  Assert-FileSha256 -Path $ergoZip -Expected $ergoSha -Label $ergoAsset
  $ergoExtractDir = Join-Path $tempDir ("ergo-extract-" + [Guid]::NewGuid().ToString("N"))
  Ensure-Dir $ergoExtractDir
  Expand-Archive -Path $ergoZip -DestinationPath $ergoExtractDir -Force
  $nestedErgoExe = Get-ChildItem -Path $ergoExtractDir -Filter "ergo.exe" -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
  if (-not $nestedErgoExe) {
    throw "ergo.exe was not found in archive $ergoAsset"
  }
  Copy-Item $nestedErgoExe.FullName $ergoExe -Force
  # The ergo binary expects `default.yaml` and the language directory
  # next to it for its default config; copy the whole archive payload so
  # `ergo run --conf default.yaml` works from the install dir.
  $nestedErgoRoot = Split-Path -Parent $nestedErgoExe.FullName
  Get-ChildItem -Path $nestedErgoRoot -File | Where-Object { $_.Name -ne "ergo.exe" } | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $ergoDir $_.Name) -Force
  }
  $nestedLanguagesDir = Join-Path $nestedErgoRoot "languages"
  if (Test-Path $nestedLanguagesDir) {
    $ergoLanguagesDir = Join-Path $ergoDir "languages"
    if (Test-Path $ergoLanguagesDir) { Remove-Item -Recurse -Force $ergoLanguagesDir }
    Copy-Item -Recurse $nestedLanguagesDir $ergoLanguagesDir -Force
  }
}
if (-not (Test-Path $ergoExe)) {
  throw "ergo.exe not found at $ergoExe after ergo sync."
}

# -- PostgreSQL server + client tools -------------------------------------
# Mirrors `nix/devshell.nix` `pkgs.postgresql_16`. Required by the
# multi-tenant development mode and by the PostgreSQL cases in
# `crates/ah-local-db/tests/tenant_to_org_migration.rs`, which stand up their
# own throwaway cluster by shelling out to initdb / pg_ctl / createdb; without
# those on PATH the tests panic at launch instead of asserting anything.
#
# The artifact is the official PostgreSQL community Windows x64 binary zip
# published by EnterpriseDB - the headless counterpart of the interactive
# installer (https://www.postgresql.org/download/windows/ -> "Download the
# installer"/"binaries"). It expands to a single top-level `pgsql\` directory
# holding bin/lib/share; we keep that shape verbatim (same as the Go toolchain
# below) because the server locates its `share` tree relative to the
# executable, so bin/ must stay a sibling of share/.
#
# EnterpriseDB publishes x64 only; ARM64 hosts run these binaries under the
# Windows x64 emulation layer (same fallback as ergo / piper above).
#
# Two payloads are deleted right after extraction: `pgAdmin 4` (~690 MB of the
# ~845 MB unpacked archive) and `StackBuilder` are GUI tools that nothing in
# this repo invokes, and they dominate the on-disk footprint.
#
# Extraction goes through the in-box tar.exe (libarchive - the same tool the
# LLVM and WiX steps use) rather than Expand-Archive, which takes minutes on
# an archive of this size.
if ($postgresqlDir) {
  $postgresqlRoot = Join-Path $postgresqlDir "pgsql"
  $postgresqlBin = Join-Path $postgresqlRoot "bin"
  # The four binaries the repo actually drives: initdb/pg_ctl/createdb for the
  # ephemeral test cluster, psql for interactive/dev-mode use.
  $postgresqlExeNames = @("initdb.exe", "pg_ctl.exe", "psql.exe", "createdb.exe")
  $postgresqlMissing = @($postgresqlExeNames | Where-Object { -not (Test-Path (Join-Path $postgresqlBin $_)) })
  if ($Force -or $postgresqlMissing.Count -gt 0) {
    $postgresqlAsset = "postgresql-$postgresqlVersion-windows-x64-binaries.zip"
    $postgresqlUrl = "https://get.enterprisedb.com/postgresql/$postgresqlAsset"
    $postgresqlZip = Join-Path $tempDir ("postgresql-" + [Guid]::NewGuid().ToString("N") + ".zip")
    Download-File -Url $postgresqlUrl -OutFile $postgresqlZip
    $postgresqlSha = Get-RequiredSha256 -Versions $versions -Key "POSTGRESQL_SHA256_WINDOWS_X64"
    Assert-FileSha256 -Path $postgresqlZip -Expected $postgresqlSha -Label $postgresqlAsset
    $tarExe = Join-Path $env:WINDIR "System32\tar.exe"
    if (-not (Test-Path $tarExe)) {
      throw "Windows tar.exe not found at $tarExe (required to extract the PostgreSQL binaries zip)."
    }
    & $tarExe -xf $postgresqlZip -C $postgresqlDir
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to extract PostgreSQL archive $postgresqlAsset"
    }
    foreach ($unused in @("pgAdmin 4", "StackBuilder")) {
      $unusedDir = Join-Path $postgresqlRoot $unused
      if (Test-Path -LiteralPath $unusedDir) {
        Remove-Item -LiteralPath $unusedDir -Recurse -Force
      }
    }
    # The archive is large (~325 MB); don't leave it parked in the shared cache.
    Remove-Item -LiteralPath $postgresqlZip -Force -ErrorAction SilentlyContinue
  }
  foreach ($postgresqlExeName in $postgresqlExeNames) {
    $postgresqlExe = Join-Path $postgresqlBin $postgresqlExeName
    if (-not (Test-Path $postgresqlExe)) {
      throw "$postgresqlExeName not found at $postgresqlExe after PostgreSQL sync."
    }
  }
}

# -- Go toolchain (for dendrite build below) ------------------------------
# element-hq/dendrite does not publish Windows release binaries, so we
# build dendrite + generate-keys + generate-config from source via
# `go install` at sync time. The Go toolchain is installed to a versioned
# directory under <install_root>/go so multiple worktrees can pin
# different versions, and downstream installs (dendrite) cache into
# their own GOPATH outside the worktree to avoid cross-worktree
# contamination.
$goDir = Join-Path $installRoot "go/$goVersion"
$goRoot = Join-Path $goDir "go"
$goBin = Join-Path $goRoot "bin"
$goExe = Join-Path $goBin "go.exe"
if ($Force -or -not (Test-Path $goExe)) {
  $goAsset = "go$goVersion.windows-amd64.zip"
  $goUrl = "https://go.dev/dl/$goAsset"
  $goZip = Join-Path $tempDir ("go-" + [Guid]::NewGuid().ToString("N") + ".zip")
  Download-File -Url $goUrl -OutFile $goZip
  $goSha = Get-RequiredSha256 -Versions $versions -Key "GO_SHA256_WINDOWS_AMD64"
  Assert-FileSha256 -Path $goZip -Expected $goSha -Label $goAsset
  Ensure-Dir $goDir
  Expand-Archive -Path $goZip -DestinationPath $goDir -Force
}
if (-not (Test-Path $goExe)) {
  throw "go.exe not found at $goExe after Go toolchain sync."
}

# -- Dendrite (Matrix-Channel test fixture) -------------------------------
# Builds three binaries from github.com/element-hq/dendrite/cmd/* via
# `go install` because no Windows release binaries are published upstream.
# The fixture (`crates/ah-rest-server/tests/matrix_fixtures/mod.rs`) calls
# all three; if any is missing from PATH the matrix_m* tests panic with
# an install hint. Mirrors `nix/devshell.nix` `pkgs.dendrite`.
#
# CGO is required (dendrite vendors a sqlite driver that pulls in
# `runtime/cgo`). Pointing `CC=gcc` makes Go's cgo driver use the DIY
# mingw-gcc instead of the MSVC `cl.exe` that would otherwise be picked
# up from the active MSVC environment - `cl` rejects gcc-style flags
# like `-Werror` with `Command line error D8021 : invalid numeric
# argument '/Werror'` and the build aborts before linking.
$dendriteDir = Join-Path $installRoot "dendrite/$dendriteVersion"
Ensure-Dir $dendriteDir
$dendriteExe = Join-Path $dendriteDir "dendrite.exe"
$generateKeysExe = Join-Path $dendriteDir "generate-keys.exe"
$generateConfigExe = Join-Path $dendriteDir "generate-config.exe"
$dendriteNeedsBuild =
  $Force -or
  -not (Test-Path $dendriteExe) -or
  -not (Test-Path $generateKeysExe) -or
  -not (Test-Path $generateConfigExe)
if ($dendriteNeedsBuild) {
  $mingwBin = $null
  if ($mingwGccDir) {
    # Pull MinGW gcc just-in-time. The standalone install block further
    # down in this script also calls Ensure-MinGwGcc (idempotent) and
    # adds PATH shims; here we only need gcc.exe to exist at the
    # expected location so the CGO build below can use it.
    $gccExe = Ensure-MinGwGcc -Versions $versions -InstallDir $mingwGccDir -Version $mingwGccVersion -TempDir $tempDir -Force:$Force
    $mingwBin = Split-Path -Parent $gccExe
  }
  if (-not $mingwBin) {
    throw "MinGW gcc is required to build dendrite (CGO). Set DIY_MINGW_GCC_VERSION in toolchain-versions.env and re-sync."
  }
  $goPath = Join-Path $dendriteDir "_gopath"
  Ensure-Dir $goPath
  $goBinOut = Join-Path $goPath "bin"
  Ensure-Dir $goBinOut
  $env:GOROOT = $goRoot
  $env:GOPATH = $goPath
  $env:GOBIN = $goBinOut
  # `-buildvcs=false` because go install fetches from a module proxy and
  # the resulting build tree has no .git repo - without the flag Go on
  # Windows emits "error obtaining VCS status" before even compiling.
  $env:GOFLAGS = "-buildvcs=false"
  $env:CGO_ENABLED = "1"
  $env:CC = "gcc"
  # Prepend gcc + Go on PATH for the duration of the build. Both come
  # from the worktree-pinned DIY tree, not the host's PATH.
  $savedPath = $env:PATH
  try {
    $env:PATH = "$goBin;$mingwBin;$env:PATH"
    foreach ($pkg in @("dendrite", "generate-keys", "generate-config")) {
      $modulePath = "github.com/element-hq/dendrite/cmd/$pkg@v$dendriteVersion"
      Write-Host "go install $modulePath ..."
      & $goExe install $modulePath
      if ($LASTEXITCODE -ne 0) {
        throw "go install $modulePath failed with exit code $LASTEXITCODE"
      }
    }
  } finally {
    $env:PATH = $savedPath
  }
  foreach ($name in @("dendrite.exe", "generate-keys.exe", "generate-config.exe")) {
    $src = Join-Path $goBinOut $name
    if (-not (Test-Path $src)) {
      throw "go install left no $name under $goBinOut"
    }
    Copy-Item $src (Join-Path $dendriteDir $name) -Force
  }
}
if (-not (Test-Path $dendriteExe)) {
  throw "dendrite.exe not found at $dendriteExe after dendrite sync."
}
if (-not (Test-Path $generateKeysExe)) {
  throw "generate-keys.exe not found at $generateKeysExe after dendrite sync."
}
if (-not (Test-Path $generateConfigExe)) {
  throw "generate-config.exe not found at $generateConfigExe after dendrite sync."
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

# -- WinFsp driver (required for AgentHarborFS WinFsp host) ---------------------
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

# -- tmux (MSYS2 terminal multiplexer) ------------------------------------
# tmux has no native Windows port; it runs on the MSYS2 POSIX layer. The DIY
# dev env's Git Bash already provides msys-2.0.dll and msys-ncursesw6.dll, so
# we only need the MSYS2 `tmux` package plus its libevent dependency. We also
# pin ncurses for ABI determinism rather than relying on whatever ncurses
# patch level Git for Windows happens to ship.
#
# The packages are MSYS2 `.pkg.tar.zst` archives. They are extracted with the
# in-box Windows tar.exe (the same tool the LLVM step uses for `.tar.xz`),
# then tmux.exe and the required msys-*.dll files are flattened into
# $tmuxDir\bin so a single PATH entry resolves `tmux`.
#
# Verified runtime dependency set of tmux.exe (via `llvm-objdump -p`):
#   msys-2.0.dll, msys-ncursesw6.dll, msys-event_core-2-1-7.dll, KERNEL32.dll.
# We additionally ship msys-event-2-1-7.dll (msys-event_core depends on it).
$tmuxBinDir = Join-Path $tmuxDir "bin"
$tmuxExe = Join-Path $tmuxBinDir "tmux.exe"
if ($Force -or -not (Test-Path $tmuxExe)) {
  # Several SPECIFIC MSYS2 mirrors, tried in order, instead of only the
  # mirror.msys2.org load balancer (which 302-redirects to a random community
  # mirror and was observed handing the CI runner a mirror that returns 403). The
  # primary repo.msys2.org first, then geographically-spread direct mirrors as
  # fallback. Download-File walks the list until one succeeds.
  $msys2Bases = @(
    "https://repo.msys2.org/msys/x86_64",
    "https://mirror.msys2.org/msys/x86_64",
    "https://mirror.umd.edu/msys2/msys/x86_64",
    "https://mirrors.dotsrc.org/msys2/msys/x86_64",
    "https://ftp.nluug.nl/pub/os/windows/msys2/builds/msys/x86_64"
  )
  $tmuxPackages = @(
    @{ Name = "tmux"; File = "tmux-$tmuxVersion-x86_64.pkg.tar.zst"; ShaKey = "TMUX_SHA256_X86_64" },
    @{ Name = "libevent"; File = "libevent-$tmuxLibeventVersion-x86_64.pkg.tar.zst"; ShaKey = "TMUX_LIBEVENT_SHA256_X86_64" },
    @{ Name = "ncurses"; File = "ncurses-$tmuxNcursesVersion-x86_64.pkg.tar.zst"; ShaKey = "TMUX_NCURSES_SHA256_X86_64" }
  )
  $tarExe = Join-Path $env:WINDIR "System32\tar.exe"
  if (-not (Test-Path $tarExe)) {
    throw "Windows tar.exe not found at $tarExe (required to extract MSYS2 tmux packages)."
  }
  $tmuxExtractRoot = Join-Path $tempDir ("tmux-extract-" + [Guid]::NewGuid().ToString("N"))
  Ensure-Dir $tmuxExtractRoot
  foreach ($pkg in $tmuxPackages) {
    $pkgArchive = Join-Path $tempDir ("tmux-pkg-" + [Guid]::NewGuid().ToString("N") + ".pkg.tar.zst")
    $pkgUrls = $msys2Bases | ForEach-Object { "$_/$($pkg.File)" }
    Download-File -Url $pkgUrls -OutFile $pkgArchive
    $pkgSha = Get-RequiredSha256 -Versions $versions -Key $pkg.ShaKey
    Assert-FileSha256 -Path $pkgArchive -Expected $pkgSha -Label $pkg.File
    & $tarExe -xf $pkgArchive -C $tmuxExtractRoot
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to extract MSYS2 package $($pkg.File)"
    }
  }
  # Flatten tmux.exe and the required runtime DLLs into a single bin directory.
  Ensure-Dir $tmuxBinDir
  $extractedTmux = Join-Path $tmuxExtractRoot "usr\bin\tmux.exe"
  if (-not (Test-Path $extractedTmux)) {
    throw "tmux.exe not found in extracted MSYS2 tmux package."
  }
  Copy-Item -LiteralPath $extractedTmux -Destination $tmuxExe -Force
  foreach ($dllName in @(
      "msys-event-2-1-7.dll",
      "msys-event_core-2-1-7.dll",
      "msys-ncursesw6.dll"
    )) {
    $srcDll = Join-Path $tmuxExtractRoot "usr\bin\$dllName"
    if (-not (Test-Path $srcDll)) {
      throw "Required tmux runtime DLL '$dllName' not found in extracted MSYS2 packages."
    }
    Copy-Item -LiteralPath $srcDll -Destination (Join-Path $tmuxBinDir $dllName) -Force
  }
}
if (-not (Test-Path $tmuxExe)) {
  throw "tmux.exe not found at $tmuxExe after tmux sync."
}

# -- WiX toolset (Windows MSI installer) ----------------------------------
# The electron-builder `msi` target (app-builder-lib 25.1.8) compiles the MSI
# with the WiX 3.x command-line tools candle.exe and light.exe. We install the
# exact artifact electron-builder downloads - electron-builder-binaries
# wix-<DIY_WIX_VERSION>.7z - so a real MSI build uses the byte-identical
# toolset instead of an ad-hoc download. The archive is a flat `.7z` (no bin
# subdir); the in-box Windows tar.exe (libarchive >= 3.8 supports 7z) extracts
# it directly into $wixDir, which then becomes the WiX `bin` directory on PATH.
# The WiX 3.x binaries are x86 PE images that run on x64 and ARM64 alike, so a
# single artifact serves every host architecture.
$wixCandleExe = Join-Path $wixDir "candle.exe"
$wixLightExe = Join-Path $wixDir "light.exe"
if ($Force -or -not (Test-Path $wixCandleExe) -or -not (Test-Path $wixLightExe)) {
  $wixAsset = "wix-$wixVersion.7z"
  $wixUrl = "https://github.com/electron-userland/electron-builder-binaries/releases/download/wix-$wixVersion/$wixAsset"
  $wixArchive = Join-Path $tempDir ("wix-" + [Guid]::NewGuid().ToString("N") + ".7z")
  Download-File -Url $wixUrl -OutFile $wixArchive
  $wixSha = Get-RequiredSha256 -Versions $versions -Key "WIX_SHA256_7Z"
  Assert-FileSha256 -Path $wixArchive -Expected $wixSha -Label $wixAsset
  $tarExe = Join-Path $env:WINDIR "System32\tar.exe"
  if (-not (Test-Path $tarExe)) {
    throw "Windows tar.exe not found at $tarExe (required to extract the WiX 7z archive)."
  }
  & $tarExe -xf $wixArchive -C $wixDir
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to extract WiX toolset archive $wixAsset"
  }
}
if (-not (Test-Path $wixCandleExe)) {
  throw "candle.exe not found at $wixCandleExe after WiX sync."
}
if (-not (Test-Path $wixLightExe)) {
  throw "light.exe not found at $wixLightExe after WiX sync."
}

# -- Piper TTS Windows runtime (voice subsystem) --------------------------
# rhasspy/piper ships piper_windows_amd64.zip on the pinned release. The zip
# contains a single top-level `piper/` directory holding piper.exe plus its
# bundled ONNX Runtime / espeak-ng DLLs and espeak-ng-data. We flatten that
# directory into $piperDir so piper.exe and the DLLs it dynamically loads sit
# side by side, and additionally drop an extension-less `piper` copy.
#
# Why the extension-less copy: crates/ah-voice resolves the TTS binary with
# find_on_path("piper") (tts.rs) and the real-models test calls
# command_available("piper") - both look for a file *literally* named `piper`
# on PATH. Windows CreateProcess then appends `.exe` when spawning, so the
# extension-less marker satisfies the lookup while the real piper.exe (next to
# it, with its DLLs) is what actually runs. This mirrors the Nix dev-shell,
# where `piper` is a real executable name.
if ($piperDir) {
  $piperExe = Join-Path $piperDir "piper.exe"
  $piperMarker = Join-Path $piperDir "piper"
  if ($Force -or -not (Test-Path $piperExe) -or -not (Test-Path $piperMarker)) {
    $piperAsset = "piper_windows_amd64.zip"
    $piperUrl = "https://github.com/rhasspy/piper/releases/download/$piperVersion/$piperAsset"
    $piperArchive = Join-Path $tempDir ("piper-" + [Guid]::NewGuid().ToString("N") + ".zip")
    Download-File -Url $piperUrl -OutFile $piperArchive
    $piperSha = Get-RequiredSha256 -Versions $versions -Key "PIPER_SHA256_WINDOWS_AMD64"
    Assert-FileSha256 -Path $piperArchive -Expected $piperSha -Label $piperAsset
    $piperExtractRoot = Join-Path $tempDir ("piper-extract-" + [Guid]::NewGuid().ToString("N"))
    Ensure-Dir $piperExtractRoot
    Expand-Archive -Path $piperArchive -DestinationPath $piperExtractRoot -Force
    # The zip nests everything under a single `piper/` directory; flatten it.
    $piperInner = Join-Path $piperExtractRoot "piper"
    $piperPayload = if (Test-Path $piperInner) { $piperInner } else { $piperExtractRoot }
    Get-ChildItem -LiteralPath $piperPayload -Force | ForEach-Object {
      $dest = Join-Path $piperDir $_.Name
      if (Test-Path $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
      Copy-Item -LiteralPath $_.FullName -Destination $dest -Recurse -Force
    }
    if (-not (Test-Path $piperExe)) {
      throw "piper.exe not found under $piperDir after Piper sync."
    }
    # Extension-less copy so PATH lookups for the literal name `piper` resolve.
    Copy-Item -LiteralPath $piperExe -Destination $piperMarker -Force
  }
  if (-not (Test-Path $piperExe)) {
    throw "piper.exe not found at $piperExe after Piper sync."
  }
  if (-not (Test-Path $piperMarker)) {
    throw "piper marker not found at $piperMarker after Piper sync."
  }
}

# -- Voice model provisioning (real Piper -> Whisper loop) ----------------
# crates/ah-voice/tests/local_backend_real_models.rs needs the Whisper GGML
# model plus the Piper voice model + config provisioned under
# resources/voice-models. provision-voice-local-models.py is the pinned,
# SHA-verified source of truth for those downloads. We invoke it with the
# `real-loop` profile (whisper-tiny + en_US-lessac-medium voice/config) using
# the DIY python3, so the real voice tests can run straight after a sync
# without a separate manual step. The script is idempotent: a file whose
# SHA256 already matches is left untouched. resources/voice-models is
# gitignored, so this only populates the local cache.
$provisionVoiceScript = Join-Path $repoRoot "scripts\provision-voice-local-models.py"
if (Test-Path $provisionVoiceScript) {
  Write-Host "Provisioning local voice models (real-loop profile)..."
  & $python3Exe $provisionVoiceScript --profile real-loop | Out-Null
  if ($LASTEXITCODE -ne 0) {
    throw "Failed to provision local voice models (real-loop profile) via $provisionVoiceScript"
  }
} else {
  throw "Voice model provisioning script not found at $provisionVoiceScript"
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
}

# -------------------------------------------------------------------------
# AI coding agents (opencode, codex, codex-acp, claude-code, claude-code-acp,
# goose). These mirror the Nix dev-shell's `aiCodingAgents` so the same e2e
# test suites run on Windows DIY without modifications.
#
# For each agent we:
#   1) Download the upstream Windows release asset (zip).
#   2) Verify SHA256 against the pinned hash in toolchain-versions.env.
#   3) Extract under $InstallRoot/<tool>/<version>/.
#   4) Publish the canonical and alias names directly under $InstallRoot/bin
#      so PATH lookups resolve to a *real* PE executable, never a cmd.exe
#      shim. The names match what acp-client-runs-scenario/src/agent_types.rs
#      ::binary_names() and launcher-commands tests look up.
#
# Why .exe instead of .cmd shims:
# - When Rust's `Command::new("foo.cmd")` spawns a child, the OS launches
#   `cmd.exe /c foo.cmd ...` as the direct child. The real agent exe (or
#   node.exe) is then started by `cmd.exe`. On `child.kill()` Tokio sends
#   TerminateProcess to the *direct* child (cmd.exe) but leaves the
#   grandchild - which inherited the stdin/stdout/stderr write ends -
#   running. The Rust-side stderr reader task never sees EOF (the orphan
#   still holds the pipe open), so the tokio runtime hangs in test
#   shutdown waiting for the blocking stderr read to complete. We observed
#   this as the family of "test has been running for over 60 seconds"
#   warnings followed by per-test budget timeouts in e2e_m6_codex_...,
#   matrix_*, session_format_*, and agent_resume_integration on Windows.
# - Installing the agents as plain `.exe` files under bin/ makes them the
#   direct child of the test process. `child.kill()` then terminates the
#   exact process that owns the stdio pipe write ends, the read end sees
#   EOF immediately, and the test process exits in milliseconds.
# - Aliases (e.g. `opencode-local`, `goose-local`, `claude-code`) are
#   exposed by copying the same `.exe` to multiple names. NTFS hard links
#   would be cheaper but require admin rights on some setups; plain copies
#   stay portable and idempotent. PATHEXT puts `.EXE` ahead of `.CMD`, so
#   even if an old `.cmd` lingers from a previous sync the `.exe` wins.
# -------------------------------------------------------------------------

# Copy $TargetExe to $customToolsBinDir/<ShimName>.exe so PATH lookups
# resolve directly to the real binary (no cmd.exe interposition).
# Idempotent: skips the copy if the destination already matches by size.
function Install-ExeShim {
  param(
    [string]$ShimName,
    [string]$TargetExe
  )
  if (-not (Test-Path $TargetExe)) {
    throw "Cannot install $ShimName.exe: target executable does not exist: $TargetExe"
  }
  $shimPath = Join-Path $customToolsBinDir ($ShimName + ".exe")
  $needsCopy = $true
  if (Test-Path $shimPath) {
    $existing = (Get-Item $shimPath).Length
    $target = (Get-Item $TargetExe).Length
    if ($existing -eq $target) {
      $needsCopy = $false
    }
  }
  if ($needsCopy) {
    try {
      Copy-Item -LiteralPath $TargetExe -Destination $shimPath -Force -ErrorAction Stop
    } catch [System.IO.IOException] {
      # The old shim is being held open by a running process — commonly the
      # very Claude Code / codex session that invoked the sync. Emit a clear
      # warning and continue so the rest of the sync can complete. The stale
      # shim keeps working for the running session; a subsequent sync (with
      # the process closed) will pick up the fresh version.
      Write-Warning "$ShimName shim in $shimPath is currently in use and could not be replaced. Close the running $ShimName process and re-run windows-diy-sync.ps1 to update it."
    }
  }
  # Remove any stale `.cmd` shim from a previous sync. PATHEXT would prefer
  # the `.exe` anyway, but stale `.cmd` files confuse `where.exe`/which
  # diagnostics and waste disk space.
  $staleCmd = Join-Path $customToolsBinDir ($ShimName + ".cmd")
  if (Test-Path $staleCmd) {
    try {
      Remove-Item -LiteralPath $staleCmd -Force -ErrorAction Stop
    } catch [System.IO.IOException] {
      Write-Warning "$ShimName stale .cmd shim at $staleCmd could not be removed (in use)."
    }
  }
}

# Write a `<name>.cmd` shim into $customToolsBinDir that forwards all args to
# $TargetExe. Used only for cases where the underlying binary cannot be a
# plain `.exe` on PATH - currently just the Node-based claude-code-acp
# wrapper, which has to invoke node.exe with the index.js path. For native
# Windows binaries always prefer Install-ExeShim.
function Write-CmdShim {
  param(
    [string]$ShimName,
    [string]$TargetExe,
    [string[]]$PrependArgs = @()
  )
  if (-not (Test-Path $TargetExe)) {
    throw "Cannot create $ShimName shim: target executable does not exist: $TargetExe"
  }
  $shimPath = Join-Path $customToolsBinDir ($ShimName + ".cmd")
  # Use call+%* so callers receive the underlying tool's exit code and all
  # quoted args (including paths containing spaces) are forwarded verbatim.
  # The leading "@echo off" suppresses command echoing.
  $argsPrefix = ""
  if ($PrependArgs.Count -gt 0) {
    $argsPrefix = ($PrependArgs -join " ") + " "
  }
  $shimContent = "@echo off`r`ncall `"$TargetExe`" $argsPrefix%*`r`n"
  [System.IO.File]::WriteAllText($shimPath, $shimContent, [System.Text.Encoding]::ASCII)
}

# Download a zip asset, verify SHA256, and expand it into $DestDir.  Both the
# download and extraction are skipped when the target executable already
# exists (idempotency) unless -Force was passed to this script.
function Install-ZipAsset {
  param(
    [string]$Url,
    [string]$Sha256,
    [string]$Label,
    [string]$DestDir,
    [string]$SentinelExe
  )
  if (-not $Force -and (Test-Path $SentinelExe)) {
    return
  }
  $tempZip = Join-Path $tempDir ("agent-" + [Guid]::NewGuid().ToString("N") + ".zip")
  Download-File -Url $Url -OutFile $tempZip
  Assert-FileSha256 -Path $tempZip -Expected $Sha256 -Label $Label
  Expand-Archive -Path $tempZip -DestinationPath $DestDir -Force
}

# -- opencode (sst/opencode) ----------------------------------------------
# M2x (Multi-Version Agent Compatibility): loop DIY_OPENCODE_VERSIONS and
# install every version in the list under $InstallRoot/opencode/<version>/
# so the M4x test matrix can iterate them. The singular DIY_OPENCODE_VERSION
# still drives which install dir the `opencode.exe` shim in <customToolsDir>
# points to; additional versions land as siblings, resolved by explicit path
# in tests. Per-version SHA lookup convention:
#   OPENCODE_SHA256_<VER-with-underscores>_<WINDOWS-VARIANT>
#     e.g. OPENCODE_SHA256_1_17_18_WINDOWS_X64
# The LEGACY un-versioned key OPENCODE_SHA256_<WINDOWS-VARIANT> is accepted
# only when the version equals the singular DIY_OPENCODE_VERSION pin.
if ($opencodeVersions.Count -gt 0) {
  $opencodeArchTag = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "windows-arm64" } else { "windows-x64" }
  $opencodeArchKey = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "WINDOWS_ARM64" } else { "WINDOWS_X64" }
  $opencodeAsset = "opencode-$opencodeArchTag.zip"
  $legacyOpencodeShaKey = "OPENCODE_SHA256_${opencodeArchKey}"
  foreach ($ver in $opencodeVersions) {
    if ([string]::IsNullOrWhiteSpace($ver)) { continue }
    $verDir = Join-Path $InstallRoot "opencode\$ver"
    Ensure-Dir $verDir
    $verUnderscored = $ver.Replace(".", "_").Replace("-", "_")
    $perVerShaKey = "OPENCODE_SHA256_${verUnderscored}_${opencodeArchKey}"
    $shaKey = $null
    if ($versions.ContainsKey($perVerShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$perVerShaKey])) {
      $shaKey = $perVerShaKey
    } elseif ($ver -eq $opencodeVersion -and $versions.ContainsKey($legacyOpencodeShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$legacyOpencodeShaKey])) {
      $shaKey = $legacyOpencodeShaKey
    } else {
      throw "Missing SHA256 for opencode ${ver}: expected '$perVerShaKey' in toolchain-versions.env (legacy key '$legacyOpencodeShaKey' is only accepted when the version equals DIY_OPENCODE_VERSION=$opencodeVersion)."
    }
    $opencodeUrl = "https://github.com/sst/opencode/releases/download/v$ver/$opencodeAsset"
    $opencodeExe = Join-Path $verDir "opencode.exe"
    $opencodeSha = Get-RequiredSha256 -Versions $versions -Key $shaKey
    Install-ZipAsset -Url $opencodeUrl -Sha256 $opencodeSha -Label "opencode $ver ($opencodeAsset)" -DestDir $verDir -SentinelExe $opencodeExe
    if (-not (Test-Path $opencodeExe)) {
      throw "opencode.exe not found at $opencodeExe after opencode sync (version $ver)."
    }
    Write-Host "opencode $ver installed at $verDir"
    if ($ver -eq $opencodeVersion) {
      Install-ExeShim -ShimName "opencode" -TargetExe $opencodeExe
      Install-ExeShim -ShimName "opencode-local" -TargetExe $opencodeExe
    }
  }
}

# -- codex (openai/codex) ------------------------------------------------
# M2 (Multi-Version Agent Compatibility): loop DIY_CODEX_VERSIONS and install
# every version in the list under $InstallRoot/codex/<version>/ so the M4
# test matrix can iterate them. The singular DIY_CODEX_VERSION still drives
# which install dir the `codex.exe` shim in <customToolsDir> points to;
# additional versions land as siblings, resolved by explicit path in tests.
#
# Per-version SHA lookup convention (see the spec's M2 section):
#   CODEX_SHA256_<VER-with-underscores-instead-of-dots>_<TRIPLE>
#     e.g. CODEX_SHA256_0_131_0_X86_64_PC_WINDOWS_MSVC
# For backward compatibility with entries added before M2, the LEGACY
# un-versioned key CODEX_SHA256_<TRIPLE> is still accepted when the version
# equals the singular DIY_CODEX_VERSION pin. Any additional version added
# to DIY_CODEX_VERSIONS MUST carry the per-version key or the sync fails
# loud with an actionable diagnostic.
if ($codexVersions.Count -gt 0) {
  $codexTriple = $targets.Rust
  $codexAsset = "codex-$codexTriple.exe.zip"
  $codexTripleUpper = $codexTriple.Replace("-", "_").ToUpperInvariant()
  $legacyCodexShaKey = "CODEX_SHA256_" + $codexTripleUpper
  foreach ($ver in $codexVersions) {
    if ([string]::IsNullOrWhiteSpace($ver)) { continue }
    $verDir = Join-Path $InstallRoot "codex\$ver"
    Ensure-Dir $verDir
    $verUnderscored = $ver.Replace(".", "_").Replace("-", "_")
    $perVerShaKey = "CODEX_SHA256_${verUnderscored}_${codexTripleUpper}"
    $shaKey = $null
    if ($versions.ContainsKey($perVerShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$perVerShaKey])) {
      $shaKey = $perVerShaKey
    } elseif ($ver -eq $codexVersion -and $versions.ContainsKey($legacyCodexShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$legacyCodexShaKey])) {
      # Legacy un-versioned key is only accepted for the singular pin;
      # this preserves compatibility with pre-M2 toolchain-versions.env.
      $shaKey = $legacyCodexShaKey
    } else {
      throw "Missing SHA256 for codex ${ver}: expected '$perVerShaKey' in toolchain-versions.env (legacy key '$legacyCodexShaKey' is only accepted when the version equals DIY_CODEX_VERSION=$codexVersion)."
    }
    $codexUrl = "https://github.com/openai/codex/releases/download/rust-v$ver/$codexAsset"
    $codexMainExe = Join-Path $verDir ("codex-$codexTriple.exe")
    $codexSha = Get-RequiredSha256 -Versions $versions -Key $shaKey
    Install-ZipAsset -Url $codexUrl -Sha256 $codexSha -Label "codex $ver ($codexAsset)" -DestDir $verDir -SentinelExe $codexMainExe
    if (-not (Test-Path $codexMainExe)) {
      throw "codex main exe not found at $codexMainExe after codex sync (version $ver)."
    }
    Write-Host "codex $ver installed at $verDir"
    # The `codex` shim in <customToolsDir> points to the singular pin only —
    # interactive use resolves the default. Extra versions are surfaced to
    # the test matrix via AH_INSTALLED_CODEX_VERSIONS (published in env.ps1).
    if ($ver -eq $codexVersion) {
      Install-ExeShim -ShimName "codex" -TargetExe $codexMainExe
    }
  }
}

# -- codex-acp (zed-industries/codex-acp) --------------------------------
# Single-binary ACP bridge for codex. Tests in acp-client-runs-scenario look
# up `codex-acp` for the AgentType::Codex matrix branch.
if ($codexAcpDir) {
  $codexAcpTriple = $targets.Rust
  $codexAcpAsset = "codex-acp-$codexAcpVersion-$codexAcpTriple.zip"
  $codexAcpShaKey = "CODEX_ACP_SHA256_" + $codexAcpTriple.Replace("-", "_").ToUpperInvariant()
  $codexAcpUrl = "https://github.com/zed-industries/codex-acp/releases/download/v$codexAcpVersion/$codexAcpAsset"
  $codexAcpExe = Join-Path $codexAcpDir "codex-acp.exe"
  $codexAcpSha = Get-RequiredSha256 -Versions $versions -Key $codexAcpShaKey
  Install-ZipAsset -Url $codexAcpUrl -Sha256 $codexAcpSha -Label $codexAcpAsset -DestDir $codexAcpDir -SentinelExe $codexAcpExe
  if (-not (Test-Path $codexAcpExe)) {
    throw "codex-acp.exe not found at $codexAcpExe after codex-acp sync."
  }
  Install-ExeShim -ShimName "codex-acp" -TargetExe $codexAcpExe
}

# -- claude-code (anthropics/claude-code) --------------------------------
# M2 (Multi-Version Agent Compatibility): loop DIY_CLAUDE_CODE_VERSIONS and
# install every version in the list under $InstallRoot/claude-code/<version>/
# so the M4 test matrix can iterate them. The singular DIY_CLAUDE_CODE_VERSION
# still drives which install dir the `claude.exe` shim in <customToolsDir>
# points to; additional versions land as siblings, resolved by explicit path
# in tests.
#
# Per-version SHA lookup convention (see the spec's M2 section):
#   CLAUDE_CODE_SHA256_<VER-with-underscores-instead-of-dots>_<WIN32-VARIANT>
#     e.g. CLAUDE_CODE_SHA256_2_1_180_WIN32_X64
# For backward compatibility with entries added before M2, the LEGACY
# un-versioned key CLAUDE_CODE_SHA256_<WIN32-VARIANT> is still accepted when
# the version equals the singular DIY_CLAUDE_CODE_VERSION pin. Any additional
# version added to DIY_CLAUDE_CODE_VERSIONS MUST carry the per-version key or
# the sync fails loud with an actionable diagnostic.
if ($claudeCodeVersions.Count -gt 0) {
  $claudeCodeArchTag = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "win32-arm64" } else { "win32-x64" }
  $claudeCodeArchKey = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "WIN32_ARM64" } else { "WIN32_X64" }
  $claudeCodeAsset = "claude-$claudeCodeArchTag.zip"
  $legacyClaudeShaKey = "CLAUDE_CODE_SHA256_${claudeCodeArchKey}"
  foreach ($ver in $claudeCodeVersions) {
    if ([string]::IsNullOrWhiteSpace($ver)) { continue }
    $verDir = Join-Path $InstallRoot "claude-code\$ver"
    Ensure-Dir $verDir
    $verUnderscored = $ver.Replace(".", "_").Replace("-", "_")
    $perVerShaKey = "CLAUDE_CODE_SHA256_${verUnderscored}_${claudeCodeArchKey}"
    $shaKey = $null
    if ($versions.ContainsKey($perVerShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$perVerShaKey])) {
      $shaKey = $perVerShaKey
    } elseif ($ver -eq $claudeCodeVersion -and $versions.ContainsKey($legacyClaudeShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$legacyClaudeShaKey])) {
      # Legacy un-versioned key is only accepted for the singular pin;
      # this preserves compatibility with pre-M2 toolchain-versions.env.
      $shaKey = $legacyClaudeShaKey
    } else {
      throw "Missing SHA256 for claude-code ${ver}: expected '$perVerShaKey' in toolchain-versions.env (legacy key '$legacyClaudeShaKey' is only accepted when the version equals DIY_CLAUDE_CODE_VERSION=$claudeCodeVersion)."
    }
    $claudeCodeUrl = "https://github.com/anthropics/claude-code/releases/download/v$ver/$claudeCodeAsset"
    $claudeCodeExe = Join-Path $verDir "claude.exe"
    $claudeCodeSha = Get-RequiredSha256 -Versions $versions -Key $shaKey
    Install-ZipAsset -Url $claudeCodeUrl -Sha256 $claudeCodeSha -Label "claude-code $ver ($claudeCodeAsset)" -DestDir $verDir -SentinelExe $claudeCodeExe
    if (-not (Test-Path $claudeCodeExe)) {
      throw "claude.exe not found at $claudeCodeExe after claude-code sync (version $ver)."
    }
    Write-Host "claude-code $ver installed at $verDir"
    # The `claude`/`claude-code` shims in <customToolsDir> point to the
    # singular pin only — interactive use resolves the default. Extra
    # versions are surfaced to the test matrix via
    # AH_INSTALLED_CLAUDE_CODE_VERSIONS (published in env.ps1).
    if ($ver -eq $claudeCodeVersion) {
      Install-ExeShim -ShimName "claude" -TargetExe $claudeCodeExe
      Install-ExeShim -ShimName "claude-code" -TargetExe $claudeCodeExe
    }
  }
}

# -- claude-code-acp (@zed-industries/claude-code-acp on npm) ------------
# This one is Node-only.  We install via npm into a worktree-local prefix so
# the install never touches the user's global node_modules. The package
# defines a `claude-code-acp` bin; we additionally expose `claude-agent-acp`
# (the renamed nixpkgs alias) so both binary lookups from agent_types.rs
# (line 212) succeed.
if ($claudeCodeAcpDir -and (Test-Path $npmCmd)) {
  $claudeAcpNodeModules = Join-Path $claudeCodeAcpDir "node_modules"
  $claudeAcpPkgJsonPath = Join-Path $claudeCodeAcpDir "package.json"
  $claudeAcpBinJs = Join-Path $claudeAcpNodeModules "@zed-industries\claude-code-acp\dist\index.js"
  if ($Force -or -not (Test-Path $claudeAcpBinJs)) {
    # Use a stable package.json so `npm install` is fully reproducible:
    # version is pinned, no metadata churn, and the install is idempotent.
    $claudeAcpPkgJson = "{`n  `"name`": `"diy-claude-code-acp`",`n  `"version`": `"0.0.0`",`n  `"private`": true,`n  `"dependencies`": {`n    `"@zed-industries/claude-code-acp`": `"$claudeCodeAcpVersion`"`n  }`n}`n"
    [System.IO.File]::WriteAllText($claudeAcpPkgJsonPath, $claudeAcpPkgJson, [System.Text.Encoding]::ASCII)
    & $npmCmd install --prefix $claudeCodeAcpDir --no-audit --no-fund --ignore-scripts
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to install @zed-industries/claude-code-acp@$claudeCodeAcpVersion via npm"
    }
  }
  if (-not (Test-Path $claudeAcpBinJs)) {
    throw "claude-code-acp dist/index.js not found at $claudeAcpBinJs after npm install."
  }
  # Wrap with a .cmd shim that invokes node directly - the npm-generated
  # `claude-code-acp.cmd` under node_modules\.bin works, but copying its
  # path into PATH would also expose every other npm-installed bin.
  # Instead, drop our own shim that runs node $bin %*.
  $nodeExeForAcp = $nodeExe
  $shimContent = "@echo off`r`ncall `"$nodeExeForAcp`" `"$claudeAcpBinJs`" %*`r`n"
  $claudeCodeAcpShim = Join-Path $customToolsBinDir "claude-code-acp.cmd"
  [System.IO.File]::WriteAllText($claudeCodeAcpShim, $shimContent, [System.Text.Encoding]::ASCII)
  $claudeAgentAcpShim = Join-Path $customToolsBinDir "claude-agent-acp.cmd"
  [System.IO.File]::WriteAllText($claudeAgentAcpShim, $shimContent, [System.Text.Encoding]::ASCII)
}

# -- MinGW gcc (Nim bootstrap benchmark) ----------------------------------
# nim-lang/csources_v3 builds the Nim stage0 compiler using gcc - its
# build.bat hardcodes the gcc binary name and uses GCC-only flags
# (-fno-math-errno, -fmax-errors=...). MSVC's cl.exe is not a drop-in
# replacement. We install WinLibs MinGW-w64 (UCRT runtime, POSIX threads,
# SEH unwind) which ships gcc.exe, ld.exe, ar.exe, and the MinGW-w64
# headers - exactly the toolset Nim CI runs against on Windows. The
# archive extracts a single `mingw64/` directory; we put bin/ on PATH
# via a shim copy in $customToolsBinDir to match the rest of the env.
if ($mingwGccDir) {
  $mingwGccExe = Ensure-MinGwGcc -Versions $versions -InstallDir $mingwGccDir -Version $mingwGccVersion -TempDir $tempDir -Force:$Force
  $mingwBinDir = Split-Path -Parent $mingwGccExe
  # Drop direct .exe shims under $customToolsBinDir/bin so callers don't
  # need the mingw64/bin directory itself on PATH. We expose just the
  # tools the benchmarks actually invoke (gcc, g++, ld, ar, mingw32-make).
  foreach ($tool in @("gcc", "g++", "ld", "ar", "mingw32-make", "windres", "as")) {
    $src = Join-Path $mingwBinDir ($tool + ".exe")
    if (Test-Path $src) {
      Install-ExeShim -ShimName $tool -TargetExe $src
    }
  }
  # `make` is the canonical name used by build_all.sh / csources funs.sh.
  # mingw32-make is the actual binary; create a `make.exe` alias so the
  # POSIX bootstrap path resolves it.
  $mingw32Make = Join-Path $mingwBinDir "mingw32-make.exe"
  if (Test-Path $mingw32Make) {
    Install-ExeShim -ShimName "make" -TargetExe $mingw32Make
  }
}

# -- Ninja (LLVM subset + Chromium build benchmarks) ----------------------
# Standalone single-exe build tool. Both LLVM (via cmake -G Ninja) and
# Chromium (via autoninja) drive ninja directly. The pinned zips are
# tiny (<400 KB) so this step is essentially free.
if ($ninjaDir) {
  $ninjaArchTag = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "winarm64" } else { "win" }
  $ninjaShaKey = if ($targets.Rust -eq "aarch64-pc-windows-msvc") { "NINJA_SHA256_WIN_ARM64" } else { "NINJA_SHA256_WIN_X64" }
  $ninjaAsset = "ninja-$ninjaArchTag.zip"
  $ninjaUrl = "https://github.com/ninja-build/ninja/releases/download/v$ninjaVersion/$ninjaAsset"
  $ninjaExe = Join-Path $ninjaDir "ninja.exe"
  $ninjaSha = Get-RequiredSha256 -Versions $versions -Key $ninjaShaKey
  Install-ZipAsset -Url $ninjaUrl -Sha256 $ninjaSha -Label $ninjaAsset -DestDir $ninjaDir -SentinelExe $ninjaExe
  if (-not (Test-Path $ninjaExe)) {
    throw "ninja.exe not found at $ninjaExe after Ninja sync."
  }
  Install-ExeShim -ShimName "ninja" -TargetExe $ninjaExe
}

# -- depot_tools (Chromium build benchmark) -------------------------------
# Chromium's tooling bundle. Unlike everything else, depot_tools has no
# tagged releases and self-updates on first use; we git-clone it and pin
# to a commit. The first run of `gclient` updates it past the pin - that
# matches upstream guidance, the pin is a starting point for fresh syncs,
# not a frozen state. Adds the depot_tools dir to PATH via a thin .cmd
# shim so callers can invoke `gclient`, `fetch`, `gn`, `autoninja`, etc.
# directly.
if ($depotToolsDir) {
  if (-not (Test-Path (Join-Path $depotToolsDir ".git"))) {
    # Use git clone (no submodules - depot_tools has none) into the pinned dir.
    & git clone --quiet https://chromium.googlesource.com/chromium/tools/depot_tools.git $depotToolsDir
    if ($LASTEXITCODE -ne 0) {
      throw "Failed to clone depot_tools into $depotToolsDir"
    }
  }
  # Reset to the pinned commit. Errors mean the commit doesn't exist yet
  # locally - fetch and try again.
  & git -C $depotToolsDir fetch --quiet origin $depotToolsCommit
  if ($LASTEXITCODE -ne 0) {
    & git -C $depotToolsDir fetch --quiet origin
  }
  & git -C $depotToolsDir checkout --quiet $depotToolsCommit
  if ($LASTEXITCODE -ne 0) {
    Write-Host "WARNING: could not check out depot_tools at pinned commit $depotToolsCommit; leaving on whatever HEAD git landed on."
  }
  # Default to host MSVC instead of Google's internal toolchain (the
  # internal one only works for Google employees with auth tokens).
  if (-not $env:DEPOT_TOOLS_WIN_TOOLCHAIN) {
    $env:DEPOT_TOOLS_WIN_TOOLCHAIN = "0"
  }
  # depot_tools' binaries are .bat / .py files that need depot_tools/ on
  # PATH (siblings find each other via path lookup). A simple .cmd shim
  # would mis-locate sibling tools, so install proxies that prepend
  # depot_tools to PATH before invoking the underlying batch file.
  foreach ($tool in @("gclient", "fetch", "gn", "autoninja", "ninja")) {
    $bat = Join-Path $depotToolsDir ($tool + ".bat")
    if (Test-Path $bat) {
      $shimPath = Join-Path $customToolsBinDir ($tool + ".cmd")
      $shimContent = "@echo off`r`nset `"PATH=$depotToolsDir;%PATH%`"`r`ncall `"$bat`" %*`r`n"
      [System.IO.File]::WriteAllText($shimPath, $shimContent, [System.Text.Encoding]::ASCII)
    }
  }
}

# -- goose (block/goose) -------------------------------------------------
# M2x (Multi-Version Agent Compatibility): loop DIY_GOOSE_VERSIONS and
# install every version in the list under $InstallRoot/goose/<version>/.
# Upstream only ships x86_64 Windows. Under WoA we install the x86_64 build
# anyway, which Windows-on-ARM runs through the x64 emulator. The Nix shim
# `goose-local` simply runs `goose`, so our .cmd shim does the same.
# Per-version SHA lookup:
#   GOOSE_SHA256_<VER-with-underscores>_X86_64_PC_WINDOWS_MSVC
# The un-versioned GOOSE_SHA256_X86_64_PC_WINDOWS_MSVC key is accepted for
# the singular pin only (legacy pre-M2x fallback).
if ($gooseVersions.Count -gt 0) {
  $gooseAsset = "goose-x86_64-pc-windows-msvc.zip"
  $legacyGooseShaKey = "GOOSE_SHA256_X86_64_PC_WINDOWS_MSVC"
  foreach ($ver in $gooseVersions) {
    if ([string]::IsNullOrWhiteSpace($ver)) { continue }
    $verDir = Join-Path $InstallRoot "goose\$ver"
    Ensure-Dir $verDir
    $verUnderscored = $ver.Replace(".", "_").Replace("-", "_")
    $perVerShaKey = "GOOSE_SHA256_${verUnderscored}_X86_64_PC_WINDOWS_MSVC"
    $shaKey = $null
    if ($versions.ContainsKey($perVerShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$perVerShaKey])) {
      $shaKey = $perVerShaKey
    } elseif ($ver -eq $gooseVersion -and $versions.ContainsKey($legacyGooseShaKey) -and -not [string]::IsNullOrWhiteSpace($versions[$legacyGooseShaKey])) {
      $shaKey = $legacyGooseShaKey
    } else {
      throw "Missing SHA256 for goose ${ver}: expected '$perVerShaKey' in toolchain-versions.env (legacy key '$legacyGooseShaKey' is only accepted when the version equals DIY_GOOSE_VERSION=$gooseVersion)."
    }
    $gooseUrl = "https://github.com/block/goose/releases/download/v$ver/$gooseAsset"
    $gooseExe = Join-Path $verDir "goose-package\goose.exe"
    $gooseSha = Get-RequiredSha256 -Versions $versions -Key $shaKey
    Install-ZipAsset -Url $gooseUrl -Sha256 $gooseSha -Label "goose $ver ($gooseAsset)" -DestDir $verDir -SentinelExe $gooseExe
    if (-not (Test-Path $gooseExe)) {
      throw "goose.exe not found at $gooseExe after goose sync (version $ver)."
    }
    Write-Host "goose $ver installed at $verDir"
    if ($ver -eq $gooseVersion) {
      Install-ExeShim -ShimName "goose" -TargetExe $gooseExe
      Install-ExeShim -ShimName "goose-local" -TargetExe $gooseExe
    }
  }
}

# -- npm-distributed agents (gemini, qwen, copilot, amp) ------------------
# M2x: install every rolling-window version into its own worktree-local
# npm prefix at $InstallRoot/<tool>/<version>/. Follows the same pattern as
# claude-code-acp above: a pinned package.json, `npm install --ignore-scripts`,
# then a .cmd shim that invokes node on the resolved bin. The singular
# DIY_<TOOL>_VERSION pin drives which install dir gets the `<tool>.cmd`
# shim in <customToolsDir>; extra versions land as siblings so the M4x test
# matrix can iterate them via explicit paths.
function Install-NpmAgentVersions {
  param(
    [string]$ToolSlug,      # e.g. "gemini"
    [string]$PackageName,   # e.g. "@google/gemini-cli"
    [string]$SingularPin,   # DIY_<TOOL>_VERSION
    [string[]]$Versions,    # DIY_<TOOL>_VERSIONS (plural, includes singular)
    [string[]]$ShimNames,   # e.g. @("gemini") or @("copilot")
    # Optional: for a loader package whose published `bin` is a NATIVE
    # executable placed by a postinstall script rather than a JS entry point.
    # We install with --ignore-scripts (deterministically, like every other
    # entry here), so that postinstall never runs and the published `bin` is
    # left as the package's error stub. Naming the per-platform package and the
    # binary inside it lets the shim point at the real executable instead.
    # Currently only `amp` (@ampcode/cli -> @ampcode/cli-win32-x64/amp.exe);
    # `copilot`'s loader is a JS file that resolves its own native dependency at
    # RUN time, so it needs none of this.
    [string]$NativeBinPackage,
    [string]$NativeBinName,
    [string]$NpmCmdPath,    # $npmCmd from outer scope
    [string]$InstallRootPath,
    [string]$CustomToolsBin,
    [string]$NodeExePath
  )
  if ($Versions.Count -eq 0) { return }
  if (-not (Test-Path $NpmCmdPath)) {
    throw "npm.cmd not found at $NpmCmdPath while installing $ToolSlug versions."
  }
  foreach ($ver in $Versions) {
    if ([string]::IsNullOrWhiteSpace($ver)) { continue }
    $verDir = Join-Path $InstallRootPath (Join-Path $ToolSlug $ver)
    Ensure-Dir $verDir
    $nodeModules = Join-Path $verDir "node_modules"
    $pkgJsonPath = Join-Path $verDir "package.json"
    # Locate the installed package's package.json so we can resolve its `bin`.
    # Package name may be scoped (@scope/name); split on the first '/' for the
    # node_modules directory layout.
    $installedPkgDir = Join-Path $nodeModules $PackageName.Replace('/', [IO.Path]::DirectorySeparatorChar)
    $installedPkgJson = Join-Path $installedPkgDir "package.json"
    if ($Force -or -not (Test-Path $installedPkgJson)) {
      $pkgJson = "{`n  `"name`": `"diy-$ToolSlug-$ver`",`n  `"version`": `"0.0.0`",`n  `"private`": true,`n  `"dependencies`": {`n    `"$PackageName`": `"$ver`"`n  }`n}`n"
      [System.IO.File]::WriteAllText($pkgJsonPath, $pkgJson, [System.Text.Encoding]::ASCII)
      & $NpmCmdPath install --prefix $verDir --no-audit --no-fund --ignore-scripts
      if ($LASTEXITCODE -ne 0) {
        throw "npm install $PackageName@$ver failed under $verDir (exit code $LASTEXITCODE)."
      }
    }
    if (-not (Test-Path $installedPkgJson)) {
      throw "$ToolSlug package $PackageName@$ver did not land at $installedPkgDir."
    }
    # A loader whose `bin` is a native executable: shim the per-platform
    # binary directly and skip the node-wrapper path entirely.
    if (-not [string]::IsNullOrWhiteSpace($NativeBinPackage)) {
      $nativePkgDir = Join-Path $nodeModules $NativeBinPackage.Replace('/', [IO.Path]::DirectorySeparatorChar)
      $nativeExe = Join-Path $nativePkgDir $NativeBinName
      if (-not (Test-Path $nativeExe)) {
        throw "$ToolSlug ${ver}: native binary $NativeBinName not found at $nativeExe. The per-platform package '$NativeBinPackage' is an optional dependency of $PackageName; check that this host's platform is one it publishes."
      }
      Write-Host "$ToolSlug $ver installed at $verDir (native bin: $NativeBinPackage/$NativeBinName)"
      if ($ver -eq $SingularPin) {
        foreach ($sh in $ShimNames) {
          Install-ExeShim -ShimName $sh -TargetExe $nativeExe
        }
      }
      continue
    }
    # Resolve the `bin` entry from the installed package.json. The field can
    # be a scalar (single bin same name as package) or an object mapping
    # shim-name -> relative script path. When it's an object with multiple
    # entries, we use the first ShimName from $ShimNames as the lookup key,
    # falling back to the package's short name.
    $binRel = $null
    try {
      $meta = Get-Content -Raw -Path $installedPkgJson | ConvertFrom-Json
      $bin = $meta.bin
      if ($bin -is [string]) {
        $binRel = $bin
      } elseif ($bin) {
        # Try each requested shim name; fall back to package short-name key.
        foreach ($sh in $ShimNames) {
          if ($bin.PSObject.Properties[$sh]) {
            $binRel = $bin.$sh
            break
          }
        }
        if (-not $binRel) {
          $shortName = ($PackageName -split "/")[-1]
          if ($bin.PSObject.Properties[$shortName]) {
            $binRel = $bin.$shortName
          }
        }
      }
    } catch {
      throw "Failed to parse $installedPkgJson while installing $ToolSlug ${ver}: $($_.Exception.Message)"
    }
    if ([string]::IsNullOrWhiteSpace($binRel)) {
      throw "No `bin` entry found in $installedPkgJson for $ToolSlug $ver."
    }
    $binAbs = Join-Path $installedPkgDir $binRel
    if (-not (Test-Path $binAbs)) {
      throw "Resolved bin script does not exist: $binAbs (from $installedPkgJson)."
    }
    Write-Host "$ToolSlug $ver installed at $verDir (bin: $binRel)"
    if ($ver -eq $SingularPin) {
      # Emit a .cmd shim that invokes node on the resolved bin. Copies the
      # claude-code-acp pattern above: node <bin.js> %* to preserve exit codes
      # and quoted arg forwarding.
      $shimContent = "@echo off`r`ncall `"$NodeExePath`" `"$binAbs`" %*`r`n"
      foreach ($sh in $ShimNames) {
        $shimPath = Join-Path $CustomToolsBin ($sh + ".cmd")
        [System.IO.File]::WriteAllText($shimPath, $shimContent, [System.Text.Encoding]::ASCII)
        # Purge any stale .exe shim from a previous native install.
        $staleExe = Join-Path $CustomToolsBin ($sh + ".exe")
        if (Test-Path $staleExe) { Remove-Item -LiteralPath $staleExe -Force }
      }
    }
  }
}

Install-NpmAgentVersions -ToolSlug "gemini" -PackageName "@google/gemini-cli" `
  -SingularPin $geminiVersion -Versions $geminiVersions `
  -ShimNames @("gemini") `
  -NpmCmdPath $npmCmd -InstallRootPath $InstallRoot `
  -CustomToolsBin $customToolsBinDir -NodeExePath $nodeExe

Install-NpmAgentVersions -ToolSlug "qwen" -PackageName "@qwen-code/qwen-code" `
  -SingularPin $qwenVersion -Versions $qwenVersions `
  -ShimNames @("qwen", "qwen-code") `
  -NpmCmdPath $npmCmd -InstallRootPath $InstallRoot `
  -CustomToolsBin $customToolsBinDir -NodeExePath $nodeExe

Install-NpmAgentVersions -ToolSlug "copilot" -PackageName "@github/copilot" `
  -SingularPin $copilotVersion -Versions $copilotVersions `
  -ShimNames @("copilot") `
  -NpmCmdPath $npmCmd -InstallRootPath $InstallRoot `
  -CustomToolsBin $customToolsBinDir -NodeExePath $nodeExe

# amp is npm-distributed like the three above, but its loader package's `bin`
# is a native `amp.exe` that a postinstall script hard-links in from the
# per-platform optional dependency. Every install here runs --ignore-scripts,
# so that postinstall does not run and the published `bin/amp.exe` stays the
# 141-byte error stub the package ships ("Amp native binary not installed").
# Naming the platform package makes the shim point at the real 106 MB
# executable, which is self-contained and needs nothing else from the tree.
Install-NpmAgentVersions -ToolSlug "amp" -PackageName "@ampcode/cli" `
  -SingularPin $ampVersion -Versions $ampVersions `
  -ShimNames @("amp") `
  -NativeBinPackage "@ampcode/cli-win32-x64" -NativeBinName "amp.exe" `
  -NpmCmdPath $npmCmd -InstallRootPath $InstallRoot `
  -CustomToolsBin $customToolsBinDir -NodeExePath $nodeExe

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
Write-Host "tmux: $tmuxVersion (libevent $tmuxLibeventVersion, ncurses $tmuxNcursesVersion)"
Write-Host "WiX toolset: $wixVersion"
if (-not [string]::IsNullOrWhiteSpace($piperVersion)) {
  Write-Host "Piper TTS runtime: $piperVersion"
}
Write-Host "MSVC Tools: $msvcToolsVersion"
Write-Host "Windows SDK: $windowsSdkVersion"
Write-Host "Node hooks: cspell=$cspellVersion markdownlint-cli2=$markdownlintCli2Version prettier=$prettierVersion"
Write-Host "Rust hooks: cargo-sort=$cargoSortVersion taplo-cli=$taploCliVersion nixpkgs-fmt-rnix=$nixpkgsFmtRnixVersion"
Write-Host "Standalone hooks: shfmt=$shfmtVersion addlicense=$addlicenseVersion"
if (-not [string]::IsNullOrWhiteSpace($winfspVersion)) {
  Write-Host "WinFsp: $winfspVersion"
}
if (-not [string]::IsNullOrWhiteSpace($postgresqlVersion)) {
  Write-Host "PostgreSQL: $postgresqlVersion"
}
Write-Host "AI agents: opencode=$opencodeVersion codex=$codexVersion codex-acp=$codexAcpVersion claude-code=$claudeCodeVersion claude-code-acp=$claudeCodeAcpVersion goose=$gooseVersion gemini=$geminiVersion qwen=$qwenVersion copilot=$copilotVersion amp=$ampVersion"
Write-Host "codex versions (M2 rolling window): $($codexVersions -join ', ')"
Write-Host "claude-code versions (M2 rolling window): $($claudeCodeVersions -join ', ')"
Write-Host "goose versions (M2x rolling window): $($gooseVersions -join ', ')"
Write-Host "opencode versions (M2x rolling window): $($opencodeVersions -join ', ')"
Write-Host "gemini versions (M2x rolling window): $($geminiVersions -join ', ')"
Write-Host "qwen versions (M2x rolling window): $($qwenVersions -join ', ')"
Write-Host "copilot versions (M2x rolling window): $($copilotVersions -join ', ')"
Write-Host "amp versions (M2x rolling window): $($ampVersions -join ', ')"
if (-not [string]::IsNullOrWhiteSpace($mingwGccVersion)) {
  Write-Host "MinGW gcc (bench-nim): $mingwGccVersion"
}
if (-not [string]::IsNullOrWhiteSpace($ninjaVersion)) {
  Write-Host "Ninja (bench-llvm-subset / bench-chromium): $ninjaVersion"
}
if (-not [string]::IsNullOrWhiteSpace($depotToolsCommit)) {
  Write-Host "depot_tools (bench-chromium): $depotToolsCommit"
}
