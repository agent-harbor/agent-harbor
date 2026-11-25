#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# sign-windows-local.sh - Local Windows Release Pipeline with Signing
# =============================================================================
#
# The Windows signer, and the local release pipeline around it:
#   build (signing inside electron-builder) → verify
#
# Every Windows binary is signed INSIDE electron-builder, before it is
# packed: electron-builder.yml wires build-resources/customSign.cjs as
# win.signtoolOptions.sign, and the hook calls this script with
# `--sign-file <path>` for each file electron-builder signs (every .exe, .dll
# and .node in the package, the uninstaller, then the NSIS installer and the
# MSI). Nothing signs after the build: a signature added then would reach no
# installed binary and would leave latest.yml and the .blockmap hashing
# unsigned bytes (specs/Packaging.md § "Code Signing"; decision MSI4 (a),
# Zahary Karadjov, 2026-11-25).
#
# Two signing modes, chosen from the environment:
#
#   1. Production (Azure Artifact Signing): signtool.exe with the Azure dlib
#      (managed HSM certs). Set AZURE_CODE_SIGNING_ENDPOINT,
#      AZURE_CODE_SIGNING_NAME, AZURE_CERT_PROFILE_NAME, plus
#      AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET.
#
#   2. Local dev and tests (self-signed): the PFX in WIN_CSC_LINK with
#      WIN_CSC_KEY_PASSWORD. Run `just user-setup` to generate it.
#
# Usage:
#   ./scripts/sign-windows-local.sh [OPTIONS]
#
# Options:
#   --sign-file F   Sign the one file F and exit (what customSign.cjs runs)
#   --skip-build    Skip building: only verify the existing artifacts in
#                   electron-app/release (they were signed when built)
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

Local Windows release pipeline: build (signed inside electron-builder) → verify

electron-builder signs every binary before it packs it, through
electron-app/build-resources/customSign.cjs, which runs this script with
--sign-file for each file.

Options:
  --sign-file F   Sign the one file F and exit (what customSign.cjs runs)
  --skip-build    Skip building: only verify the existing artifacts
  --nsis-only     Build only the NSIS installer
  --msi-only      Build only the MSI installer
  --help          Show this help message

Signing modes (determined by environment variables):
  Local dev:    WIN_CSC_LINK + WIN_CSC_KEY_PASSWORD (run `just user-setup`)
  Production:   AZURE_CODE_SIGNING_ENDPOINT + Azure credentials

Examples:
  # Full pipeline (NSIS + MSI), local signing
  ./scripts/sign-windows-local.sh

  # Verify the artifacts of an earlier build
  ./scripts/sign-windows-local.sh --skip-build

  # Production signing with Azure Artifact Signing
  AZURE_CODE_SIGNING_ENDPOINT=https://eus.codesigning.azure.net ./scripts/sign-windows-local.sh
EOF
  exit 0
}

# -----------------------------------------------------------------------------
# Argument Parsing
# -----------------------------------------------------------------------------

SKIP_BUILD=false
SIGN_FILE=""
BUILD_TARGET="all" # default: both NSIS + MSI

# Auto-detect host architecture as default
ARCH="x64"
case "$(uname -m 2>/dev/null || echo '')" in
aarch64 | arm64) ARCH="arm64" ;;
*) ARCH="x64" ;;
esac

while [[ $# -gt 0 ]]; do
  case $1 in
  --sign-file)
    if [[ $# -lt 2 || -z "$2" ]]; then
      red "Error: --sign-file needs a path"
      exit 1
    fi
    SIGN_FILE="$2"
    shift 2
    ;;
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

  blue "Step 1/2: Building and signing the Windows Electron installers..."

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
# Sign one file (what customSign.cjs runs, through --sign-file)
# -----------------------------------------------------------------------------

sign_one() {
  local file="$1"
  local win_path
  win_path="$(cygpath -w "$file")"

  if [[ "$SIGNING_MODE" == "local" ]]; then
    echo "  Signing (development certificate): $(basename "$file")" >&2
    local pwsh
    pwsh=$(command -v pwsh.exe 2>/dev/null || command -v powershell.exe)
    # Throw when Set-AuthenticodeSignature signed nothing, so a failure fails
    # the build instead of shipping the file unsigned. (A self-signed
    # certificate outside the trusted roots reports UnknownError, which
    # step_verify accepts in this mode.) The password
    # is read from the inherited environment, not put on pwsh's command line,
    # because this runs once for every file the build signs.
    "$pwsh" -NoProfile -Command "
      \$ErrorActionPreference = 'Stop'
      \$pfxPassword = ConvertTo-SecureString -String \$env:WIN_CSC_KEY_PASSWORD -Force -AsPlainText
      \$cert = Get-PfxCertificate -FilePath '${WIN_CSC_LINK}' -Password \$pfxPassword
      \$sig = Set-AuthenticodeSignature -FilePath '${win_path}' -Certificate \$cert -HashAlgorithm SHA256 -TimestampServer 'http://timestamp.digicert.com'
      if (\$null -eq \$sig.SignerCertificate) { throw \"not signed: \$(\$sig.Status) \$(\$sig.StatusMessage)\" }
    " >/dev/null
    return 0
  fi

  echo "  Signing (Azure Artifact Signing): $(basename "$file")" >&2

  # The metadata.json signtool's dlib reads, removed however this exits.
  METADATA_PATH="$(mktemp -t ah-signing-metadata-XXXXXX.json)"
  trap 'rm -f "${METADATA_PATH:-}"' EXIT
  cat >"$METADATA_PATH" <<METADATA
{
  "Endpoint": "${AZURE_CODE_SIGNING_ENDPOINT}",
  "CodeSigningAccountName": "${AZURE_CODE_SIGNING_NAME}",
  "CertificateProfileName": "${AZURE_CERT_PROFILE_NAME}"
}
METADATA

  signtool.exe sign /v /fd SHA256 \
    /tr "http://timestamp.acs.microsoft.com" /td SHA256 \
    /dlib "$(cygpath -w "$DLIB_PATH")" \
    /dmdf "$(cygpath -w "$METADATA_PATH")" \
    "$win_path"
}

# -----------------------------------------------------------------------------
# Step 3: Verify
# -----------------------------------------------------------------------------

step_verify() {
  blue "Step 2/2: Verifying signatures..."
  echo "" >&2

  detect_release_version_dir
  local files_to_verify=()
  local all_valid=true

  while IFS= read -r -d '' file; do
    files_to_verify+=("$file")
  done < <(find "$RELEASE_VERSION_DIR" -type f \( -name "*.exe" -o -name "*.msi" -o -name "*.dll" -o -name "*.node" \) -print0 2>/dev/null)

  if [[ ${#files_to_verify[@]} -eq 0 ]]; then
    red "Error: no .exe, .msi, .dll or .node file to verify in $RELEASE_VERSION_DIR"
    exit 1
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
  if [[ -n "$SIGN_FILE" ]]; then
    preflight
    if [[ ! -f "$(cygpath "$SIGN_FILE")" ]]; then
      red "Error: no such file to sign: $SIGN_FILE"
      exit 1
    fi
    sign_one "$(cygpath "$SIGN_FILE")"
    return 0
  fi

  echo "" >&2
  blue "Windows Local Signing Pipeline"
  blue "==============================="
  echo "" >&2

  preflight

  step_build
  step_verify

  print_summary
}

main "$@"
