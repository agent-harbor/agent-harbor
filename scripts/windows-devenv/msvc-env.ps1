param(
  [string]$TargetArch = ""
)

$ErrorActionPreference = "Stop"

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
    throw "vswhere.exe not found."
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

  # The Windows SDK is the hard requirement (headers/libs must match the pinned
  # version). The MSVC toolset version, however, drifts on the GitHub-hosted
  # windows-latest image (e.g. VS bumped 14.44 -> 14.51, and the VS major dir
  # moved to "...\Visual Studio\18\Enterprise"). So treat the pinned toolset as a
  # PREFERENCE: prefer an exact match, but fall back to any install that carries
  # the required SDK, using that install's own default toolset. The caller reads
  # the effective toolset version back from the resolved install.
  $sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
  $sdkIncludeDir = Join-Path (Join-Path $sdkRoot "Include") $WindowsSdkVersion
  $sdkLibDir = Join-Path (Join-Path $sdkRoot "Lib") $WindowsSdkVersion
  $sdkPresent = (Test-Path $sdkIncludeDir) -and (Test-Path $sdkLibDir)

  $fallbackInstall = $null
  foreach ($candidate in $candidates) {
    $vsInstallPath = $candidate.installationPath
    if ([string]::IsNullOrWhiteSpace($vsInstallPath)) {
      continue
    }
    $vctoolsVersionFile = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
    if (-not (Test-Path $vctoolsVersionFile)) {
      continue
    }
    if (-not $sdkPresent) {
      continue
    }
    $vctoolsVersion = (Get-Content $vctoolsVersionFile | Select-Object -First 1).Trim()
    if ($vctoolsVersion -eq $MsvcToolsVersion) {
      return $vsInstallPath
    }
    if (-not $fallbackInstall) {
      $fallbackInstall = $vsInstallPath
    }
  }
  if ($fallbackInstall) {
    Write-Host "WARNING: pinned MSVC tools $MsvcToolsVersion not found; using the installed default toolset at $fallbackInstall (Windows SDK $WindowsSdkVersion present)."
    return $fallbackInstall
  }

  $availableVctools = ($availableVctools | Where-Object { $_ } | Sort-Object -Unique)
  $availableSdks = ($availableSdks | Where-Object { $_ } | Sort-Object -Unique)
  $vctoolsList = if ($availableVctools.Count -gt 0) { $availableVctools -join ", " } else { "<none>" }
  $sdkList = if ($availableSdks.Count -gt 0) { $availableSdks -join ", " } else { "<none>" }
  throw "No Visual Studio Build Tools installation matched MSVC tools $MsvcToolsVersion and Windows SDK $WindowsSdkVersion. Installed MSVC tools: $vctoolsList. Installed Windows SDKs: $sdkList."
}

if ([string]::IsNullOrWhiteSpace($TargetArch)) {
  $TargetArch = Get-HostArch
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

$versions = Get-Versions -Path (Join-Path $PSScriptRoot "toolchain-versions.env")
$msvcToolsVersion = $versions["WINDOWS_VCTOOLS_VERSION"]
$windowsSdkVersion = $versions["WINDOWS_SDK_VERSION"]
if ([string]::IsNullOrWhiteSpace($msvcToolsVersion)) {
  throw "WINDOWS_VCTOOLS_VERSION is missing from toolchain-versions.env."
}
if ([string]::IsNullOrWhiteSpace($windowsSdkVersion)) {
  throw "WINDOWS_SDK_VERSION is missing from toolchain-versions.env."
}

$requiresComponents = @("Microsoft.VisualStudio.Workload.VCTools", "Microsoft.VisualStudio.Component.Windows11SDK.26100")
if ($TargetArch -eq "arm64") {
  $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
} else {
  $requiresComponents += "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
}

$vsInstallPath = Resolve-VsInstallPath `
  -MsvcToolsVersion $msvcToolsVersion `
  -WindowsSdkVersion $windowsSdkVersion `
  -RequiresComponents $requiresComponents

# Use the toolset actually installed at the resolved VS install — it may differ
# from the pinned $msvcToolsVersion because Resolve-VsInstallPath tolerates
# toolset drift (see the fallback there). The pin is only a preference.
$effectiveMsvcVersion = $msvcToolsVersion
$resolvedVctoolsFile = Join-Path $vsInstallPath "VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt"
if (Test-Path $resolvedVctoolsFile) {
  $effectiveMsvcVersion = (Get-Content $resolvedVctoolsFile | Select-Object -First 1).Trim()
}

$vcRoot = Join-Path $vsInstallPath "VC\Tools\MSVC\$effectiveMsvcVersion"
$vcBin = Join-Path $vcRoot "bin\Host$TargetArch\$TargetArch"
$vcInclude = Join-Path $vcRoot "include"
$vcLib = Join-Path $vcRoot "lib\$TargetArch"

$sdkRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFilesX86)) "Windows Kits\10"
$sdkIncludeRoot = Join-Path $sdkRoot "Include"
$sdkLibRoot = Join-Path $sdkRoot "Lib"
$sdkVersion = $windowsSdkVersion

$sdkIncludeDirs = @(
  (Join-Path $sdkIncludeRoot "$sdkVersion\ucrt"),
  (Join-Path $sdkIncludeRoot "$sdkVersion\um"),
  (Join-Path $sdkIncludeRoot "$sdkVersion\shared"),
  (Join-Path $sdkIncludeRoot "$sdkVersion\winrt"),
  (Join-Path $sdkIncludeRoot "$sdkVersion\cppwinrt")
)
$sdkLibDirs = @(
  (Join-Path $sdkLibRoot "$sdkVersion\ucrt\$TargetArch"),
  (Join-Path $sdkLibRoot "$sdkVersion\um\$TargetArch")
)

Write-Output ("VC_BIN=" + $vcBin)
Write-Output ("VC_INCLUDE=" + ($vcInclude + ";" + ($sdkIncludeDirs -join ";")))
Write-Output ("VC_LIB=" + ($vcLib + ";" + ($sdkLibDirs -join ";")))

# Expose VS-bundled CMake so native build scripts (e.g. whisper-rs-sys) can find it.
$vsCmakeBin = Join-Path $vsInstallPath "Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
if (Test-Path (Join-Path $vsCmakeBin "cmake.exe")) {
  Write-Output ("VS_CMAKE_BIN=" + $vsCmakeBin)
}
