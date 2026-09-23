#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# sign-windows-local.sh - Local Windows Release Pipeline with Signing
# =============================================================================
#
# Orchestrates the local release pipeline:
#   build → sign → verify
#
# Two signing modes are supported:
#
#   1. Local dev (self-signed): electron-builder signs during build via
#      WIN_CSC_LINK and WIN_CSC_KEY_PASSWORD. Run `just user-setup` to
#      generate the self-signed certificate.
#
#   2. Production (Azure Artifact Signing): signtool.exe post-signs the
#      built artifacts using Azure Artifact Signing (managed HSM certs).
#      Set AZURE_CODE_SIGNING_ENDPOINT, AZURE_CODE_SIGNING_NAME,
#      AZURE_CERT_PROFILE_NAME, plus AZURE_TENANT_ID, AZURE_CLIENT_ID,
#      AZURE_CLIENT_SECRET.
#
# Usage:
#   ./scripts/sign-windows-local.sh [OPTIONS]
#
# Options:
#   --skip-build    Skip building (use existing artifacts in electron-app/release)
#   --nsis-only     Build only the NSIS installer (not MSI)
#   --msi-only      Build only the MSI installer (not NSIS)
#   --help          Show this help message
#
# Prerequisites:
#   - Windows with DIY dev environment sourced
#   - For local signing: WIN_CSC_LINK and WIN_CSC_KEY_PASSWORD set
#     (via `just user-setup` or ~/.config/agent-harbor-dev/env)
#   - For production signing: Azure Artifact Signing client tools installed
#     (`winget install -e --id Microsoft.Azure.ArtifactSigningClientTools`)
#     plus AZURE_CODE_SIGNING_ENDPOINT, AZURE_CODE_SIGNING_NAME,
#     AZURE_CERT_PROFILE_NAME, AZURE_TENANT_ID, AZURE_CLIENT_ID,
#     AZURE_CLIENT_SECRET
#
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Color output helpers
red() { printf "\033[0;31m%s\033[0m\n" "$*" >&2; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*" >&2; }
green() { printf "\033[0;32m%s\033[0m\n" "$*" >&2; }
blue() { printf "\033[0;34m%s\033[0m\n" "$*" >&2; }

# -----------------------------------------------------------------------------
# Usage
# -----------------------------------------------------------------------------

usage() {
  cat <<'EOF'
Usage: sign-windows-local.sh [OPTIONS]

Local Windows release pipeline: build → sign → verify

Options:
  --skip-build    Skip building (use existing artifacts)
  --nsis-only     Build only the NSIS installer
  --msi-only      Build only the MSI installer
  --help          Show this help message

Signing modes (determined by environment variables):
  Local dev:    WIN_CSC_LINK + WIN_CSC_KEY_PASSWORD (run `just user-setup`)
  Production:   AZURE_CODE_SIGNING_ENDPOINT + Azure credentials

Examples:
  # Full pipeline (NSIS + MSI), local signing
  ./scripts/sign-windows-local.sh

  # NSIS only, skip build (sign existing artifacts)
  ./scripts/sign-windows-local.sh --nsis-only --skip-build

  # Production signing with Azure Artifact Signing
  AZURE_CODE_SIGNING_ENDPOINT=https://eus.codesigning.azure.net ./scripts/sign-windows-local.sh
EOF
  exit 0
}

# -----------------------------------------------------------------------------
# Argument Parsing
# -----------------------------------------------------------------------------

SKIP_BUILD=false
BUILD_TARGET="all" # default: both NSIS + MSI

# Auto-detect host architecture as default
ARCH="x64"
case "$(uname -m 2>/dev/null || echo '')" in
aarch64 | arm64) ARCH="arm64" ;;
*) ARCH="x64" ;;
esac

while [[ $# -gt 0 ]]; do
  case $1 in
  --skip-build)
    SKIP_BUILD=true
    shift
    ;;
  --arm64)
    ARCH="arm64"
    shift
    ;;
  --x64)
    ARCH="x64"
    shift
    ;;
  --nsis-only)
    BUILD_TARGET="nsis"
    shift
    ;;
  --msi-only)
    BUILD_TARGET="msi"
    shift
    ;;
  --help | -h)
    usage
    ;;
  *)
    red "Error: Unknown option: $1"
    echo "Run with --help for usage information." >&2
    exit 1
    ;;
  esac
done

# -----------------------------------------------------------------------------
# Pre-flight Checks
# -----------------------------------------------------------------------------

preflight() {
  blue "Running pre-flight checks..."

  case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *)
    red "Error: This script must be run on Windows (Git Bash / MSYS2)."
    exit 1
    ;;
  esac

  # Determine signing mode
  if [[ -n "${AZURE_CODE_SIGNING_ENDPOINT:-}" ]]; then
    SIGNING_MODE="azure"
    echo "  Signing mode: Azure Artifact Signing (production)" >&2

    # Verify Azure Artifact Signing credentials
    for var in AZURE_CODE_SIGNING_NAME AZURE_CERT_PROFILE_NAME AZURE_TENANT_ID AZURE_CLIENT_ID AZURE_CLIENT_SECRET; do
      if [[ -z "${!var:-}" ]]; then
        red "Error: $var is not set (required for Azure Artifact Signing)."
        red "  Set it in ~/.config/agent-harbor-dev/env or .env"
        exit 1
      fi
    done

    # Verify signtool.exe is available
    if ! command -v signtool.exe &>/dev/null; then
      red "Error: signtool.exe not found on PATH."
      red "  Install Windows SDK or add it to PATH via env.sh."
      exit 1
    fi

    # Locate the Azure.CodeSigning.Dlib.dll (checking arm64 and x64)
    DLIB_PATH=""
    for arch_sub in arm64 x64; do
      local winget_dlib
      winget_dlib="$(cygpath "${LOCALAPPDATA:-}/Microsoft/MicrosoftTrustedSigningClientTools/${arch_sub}/Azure.CodeSigning.Dlib.dll" 2>/dev/null)"
      if [[ -f "$winget_dlib" ]]; then
        DLIB_PATH="$winget_dlib"
        break
      fi
    done
    if [[ -z "$DLIB_PATH" ]] && [[ -n "${AZURE_DLIB_PATH:-}" ]] && [[ -f "$(cygpath "${AZURE_DLIB_PATH}")" ]]; then
      DLIB_PATH="$(cygpath "${AZURE_DLIB_PATH}")"
    fi
    if [[ -z "$DLIB_PATH" ]]; then
      red "Error: Azure.CodeSigning.Dlib.dll not found."
      red "  Install via: winget install -e --id Microsoft.Azure.ArtifactSigningClientTools"
      red "  Or set AZURE_DLIB_PATH to the dll location."
      exit 1
    fi

    echo "  signtool: $(command -v signtool.exe)" >&2
    echo "  dlib: $DLIB_PATH" >&2
    echo "  Endpoint: ${AZURE_CODE_SIGNING_ENDPOINT}" >&2
    echo "  Account: ${AZURE_CODE_SIGNING_NAME}" >&2
    echo "  Profile: ${AZURE_CERT_PROFILE_NAME}" >&2

  elif [[ -n "${WIN_CSC_LINK:-}" ]]; then
    SIGNING_MODE="local"
    echo "  Signing mode: Local dev (WIN_CSC_LINK)" >&2

    if [[ ! -f "$(cygpath "${WIN_CSC_LINK}")" ]]; then
      red "Error: PFX file not found: ${WIN_CSC_LINK}"
      red "  Run 'just user-setup' to generate a self-signed certificate."
      exit 1
    fi

    if [[ -z "${WIN_CSC_KEY_PASSWORD:-}" ]]; then
      red "Error: WIN_CSC_KEY_PASSWORD is not set."
      red "  Run 'just user-setup' to regenerate the certificate and password."
      exit 1
    fi

    echo "  PFX: ${WIN_CSC_LINK}" >&2

  else
    red "Error: No signing credentials found."
    red ""
    red "  For local development:"
    red "    Run 'just user-setup' to generate a self-signed certificate."
    red ""
    red "  For production signing:"
    red "    Set AZURE_CODE_SIGNING_ENDPOINT and related Azure credentials."
    red "    See docs/contributors/how-to-set-up-production-code-signing.md"
    exit 1
  fi

  green "  Pre-flight checks passed"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Step 1: Build
# -----------------------------------------------------------------------------

step_build() {
  if [[ "$SKIP_BUILD" == true ]]; then
    yellow "Skipping build (--skip-build)"
    echo "" >&2
    return 0
  fi

  blue "Step 1/3: Building Windows Electron installer..."

  cd "$PROJECT_ROOT"
  case "$BUILD_TARGET" in
  nsis)
    if [[ "$ARCH" == "arm64" ]]; then
      just build-electron-windows-nsis-arm64
    else
      just build-electron-windows-nsis
    fi
    ;;
  msi)
    if [[ "$ARCH" == "arm64" ]]; then
      just build-electron-windows-msi-arm64
    else
      just build-electron-windows-msi
    fi
    ;;
  *)
    if [[ "$ARCH" == "arm64" ]]; then
      just build-electron-windows-arm64
    else
      just build-electron-windows-x64
    fi
    ;;
  esac

  green "  Build complete"
  echo "" >&2
}

# Detect the version subdirectory created by electron-builder
detect_release_version_dir() {
  local release_dir="$PROJECT_ROOT/electron-app/release"
  # Find the most recently modified version directory
  RELEASE_VERSION_DIR=$(find "$release_dir" -mindepth 1 -maxdepth 1 -type d \
    ! -name '.*' -printf '%T+ %p\n' 2>/dev/null | sort -r | head -1 | cut -d' ' -f2-)
  if [[ -z "$RELEASE_VERSION_DIR" || ! -d "$RELEASE_VERSION_DIR" ]]; then
    red "Error: No version directory found in electron-app/release/"
    exit 1
  fi
  echo "  Release dir: $RELEASE_VERSION_DIR" >&2
}

# -----------------------------------------------------------------------------
# Step 2: Sign (Azure Key Vault mode only — local mode signs during build)
# -----------------------------------------------------------------------------

step_sign() {
  detect_release_version_dir

  if [[ "$SIGNING_MODE" == "local" ]]; then
    blue "Step 2/3: Signing extra resources with signtool (local cert)..."

    # electron-builder signs the main exe and installer, but NOT extra resources
    # (the bundled Rust CLI binaries). Sign them now.
    local cli_dir="$RELEASE_VERSION_DIR/win-unpacked/resources/cli"
    if [[ -d "$cli_dir" ]]; then
      local pwsh
      pwsh=$(command -v pwsh.exe 2>/dev/null || command -v powershell.exe)

      while IFS= read -r -d '' file; do
        echo "  Signing extra resource: $(basename "$file")" >&2
        "$pwsh" -NoProfile -Command "
          \$pfxPassword = ConvertTo-SecureString -String '${WIN_CSC_KEY_PASSWORD}' -Force -AsPlainText
          \$cert = Get-PfxCertificate -FilePath '${WIN_CSC_LINK}' -Password \$pfxPassword
          Set-AuthenticodeSignature -FilePath '$(cygpath -w "$file")' -Certificate \$cert -HashAlgorithm SHA256 -TimestampServer 'http://timestamp.digicert.com'
        " >/dev/null
      done < <(find "$cli_dir" -type f -name "*.exe" -print0 2>/dev/null)
    fi

    green "  Extra resources signed"
    echo "" >&2
    return 0
  fi

  blue "Step 2/3: Signing with Azure Artifact Signing..."

  local files_to_sign=()

  # Find all .exe and .msi files in the current version's release directory
  while IFS= read -r -d '' file; do
    files_to_sign+=("$file")
  done < <(find "$RELEASE_VERSION_DIR" -type f \( -name "*.exe" -o -name "*.msi" \) -print0 2>/dev/null)

  if [[ ${#files_to_sign[@]} -eq 0 ]]; then
    red "Error: No .exe or .msi files found in $RELEASE_VERSION_DIR"
    red "  Run without --skip-build to build first."
    exit 1
  fi

  # Write temporary metadata.json for signtool dlib
  local metadata_path
  metadata_path="$(mktemp -t ah-signing-metadata-XXXXXX.json)"
  cat >"$metadata_path" <<METADATA
{
  "Endpoint": "${AZURE_CODE_SIGNING_ENDPOINT}",
  "CodeSigningAccountName": "${AZURE_CODE_SIGNING_NAME}",
  "CertificateProfileName": "${AZURE_CERT_PROFILE_NAME}"
}
METADATA

  local dlib_win
  dlib_win="$(cygpath -w "$DLIB_PATH")"

  for file in "${files_to_sign[@]}"; do
    echo "  Signing: $(basename "$file")" >&2
    signtool.exe sign /v /fd SHA256 \
      /tr "http://timestamp.acs.microsoft.com" /td SHA256 \
      /dlib "$dlib_win" \
      /dmdf "$(cygpath -w "$metadata_path")" \
      "$(cygpath -w "$file")"
  done

  rm -f "$metadata_path"

  green "  All files signed"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Step 3: Verify
# -----------------------------------------------------------------------------

step_verify() {
  blue "Step 3/3: Verifying signatures..."
  echo "" >&2

  # Use the version dir detected in step_sign
  local files_to_verify=()
  local all_valid=true

  while IFS= read -r -d '' file; do
    files_to_verify+=("$file")
  done < <(find "$RELEASE_VERSION_DIR" -type f \( -name "*.exe" -o -name "*.msi" \) -print0 2>/dev/null)

  if [[ ${#files_to_verify[@]} -eq 0 ]]; then
    yellow "No .exe or .msi files found to verify."
    return 0
  fi

  for file in "${files_to_verify[@]}"; do
    local win_path
    win_path=$(cygpath -w "$file")
    local basename
    basename=$(basename "$file")

    local pwsh
    pwsh=$(command -v pwsh.exe 2>/dev/null || command -v powershell.exe)

    local status
    status=$("$pwsh" -NoProfile -Command "
      \$sig = Get-AuthenticodeSignature '${win_path}'
      Write-Output \$sig.Status
    " | tr -d '\r')

    if [[ "$status" == "Valid" ]]; then
      green "  VALID:   $basename"
    elif [[ "$status" == "UnknownError" ]] && [[ "$SIGNING_MODE" == "local" ]]; then
      # Self-signed certs report UnknownError because they're not in trusted root
      yellow "  SIGNED (self-signed, not trusted): $basename"
    else
      red "  INVALID ($status): $basename"
      all_valid=false
    fi
  done

  echo "" >&2

  if [[ "$all_valid" == false ]]; then
    red "Some signatures are invalid. Check the output above."
    exit 1
  fi

  green "  All signatures verified"
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo "" >&2
  green "=========================================="
  green " Windows Signing Complete"
  green "=========================================="
  echo "" >&2
  echo "Signing mode: $SIGNING_MODE" >&2
  echo "Release dir:  $RELEASE_VERSION_DIR" >&2
  echo "" >&2

  # Show only the installer files (Setup .exe, .msi)
  while IFS= read -r -d '' file; do
    local size
    size=$(du -h "$file" | cut -f1)
    echo "  $size  $(basename "$file")" >&2
  done < <(find "$RELEASE_VERSION_DIR" -maxdepth 1 -type f \( -name "*.exe" -o -name "*.msi" \) -print0 2>/dev/null)

  echo "" >&2
}

# -----------------------------------------------------------------------------
# Main
# -----------------------------------------------------------------------------

main() {
  echo "" >&2
  blue "Windows Local Signing Pipeline"
  blue "==============================="
  echo "" >&2

  preflight

  step_build
  step_sign
  step_verify

  print_summary
}

main "$@"
