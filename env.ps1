param(
  [switch]$Sync,
  [switch]$Gc,
  [Parameter(ValueFromRemainingArguments = $true)]
  [string[]]$Command
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$envScriptsDir = Join-Path $repoRoot "scripts\windows-devenv"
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

function Test-IsAdmin {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-Object Security.Principal.WindowsPrincipal($identity)
  return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Ensure-VisualStudioBuildTools {
  param([string]$VswherePath)
  if (-not [string]::IsNullOrWhiteSpace($VswherePath) -and (Test-Path $VswherePath)) {
    return
  }

  $winget = Get-Command "winget.exe" -ErrorAction SilentlyContinue
  if (-not $winget) {
    Write-Host "Visual Studio Build Tools are missing (vswhere.exe not found) and winget.exe is unavailable."
    Write-Host "Install Build Tools 2022 manually, or run in an elevated shell:"
    Write-Host "  winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget"
    throw "Missing Visual Studio Build Tools."
  }

  $wingetArgs = @("install", "--id", "Microsoft.VisualStudio.2022.BuildTools", "-e", "--source", "winget")
  if (-not (Test-IsAdmin)) {
    Write-Host "Visual Studio Build Tools are missing. Installing via winget (requesting elevation)..."
    $proc = Start-Process -FilePath $winget.Source -ArgumentList $wingetArgs -Wait -PassThru -Verb RunAs
    if ($proc.ExitCode -ne 0) {
      throw "winget failed to install Visual Studio Build Tools (exit code $($proc.ExitCode))."
    }
  } else {
    Write-Host "Installing Visual Studio Build Tools 2022 via winget (elevated)."
    & $winget.Source @wingetArgs
    if ($LASTEXITCODE -ne 0) {
      throw "winget failed to install Visual Studio Build Tools (exit code $LASTEXITCODE)."
    }
  }

  $postInstall = Get-VswherePath
  if ([string]::IsNullOrWhiteSpace($postInstall) -or -not (Test-Path $postInstall)) {
    throw "Visual Studio Build Tools install did not produce vswhere.exe. Please open Visual Studio Installer and ensure Build Tools are installed."
  }
}

function Get-VsRequiredComponents {
  param([string]$HostArch)
  # Only require VCTools workload and VC.Tools component via vswhere.
  # Windows SDK availability is verified by directory check, since the SDK
  # may be installed independently (e.g., on CI runners).
  $requires = @("Microsoft.VisualStudio.Workload.VCTools")
  if ($HostArch -eq "arm64") {
    $requires += "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
  } else {
    $requires += "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
  }
  return $requires
}

function Ensure-VisualStudioComponents {
  param([string[]]$RequiresComponents)
  $vswherePath = Get-VswherePath
  if ([string]::IsNullOrWhiteSpace($vswherePath) -or -not (Test-Path $vswherePath)) {
    throw "vswhere.exe not found while ensuring Visual Studio components."
  }

  # Use a strict component-filtered query (no fallback) to decide whether the
  # required components are actually installed.  Get-VsInstallCandidates has a
  # fallback that returns ALL installations even when the component query fails,
  # which would cause this function to return early without installing anything.
  $json = & $vswherePath -products * -requires @($RequiresComponents) -format json 2>$null
  if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($json)) {
    try {
      $result = $json | ConvertFrom-Json
      if ($result -and $result.Count -gt 0) {
        return
      }
    } catch {}
  }

  $allJson = & $vswherePath -products * -format json
  if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($allJson)) {
    throw "vswhere failed to enumerate Visual Studio installations."
  }
  try {
    $allInstalls = $allJson | ConvertFrom-Json
  } catch {
    throw "Failed to parse vswhere output as JSON."
  }
  if (-not $allInstalls) {
    throw "No Visual Studio installations found to modify."
  }

  $buildToolsInstall = $allInstalls | Where-Object { $_.productId -eq "Microsoft.VisualStudio.Product.BuildTools" } | Select-Object -First 1
  if (-not $buildToolsInstall) {
    Ensure-VisualStudioBuildTools -VswherePath $vswherePath
    $allJson = & $vswherePath -products * -format json
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($allJson)) {
      throw "vswhere failed to enumerate Visual Studio installations after Build Tools install."
    }
    $allInstalls = $allJson | ConvertFrom-Json
    $buildToolsInstall = $allInstalls | Where-Object { $_.productId -eq "Microsoft.VisualStudio.Product.BuildTools" } | Select-Object -First 1
  }

  $installPath = $buildToolsInstall.installationPath
  if ([string]::IsNullOrWhiteSpace($installPath)) {
    $installPath = $allInstalls[0].installationPath
  }
  if ([string]::IsNullOrWhiteSpace($installPath)) {
    throw "Visual Studio installation path not found for component modification."
  }

  $programFilesX86 = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)
  $vsInstaller = Join-Path $programFilesX86 "Microsoft Visual Studio\Installer\vs_installer.exe"
  if (-not (Test-Path $vsInstaller)) {
    throw "Visual Studio Installer not found at $vsInstaller. Please install required components manually."
  }

  $argList = @("modify", "--installPath", "`"$installPath`"", "--passive", "--norestart", "--includeRecommended")
  foreach ($comp in $RequiresComponents) {
    $argList += @("--add", $comp)
  }
  if (-not (Test-IsAdmin)) {
    Write-Host "Required Visual Studio components are missing. Installing (requesting elevation)..."
    Write-Host ("Required components: {0}" -f ($RequiresComponents -join ", "))
    $proc = Start-Process -FilePath $vsInstaller -ArgumentList $argList -Wait -PassThru -Verb RunAs
    if ($proc.ExitCode -ne 0) {
      throw "Visual Studio Installer failed to add required components (exit code $($proc.ExitCode)). Check the Visual Studio Installer UI. Required components: $($RequiresComponents -join ', ')"
    }
  } else {
    Write-Host "Adding required Visual Studio components via installer."
    $proc = Start-Process -FilePath $vsInstaller -ArgumentList $argList -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
      throw "Visual Studio Installer failed to add required components (exit code $($proc.ExitCode)). Check the Visual Studio Installer UI. Required components: $($RequiresComponents -join ', ')"
    }
  }
}

function Get-LlvmTargetTriple {
  param([string]$HostArch)
  if ($HostArch -eq "arm64") { return "aarch64-pc-windows-msvc" }
  if ($HostArch -eq "x64") { return "x86_64-pc-windows-msvc" }
  throw "Unsupported host architecture for LLVM target mapping: $HostArch"
}

function Resolve-LlvmDir {
  param(
    [string]$LlvmRoot,
    [string]$LlvmVersion,
    [string]$HostArch
  )
  $targetTriple = Get-LlvmTargetTriple -HostArch $HostArch
  $expected = Join-Path $LlvmRoot "clang+llvm-$LlvmVersion-$targetTriple"
  if (Test-Path $expected) {
    return Get-Item $expected
  }
  $matches = Get-ChildItem -Directory -Path $LlvmRoot -Filter "clang+llvm-$LlvmVersion-*" -ErrorAction SilentlyContinue
  if (-not $matches) {
    return $null
  }
  if ($matches.Count -eq 1) {
    return $matches[0]
  }
  $matchList = ($matches | Sort-Object Name | Select-Object -ExpandProperty Name) -join ", "
  throw "Multiple LLVM directories found under ${LlvmRoot}: $matchList. Expected clang+llvm-$LlvmVersion-$targetTriple."
}

function Resolve-ToolExe {
  param(
    [string]$Root,
    [string]$ExpectedSubdir,
    [string]$ExeName,
    [string]$Label
  )
  $expectedRoot = if ([string]::IsNullOrWhiteSpace($ExpectedSubdir)) { $Root } else { Join-Path $Root $ExpectedSubdir }
  if (Test-Path $expectedRoot) {
    $exe = Get-ChildItem -Path $expectedRoot -Filter $ExeName -Recurse -File -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($exe) {
      return $exe
    }
  }
  $matches = Get-ChildItem -Path $Root -Filter $ExeName -Recurse -File -ErrorAction SilentlyContinue
  if (-not $matches) {
    return $null
  }
  if ($matches.Count -eq 1) {
    return $matches[0]
  }
  $matchList = ($matches | Sort-Object FullName | Select-Object -ExpandProperty FullName) -join "; "
  throw "Multiple $Label executables found under ${Root}: $matchList. Expected $ExeName under $expectedRoot."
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

  # Fall back to finding any VS installation (components may be present
  # on disk even when vswhere doesn't report them via -requires)
  Write-Host "WARNING: vswhere component query returned no results; falling back to all installations."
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
    [string]$LlvmBinDir,
    [string]$MsvcToolsVersion,
    [string]$WindowsSdkVersion
  )

  $targetArch = Get-HostArch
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
  $vcBin = Join-Path $vcRoot "bin\Host$targetArch\$targetArch"
  $vcInclude = Join-Path $vcRoot "include"
  $vcLib = Join-Path $vcRoot "lib\$targetArch"
  if (-not (Test-Path (Join-Path $vcBin "link.exe"))) {
    if ($targetArch -eq "x64") {
      $fallbackVcBin = Join-Path $vcRoot "bin\Hostx86\x64"
      if (Test-Path (Join-Path $fallbackVcBin "link.exe")) {
        $vcBin = $fallbackVcBin
      } else {
        throw "MSVC linker not found at $vcBin\\link.exe or $fallbackVcBin\\link.exe."
      }
    } else {
      throw "MSVC linker not found at $vcBin\\link.exe."
    }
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

  # Add VS-bundled CMake to PATH so native builds (e.g. whisper-rs-sys) can find it.
  $vsCmakeBin = Join-Path $vsInstallPath "Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
  if (Test-Path (Join-Path $vsCmakeBin "cmake.exe")) {
    $env:PATH = "$LlvmBinDir;$vcBin;$vsCmakeBin;$env:PATH"
  } else {
    $env:PATH = "$LlvmBinDir;$vcBin;$env:PATH"
  }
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

function Resolve-BashCommand {
  # Prefer Git Bash before falling back to anything PATH offers. On modern
  # Windows installs, `Get-Command bash.exe` very often resolves to the WSL
  # launcher at `C:\Windows\System32\bash.exe` (registered as an App
  # Execution Alias). If WSL has no installed distribution that launcher
  # exits with "Windows Subsystem for Linux has no installed distributions",
  # which would silently break every recipe in this dev env that relies on
  # POSIX tools (`rm -rf`, `cp`, etc.) routed through bash.
  $git = Get-Command git.exe -ErrorAction SilentlyContinue
  if ($git) {
    $gitCmdDir = Split-Path -Parent $git.Source
    $gitRoot = Split-Path -Parent $gitCmdDir
    foreach ($candidate in @(
      (Join-Path $gitRoot "bin\bash.exe"),
      (Join-Path $gitRoot "usr\bin\bash.exe")
    )) {
      if (Test-Path $candidate) {
        return $candidate
      }
    }
  }

  # Fall back to PATH lookup, but skip the WSL launcher even if it is the
  # first bash.exe encountered - using it would route every command into a
  # broken WSL and surface "no installed distributions" instead of running
  # the recipe.
  $systemRoot = $env:SystemRoot
  if ([string]::IsNullOrWhiteSpace($systemRoot)) {
    $systemRoot = "C:\Windows"
  }
  $wslBash = (Join-Path $systemRoot "System32\bash.exe")
  foreach ($candidate in (Get-Command bash.exe -All -ErrorAction SilentlyContinue)) {
    if ([string]::Equals($candidate.Source, $wslBash, [System.StringComparison]::OrdinalIgnoreCase)) {
      continue
    }
    return $candidate.Source
  }

  return $null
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
$tmuxVersion = $versions["DIY_TMUX_VERSION"]
$tmuxLibeventVersion = $versions["DIY_TMUX_LIBEVENT_VERSION"]
$tmuxNcursesVersion = $versions["DIY_TMUX_NCURSES_VERSION"]
$wixVersion = $versions["DIY_WIX_VERSION"]
$piperVersion = $versions["DIY_PIPER_VERSION"]
$mailpitVersion = $versions["DIY_MAILPIT_VERSION"]
$ergoVersion = $versions["DIY_ERGO_VERSION"]
$postgresqlVersion = $versions["DIY_POSTGRESQL_VERSION"]
$dendriteVersion = $versions["DIY_DENDRITE_VERSION"]
$mingwGccVersion = $versions["DIY_MINGW_GCC_VERSION"]
$msvcToolsVersion = $versions["WINDOWS_VCTOOLS_VERSION"]
$windowsSdkVersion = $versions["WINDOWS_SDK_VERSION"]
$opencodeVersion = $versions["DIY_OPENCODE_VERSION"]
$codexVersion = $versions["DIY_CODEX_VERSION"]
$codexAcpVersion = $versions["DIY_CODEX_ACP_VERSION"]
$claudeCodeVersion = $versions["DIY_CLAUDE_CODE_VERSION"]
$claudeCodeAcpVersion = $versions["DIY_CLAUDE_CODE_ACP_VERSION"]
$gooseVersion = $versions["DIY_GOOSE_VERSION"]
$geminiVersion = $versions["DIY_GEMINI_VERSION"]
$qwenVersion = $versions["DIY_QWEN_VERSION"]
$copilotVersion = $versions["DIY_COPILOT_VERSION"]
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
$tmuxBinDir = Join-Path $InstallRoot "tmux\$tmuxVersion-libevent$tmuxLibeventVersion-ncurses$tmuxNcursesVersion\bin"
$tmuxExe = Join-Path $tmuxBinDir "tmux.exe"
# WiX toolset: the 7z archive extracts flat, so $wixBinDir *is* the install
# directory; candle.exe / light.exe sit directly under it.
$wixBinDir = Join-Path $InstallRoot "wix\$wixVersion"
$wixCandleExe = Join-Path $wixBinDir "candle.exe"
$wixLightExe = Join-Path $wixBinDir "light.exe"
# Piper TTS Windows runtime: piper.exe and its DLLs are flattened into this
# directory; an extension-less `piper` copy lives alongside so PATH lookups
# for the literal name `piper` (ah-voice find_on_path / the real-models test)
# resolve. Exposed on PATH so crates/ah-voice's real audio tests run.
$piperBinDir = if (-not [string]::IsNullOrWhiteSpace($piperVersion)) { Join-Path $InstallRoot "piper\$piperVersion" } else { $null }
$piperExe = if ($piperBinDir) { Join-Path $piperBinDir "piper.exe" } else { $null }
$piperMarker = if ($piperBinDir) { Join-Path $piperBinDir "piper" } else { $null }
# Mailpit + ergo: Email-Channel and IRC-Channel test fixtures spawn these as
# subprocesses (see `crates/ah-rest-server/tests/{email,irc}_fixtures/mod.rs`).
# Mirrors `nix/devshell.nix` `pkgs.mailpit` / `pkgs.ergochat`.
$mailpitBinDir = if (-not [string]::IsNullOrWhiteSpace($mailpitVersion)) { Join-Path $InstallRoot "mailpit\$mailpitVersion" } else { $null }
$mailpitExe = if ($mailpitBinDir) { Join-Path $mailpitBinDir "mailpit.exe" } else { $null }
$ergoBinDir = if (-not [string]::IsNullOrWhiteSpace($ergoVersion)) { Join-Path $InstallRoot "ergo\$ergoVersion" } else { $null }
$ergoExe = if ($ergoBinDir) { Join-Path $ergoBinDir "ergo.exe" } else { $null }
# PostgreSQL: the multi-tenant dev mode needs `psql`, and the PostgreSQL cases
# in `crates/ah-local-db/tests/tenant_to_org_migration.rs` stand up an
# ephemeral cluster via `initdb` / `pg_ctl` / `createdb`. The EnterpriseDB
# binary zip keeps its own `pgsql\` prefix, so `bin` stays a sibling of
# `share` - which is what the server expects when resolving its share tree
# relative to the executable. Mirrors `nix/devshell.nix` `pkgs.postgresql_16`.
$postgresqlBinDir = if (-not [string]::IsNullOrWhiteSpace($postgresqlVersion)) { Join-Path $InstallRoot "postgresql\$postgresqlVersion\pgsql\bin" } else { $null }
$postgresqlExeNames = @("initdb.exe", "pg_ctl.exe", "psql.exe", "createdb.exe")
$initdbExe = if ($postgresqlBinDir) { Join-Path $postgresqlBinDir "initdb.exe" } else { $null }
$dendriteBinDir = if (-not [string]::IsNullOrWhiteSpace($dendriteVersion)) { Join-Path $InstallRoot "dendrite\$dendriteVersion" } else { $null }
$dendriteExe = if ($dendriteBinDir) { Join-Path $dendriteBinDir "dendrite.exe" } else { $null }
$dendriteGenerateKeysExe = if ($dendriteBinDir) { Join-Path $dendriteBinDir "generate-keys.exe" } else { $null }
$dendriteGenerateConfigExe = if ($dendriteBinDir) { Join-Path $dendriteBinDir "generate-config.exe" } else { $null }
# MinGW gcc (bench-nim, llvm-subset, chromium). The DIY shim under
# $customToolsDir copies just gcc.exe out of mingw64/bin without bringing
# its libexec siblings, so the shim cannot spawn cc1. Surface the real
# install dir on PATH (ahead of $customToolsDir) so gcc resolves to the
# full mingw-gcc install with cc1.exe reachable via the standard
# libexec/gcc/... relative search.
$mingwGccBinDir = if (-not [string]::IsNullOrWhiteSpace($mingwGccVersion)) { Join-Path $InstallRoot "mingw-gcc\$mingwGccVersion\mingw64\bin" } else { $null }
$mingwGccExe = if ($mingwGccBinDir) { Join-Path $mingwGccBinDir "gcc.exe" } else { $null }
$nodeToolsDir = Join-Path $worktreeEnvDir "node-tools"
$customToolsDir = Join-Path $InstallRoot "bin"
$hostArch = Get-HostArch
$nodeTarget = if ($hostArch -eq "arm64") { "win-arm64" } else { "win-x64" }
$nodeDir = Join-Path $nodeRoot "node-v$nodeVersion-$nodeTarget"
$yarnCmd = Join-Path $nodeDir "yarn.cmd"
$clangDir = Resolve-LlvmDir -LlvmRoot $llvmRoot -LlvmVersion $llvmVersion -HostArch $hostArch
$neovimDirName = if ($hostArch -eq "arm64") { "nvim-win-arm64" } else { "nvim-win64" }
$neovimExe = Resolve-ToolExe -Root $neovimRoot -ExpectedSubdir $neovimDirName -ExeName "nvim.exe" -Label "Neovim"
$windowsTerminalDirName = "Microsoft.WindowsTerminal_$windowsTerminalVersion" + ($(if ($hostArch -eq "arm64") { "_arm64" } else { "_x64" }))
$wtExe = Resolve-ToolExe -Root $windowsTerminalRoot -ExpectedSubdir $windowsTerminalDirName -ExeName "wt.exe" -Label "Windows Terminal"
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
$shfmtExe = Join-Path $customToolsDir "shfmt.exe"
$addlicenseExe = Join-Path $customToolsDir "addlicense.exe"
$pythonRuntimeTarget = if ($hostArch -eq "arm64") { $pythonRuntimeArm64 } else { $pythonRuntimeX64 }
$pythonExe = Join-Path $pythonRoot "cpython-$pythonVersion-$pythonRuntimeTarget\\python.exe"

# AI coding-agent shims live under $customToolsDir (already on PATH).
# Sentinel paths used to decide whether to trigger windows-diy-sync.ps1.
# Native-binary agents (opencode, codex, codex-acp, claude, goose) live as
# real `.exe` files so `Command::new(name)` from Rust spawns them as the
# direct child without a cmd.exe interposer - see Install-ExeShim in
# windows-diy-sync.ps1 for why this matters for test cleanup. Only the
# Node-based claude-code-acp wrapper still goes through a `.cmd` shim
# (it has to call node.exe with the script path).
$opencodeShim = Join-Path $customToolsDir "opencode-local.exe"
$codexShim = Join-Path $customToolsDir "codex.exe"
$codexAcpShim = Join-Path $customToolsDir "codex-acp.exe"
$claudeShim = Join-Path $customToolsDir "claude.exe"
$claudeCodeAcpShim = Join-Path $customToolsDir "claude-code-acp.cmd"
$gooseShim = Join-Path $customToolsDir "goose-local.exe"

# WinFsp detection (installed by MSI to Program Files)
$winfspVersion = $versions["DIY_WINFSP_VERSION"]
$winfspInstalled = $false
$winfspBinDir = $null
if (-not [string]::IsNullOrWhiteSpace($winfspVersion)) {
  foreach ($candidate in @(
    (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "WinFsp"),
    (Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)) "WinFsp")
  )) {
    $candidateBin = Join-Path $candidate "bin"
    if (Test-Path $candidateBin) {
      $winfspInstalled = $true
      $winfspBinDir = $candidateBin
      break
    }
  }
}

$vswherePath = Get-VswherePath
Ensure-VisualStudioBuildTools -VswherePath $vswherePath
$vsRequires = Get-VsRequiredComponents -HostArch $hostArch
Ensure-VisualStudioComponents -RequiresComponents $vsRequires

$piperNeedsSync = ($piperBinDir -ne $null) -and ((-not (Test-Path $piperExe)) -or (-not (Test-Path $piperMarker)))
$postgresqlNeedsSync = ($postgresqlBinDir -ne $null) -and (-not (Test-Path $initdbExe))
if ($Sync -or $piperNeedsSync -or $postgresqlNeedsSync -or -not (Test-Path (Join-Path $cargoBin "rustc.exe")) -or -not (Test-Path $nodeExe) -or -not (Test-Path $yarnCmd) -or -not (Test-Path $pythonExe) -or -not (Test-Path $pythonToolsPython) -or -not $clangDir -or -not (Test-Path (Join-Path $jqDir "jq.exe")) -or -not (Test-Path (Join-Path $prekDir "prek.exe")) -or -not $neovimExe -or -not (Test-Path $neovimExe) -or -not $wtExe -or -not (Test-Path $wtExe) -or -not (Test-Path $tmuxExe) -or -not (Test-Path $wixCandleExe) -or -not (Test-Path $wixLightExe) -or -not (Test-Path $cspellCmd) -or -not (Test-Path $markdownlintCmd) -or -not (Test-Path $prettierCmd) -or -not (Test-Path $justExe) -or -not (Test-Path $nextestExe) -or -not (Test-Path $cargoSortExe) -or -not (Test-Path $taploExe) -or -not (Test-Path $nixpkgsFmtRnixExe) -or -not (Test-Path $shfmtExe) -or -not (Test-Path $addlicenseExe) -or -not $winfspInstalled -or -not (Test-Path $opencodeShim) -or -not (Test-Path $codexShim) -or -not (Test-Path $codexAcpShim) -or -not (Test-Path $claudeShim) -or -not (Test-Path $claudeCodeAcpShim) -or -not (Test-Path $gooseShim)) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-sync.ps1") -InstallRoot $InstallRoot
  $nodeDir = Join-Path $nodeRoot "node-v$nodeVersion-$nodeTarget"
  $yarnCmd = Join-Path $nodeDir "yarn.cmd"
  $nodeExe = Join-Path $nodeDir "node.exe"
  $clangDir = Resolve-LlvmDir -LlvmRoot $llvmRoot -LlvmVersion $llvmVersion -HostArch $hostArch
  $neovimExe = Resolve-ToolExe -Root $neovimRoot -ExpectedSubdir $neovimDirName -ExeName "nvim.exe" -Label "Neovim"
  $wtExe = Resolve-ToolExe -Root $windowsTerminalRoot -ExpectedSubdir $windowsTerminalDirName -ExeName "wt.exe" -Label "Windows Terminal"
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
if (-not (Test-Path $tmuxExe)) {
  throw "tmux $tmuxVersion not found at $tmuxExe. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $wixCandleExe) -or -not (Test-Path $wixLightExe)) {
  throw "WiX toolset $wixVersion not found under $wixBinDir (candle.exe/light.exe). Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if ($piperBinDir -and ((-not (Test-Path $piperExe)) -or (-not (Test-Path $piperMarker)))) {
  throw "Piper TTS runtime $piperVersion not found under $piperBinDir (piper.exe/piper). Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if ($mailpitBinDir -and -not (Test-Path $mailpitExe)) {
  throw "mailpit $mailpitVersion not found at $mailpitExe. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if ($ergoBinDir -and -not (Test-Path $ergoExe)) {
  throw "ergo $ergoVersion not found at $ergoExe. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if ($postgresqlBinDir) {
  foreach ($exe in $postgresqlExeNames) {
    if (-not (Test-Path (Join-Path $postgresqlBinDir $exe))) {
      throw "PostgreSQL $postgresqlVersion missing $exe under $postgresqlBinDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
    }
  }
}
if ($dendriteBinDir) {
  foreach ($exe in @($dendriteExe, $dendriteGenerateKeysExe, $dendriteGenerateConfigExe)) {
    if (-not (Test-Path $exe)) {
      throw "dendrite $dendriteVersion missing $exe. Run scripts/windows-devenv/windows-diy-sync.ps1."
    }
  }
}
if ($mingwGccBinDir -and -not (Test-Path $mingwGccExe)) {
  throw "MinGW gcc $mingwGccVersion not found at $mingwGccExe. Run scripts/windows-devenv/windows-diy-sync.ps1."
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
if (-not (Test-Path $cargoSortExe) -or -not (Test-Path $taploExe) -or -not (Test-Path $nixpkgsFmtRnixExe)) {
  throw "Cargo hook tools not found under $cargoBin. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
if (-not (Test-Path $shfmtExe) -or -not (Test-Path $addlicenseExe)) {
  throw "Custom hook tools not found under $customToolsDir. Run scripts/windows-devenv/windows-diy-sync.ps1."
}
# AI coding-agent CLI shims (opencode, codex, claude-code, goose plus *-local /
# *-acp aliases). These mirror the Nix dev-shell's aiCodingAgents and are
# required by the acp-client-runs-scenario and launcher-commands e2e suites.
# Hard-fail loudly when a shim is missing so the dev-shell never silently
# diverges from the Nix one.
foreach ($shimPath in @($opencodeShim, $codexShim, $codexAcpShim, $claudeShim, $claudeCodeAcpShim, $gooseShim)) {
  if (-not (Test-Path $shimPath)) {
    throw "AI agent shim not found at $shimPath. Run scripts/windows-devenv/windows-diy-sync.ps1."
  }
}
if (-not $winfspInstalled) {
  Write-Host "WARNING: WinFsp driver not installed. AgentHarborFS filesystem hosting will not work."
  Write-Host "  Re-run: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\windows-devenv\windows-diy-sync.ps1"
}

$env:RUSTUP_HOME = $rustupHome
$env:CARGO_HOME = Join-Path $InstallRoot "cargo"
$pythonBin = Split-Path -Parent $pythonExe
$llvmBin = Join-Path $clangDir.FullName "bin"
$neovimBin = Split-Path -Parent $neovimExe.FullName
$wtBin = Split-Path -Parent $wtExe.FullName
$playwrightBrowsersDir = Join-Path $worktreeEnvDir "playwright-browsers"
# Hoisted yarn workspace `.bin` for the repo root.  With
# `nodeLinker: node-modules` and hoisting, package-local
# `node_modules/.bin` dirs don't exist for workspaces whose deps
# are all hoisted (e.g. `@agent-harbor/loop-driver`'s `tsc`).
# `yarn workspace ... run build` invokes the script via cmd.exe
# which searches PATH for the binary - without the root
# `node_modules/.bin` on PATH the recipe fails with
# `'tsc' is not recognized as an internal or external command`.
$repoNodeModulesBin = Join-Path $repoRoot "node_modules\.bin"
# `dev-bin` holds the cargo intercept shims (cmd + bash); placing it ahead of
# `$cargoBin` ensures `cargo test` directly invoked from the shell hits the
# guard instead of bypassing `scripts/run-test-suite.sh`. Native CreateProcess
# callers (rustup, IDEs, build scripts) keep resolving to `cargo.exe` because
# PATHEXT consultation is a shell-only feature. See dev-bin/cargo.cmd.
$devBinDir = Join-Path $repoRoot "dev-bin"
$pathDirs = @()
if ($mingwGccBinDir) { $pathDirs += $mingwGccBinDir }
$pathDirs += @($devBinDir, $customToolsDir, $nodeToolsBinDir, $repoNodeModulesBin, $cargoBin, $nodeDir, $pythonToolsBin, $pythonBin, $uvBin, $llvmBin, $jqDir, $prekDir, $neovimBin, $wtBin, $tmuxBinDir, $wixBinDir)
if ($piperBinDir) { $pathDirs += $piperBinDir }
if ($mailpitBinDir) { $pathDirs += $mailpitBinDir }
if ($ergoBinDir) { $pathDirs += $ergoBinDir }
if ($postgresqlBinDir) { $pathDirs += $postgresqlBinDir }
if ($dendriteBinDir) { $pathDirs += $dendriteBinDir }
if ($winfspBinDir) { $pathDirs += $winfspBinDir }
$env:PATH = ($pathDirs -join ";") + ";" + $env:PATH
New-Item -ItemType Directory -Force -Path $playwrightBrowsersDir | Out-Null
$env:PLAYWRIGHT_BROWSERS_PATH = $playwrightBrowsersDir
Ensure-MsvcSdkEnvironment -LlvmBinDir $llvmBin -MsvcToolsVersion $msvcToolsVersion -WindowsSdkVersion $windowsSdkVersion

# M2 (Multi-Version Agent Compatibility): publish the semicolon-joined list of
# ABSOLUTE install directories, one per version, that the M4 test matrix reads
# to iterate every installed version of claude-code and codex. The lists come
# from the plural DIY_{CODEX,CLAUDE_CODE}_VERSIONS keys in toolchain-versions.env
# (see specs/Public/Multi-Version-Agent-Compatibility.milestones.org). The
# singular DIY_*_VERSION pin is always included so the "default shim" version
# is guaranteed to appear.
#
# Published unconditionally — an empty string when no versions are installed is
# fine; downstream consumers must handle that shape. Runs AFTER the DIY sync
# check block above so the install-dir paths are real by the time we read them.
# Missing per-version dirs surface as a Write-Warning and are dropped from the
# published list, so consumers see only paths that actually exist.
function Get-InstalledAgentDirs {
  param(
    [hashtable]$Versions,
    [string]$PluralKey,
    [string]$SingularValue,
    [string]$InstallRootPath,
    [string]$Subdir,
    [string]$Label
  )
  $list = @()
  if ($Versions.ContainsKey($PluralKey) -and -not [string]::IsNullOrWhiteSpace($Versions[$PluralKey])) {
    $list = @($Versions[$PluralKey].Split(",") | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne "" })
  }
  if (-not [string]::IsNullOrWhiteSpace($SingularValue) -and ($list -notcontains $SingularValue)) {
    $list = @($SingularValue) + $list
  }
  $dirs = @()
  foreach ($ver in $list) {
    $dir = Join-Path $InstallRootPath (Join-Path $Subdir $ver)
    if (-not (Test-Path $dir)) {
      Write-Warning "$Label $ver install dir is missing: $dir (re-run scripts\windows-devenv\windows-diy-sync.ps1)"
      continue
    }
    $dirs += $dir
  }
  return $dirs
}
$codexInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_CODEX_VERSIONS" -SingularValue $codexVersion -InstallRootPath $InstallRoot -Subdir "codex" -Label "codex"
$claudeCodeInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_CLAUDE_CODE_VERSIONS" -SingularValue $claudeCodeVersion -InstallRootPath $InstallRoot -Subdir "claude-code" -Label "claude-code"
$gooseInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_GOOSE_VERSIONS" -SingularValue $gooseVersion -InstallRootPath $InstallRoot -Subdir "goose" -Label "goose"
$opencodeInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_OPENCODE_VERSIONS" -SingularValue $opencodeVersion -InstallRootPath $InstallRoot -Subdir "opencode" -Label "opencode"
$geminiInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_GEMINI_VERSIONS" -SingularValue $geminiVersion -InstallRootPath $InstallRoot -Subdir "gemini" -Label "gemini"
$qwenInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_QWEN_VERSIONS" -SingularValue $qwenVersion -InstallRootPath $InstallRoot -Subdir "qwen" -Label "qwen"
$copilotInstalledDirs = Get-InstalledAgentDirs -Versions $versions -PluralKey "DIY_COPILOT_VERSIONS" -SingularValue $copilotVersion -InstallRootPath $InstallRoot -Subdir "copilot" -Label "copilot"
$env:AH_INSTALLED_CODEX_VERSIONS = ($codexInstalledDirs -join ";")
$env:AH_INSTALLED_CLAUDE_CODE_VERSIONS = ($claudeCodeInstalledDirs -join ";")
$env:AH_INSTALLED_GOOSE_VERSIONS = ($gooseInstalledDirs -join ";")
$env:AH_INSTALLED_OPENCODE_VERSIONS = ($opencodeInstalledDirs -join ";")
$env:AH_INSTALLED_GEMINI_VERSIONS = ($geminiInstalledDirs -join ";")
$env:AH_INSTALLED_QWEN_VERSIONS = ($qwenInstalledDirs -join ";")
$env:AH_INSTALLED_COPILOT_VERSIONS = ($copilotInstalledDirs -join ";")

& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-mark-used.ps1") -InstallRoot $InstallRoot | Out-Null
if ($Gc) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $envScriptsDir "windows-diy-gc.ps1") -InstallRoot $InstallRoot | Out-Null
}

if ($Command.Count -gt 0) {
  if ($Command.Count -eq 1) {
    $bash = Resolve-BashCommand
    if ($bash) {
      $repoRootPosix = Convert-ToPosixPath $repoRoot
      $commandText = Convert-WindowsPathsInCommandToPosix $Command[0]
      & $bash -lc "cd '$repoRootPosix' && source ./scripts/windows-devenv/env.sh && $commandText"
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
Write-Host "AH_INSTALLED_CODEX_VERSIONS=$env:AH_INSTALLED_CODEX_VERSIONS"
Write-Host "AH_INSTALLED_CLAUDE_CODE_VERSIONS=$env:AH_INSTALLED_CLAUDE_CODE_VERSIONS"
Write-Host "AH_INSTALLED_GOOSE_VERSIONS=$env:AH_INSTALLED_GOOSE_VERSIONS"
Write-Host "AH_INSTALLED_OPENCODE_VERSIONS=$env:AH_INSTALLED_OPENCODE_VERSIONS"
Write-Host "AH_INSTALLED_GEMINI_VERSIONS=$env:AH_INSTALLED_GEMINI_VERSIONS"
Write-Host "AH_INSTALLED_QWEN_VERSIONS=$env:AH_INSTALLED_QWEN_VERSIONS"
Write-Host "AH_INSTALLED_COPILOT_VERSIONS=$env:AH_INSTALLED_COPILOT_VERSIONS"
