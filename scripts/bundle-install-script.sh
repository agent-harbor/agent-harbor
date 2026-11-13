#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle install scripts into a single self-contained file for deployment
#
# Usage:
#   ./scripts/bundle-install-script.sh [options] [output-dir]
#
# Options:
#   -h, --help          Show this help message
#
# Examples:
#   ./scripts/bundle-install-script.sh
#   STORE_PATH_x86_64_linux=/nix/store/... ./scripts/bundle-install-script.sh apps/docs/public
#
# Environment variables for build provenance (set by CI):
#   GIT_COMMIT_SHA      Git commit SHA (short or full)
#   GIT_PR_URL          URL to the pull request (if applicable)
#   GIT_IS_PR_BUILD     "true" for pull_request builds, otherwise "false"

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Default configuration
OUTPUT_DIR="apps/docs.agent-harbor.com/public"

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -h | --help)
    echo "Bundle install scripts into a single self-contained file for deployment"
    echo ""
    echo "Usage: $0 [options] [output-dir]"
    echo ""
    echo "Options:"
    echo "  -h, --help        Show this help message"
    echo ""
    echo "Store paths are embedded via environment variables:"
    echo "  STORE_PATH_x86_64_linux    Nix store path for x86_64-linux"
    echo "  STORE_PATH_aarch64_darwin  Nix store path for aarch64-darwin"
    echo ""
    echo "Examples:"
    echo "  $0"
    echo "  STORE_PATH_x86_64_linux=/nix/store/... $0 apps/docs/public"
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  *)
    OUTPUT_DIR="$1"
    shift
    ;;
  esac
done

mkdir -p "$OUTPUT_DIR"

echo "Generating bundled install script..."
echo "  Output: $OUTPUT_DIR/install.sh"

# Create the bundled script
cat >"$OUTPUT_DIR/install.sh" <<HEADER_EOF
#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# --- BUNDLED INSTALL SCRIPT ---
# This is an auto-generated bundled version. For development, see install/ directory.
#
# Usage: curl -fsSL https://install.agent-harbor.com | bash

set -euo pipefail

# ============================================================================
# Build provenance (embedded at bundle time)
# ============================================================================
BUILD_COMMIT_SHA="${GIT_COMMIT_SHA:-}"
BUILD_PR_URL="${GIT_PR_URL:-}"
BUILD_IS_PR="${GIT_IS_PR_BUILD:-}"

# ============================================================================
# PART 1: Embedded lib/common.sh
# ============================================================================
HEADER_EOF

# Embed common.sh (remove shebang and SPDX)
sed '/^#!/d; /SPDX-License-Identifier/d' "$ROOT_DIR/install/lib/common.sh" >>"$OUTPUT_DIR/install.sh"

# Inject store paths into the embedded script
# These are populated by the caller (e.g., just generate-install-script)
if [[ -n "${STORE_PATH_x86_64_linux:-}" ]] || [[ -n "${STORE_PATH_aarch64_linux:-}" ]] || [[ -n "${STORE_PATH_aarch64_darwin:-}" ]]; then
  # Replace the empty defaults with actual store paths using sed
  for var in STORE_PATH_x86_64_linux STORE_PATH_aarch64_linux STORE_PATH_aarch64_darwin; do
    val="${!var:-}"
    if [[ -n "$val" ]]; then
      sed -i "s|${var}=\"\${${var}:-}\"|${var}=\"\${${var}:-${val}}\"|" "$OUTPUT_DIR/install.sh"
    fi
  done
fi

# Inject agent bundle store paths
for var in STORE_PATH_AGENTS_x86_64_linux STORE_PATH_AGENTS_aarch64_linux STORE_PATH_AGENTS_aarch64_darwin; do
  val="${!var:-}"
  if [[ -n "$val" ]]; then
    sed -i "s|${var}=\"\${${var}:-}\"|${var}=\"\${${var}:-${val}}\"|" "$OUTPUT_DIR/install.sh"
  fi
done

# Add embedded backend marker
cat >>"$OUTPUT_DIR/install.sh" <<'BACKEND_MARKER'

# ============================================================================
# PART 2: Embedded install-nix.sh (backend functions)
# ============================================================================

# Nix installation backend - installs using Nix + Attic binary cache
# Embed all functions, rename entry point to run_nix_backend
BACKEND_MARKER

# Embed install-nix.sh body (filter out shebang, SPDX, source, SCRIPT_DIR, set -e, main func, standalone entry point, rename entry function)
sed '/^#!/d; /SPDX-License-Identifier/d; /source.*common.sh/d; /SCRIPT_DIR/d; /^set -e/d; /^main()/,/^}$/d; /Standalone entry point/d; /Run if executed directly/d; /BASH_SOURCE.*==.*0/,/^fi$/d; s/^run_nix_install_internal()/run_nix_backend()/' "$ROOT_DIR/install/install-nix.sh" >>"$OUTPUT_DIR/install.sh"

# Add native backend marker
cat >>"$OUTPUT_DIR/install.sh" <<'NATIVE_MARKER'

# ============================================================================
# PART 3: Embedded install-native.sh (backend functions)
# ============================================================================

# Native package manager backend - installs using APT/YUM/DNF/APK/etc
# Embed all functions, rename entry point to run_native_backend
NATIVE_MARKER

# Embed install-native.sh body (filter out shebang, SPDX, source, SCRIPT_DIR, set -e, main func, standalone entry point, rename entry function)
sed '/^#!/d; /SPDX-License-Identifier/d; /source.*common.sh/d; /SCRIPT_DIR/d; /^set -e/d; /^main()/,/^}$/d; /Standalone entry point/d; /Run if executed directly/d; /BASH_SOURCE.*==.*0/,/^fi$/d; s/^run_native_install_internal()/run_native_backend()/' "$ROOT_DIR/install/install-native.sh" >>"$OUTPUT_DIR/install.sh"

# Add dispatcher logic
cat >>"$OUTPUT_DIR/install.sh" <<'BASH'

# ============================================================================
# PART 4: Dispatcher and main entry point
# ============================================================================

VERSION="${VERSION:-latest}"
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"
INSTALL_MODE="${INSTALL_MODE:-}"
VERBOSE="${VERBOSE:-false}"

# Export NO_CONFIRM so it's picked up by confirm_danger()
NO_CONFIRM="${NO_CONFIRM:-false}"
export NO_CONFIRM

# Agent installation: "yes", "no", or empty (prompt interactively)
INSTALL_AGENTS="${INSTALL_AGENTS:-}"

# Debug logging
debug() {
  if [[ "$VERBOSE" == "true" ]]; then
    printf "%b[DEBUG]%b %s\n" "${BLUE}" "${NC}" "$*" >&2
  fi
}

print_banner() {
  printf "%b" "${BOLD}"
  printf "    _                    _     _   _            _               \n"
  printf "   / \\   __ _  ___ _ __ | |_  | | | | __ _ _ __| |__   ___  _ __ \n"
  printf "  / _ \\ / _\` |/ _ \\ '_ \\| __| | |_| |/ _\` | '__| '_ \\ / _ \\| '__|\n"
  printf " / ___ \\ (_| |  __/ | | | |_  |  _  | (_| | |  | |_) | (_) | |   \n"
  printf "/_/   \\_\\__, |\\___|_| |_|\\__| |_| |_|\\__,_|_|  |_.__/ \\___/|_|   \n"
  printf "        |___/                                                    \n"
  printf "%b" "${NC}"
  echo ""
  echo "Agent Harbor Installation Script"
  echo "https://agent-harbor.com"
  echo ""

  # Print build provenance if available
  if [[ -n "$BUILD_COMMIT_SHA" ]] || [[ -n "$BUILD_PR_URL" ]]; then
    [[ -n "$BUILD_PR_URL" ]] && echo "* PR: $BUILD_PR_URL"
    [[ -n "$BUILD_COMMIT_SHA" ]] && echo "* Commit: $BUILD_COMMIT_SHA"
    echo ""
  fi

  echo "For installation options and troubleshooting, visit:"
  echo "https://docs.agent-harbor.com/getting-started/installation"
  echo ""
}

usage() {
  cat <<EOF
Agent Harbor Installation Script

Usage:
  curl -fsSL https://install.agent-harbor.com | bash
  curl -fsSL https://install.agent-harbor.com | bash -s -- [OPTIONS]

Options:
  --nix               Force Nix-based installation
  --native            Force native package manager installation
  --auto              Auto-detect best method (default: prefer native)
  --with-agents       Install AI coding agents without prompting (Nix only)
  --without-agents    Skip AI coding agent installation (Nix only)
  --variant NAME      Package variant (agent-harbor, agent-harbor-cli, agent-harbor-fs)
  --version VERSION   Specific version to install (default: latest)
  --yes, -y           Skip confirmation prompts (same as --no-confirm)
  --no-confirm        Skip confirmation prompts (for automation)
  --verbose           Enable verbose debug output
  -h, --help          Show this help message

Environment Variables:
  NO_CONFIRM=true     Same as --yes / --no-confirm
  NO_COLOR=true       Disable colored output
EOF
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --nix) INSTALL_MODE="nix"; shift ;;
    --native) INSTALL_MODE="native"; shift ;;
    --auto) INSTALL_MODE="auto"; shift ;;
    --variant) PACKAGE_VARIANT="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --with-agents) INSTALL_AGENTS="yes"; shift ;;
    --without-agents) INSTALL_AGENTS="no"; shift ;;
    --yes|-y) NO_CONFIRM="true"; shift ;;
    --no-confirm) NO_CONFIRM="true"; shift ;;
    --verbose) VERBOSE="true"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "Unknown option: $1" ;;
    esac
  done
}

# Try Nix backend
# Returns 0 on success, 1 on failure
try_nix_install() {
  if ! run_nix_backend; then
    return 1
  fi
  info "Nix installation completed successfully"
  return 0
}

# Try native backend
# Returns 0 on success, 1 on failure
try_native_install() {
  info "Attempting native package installation..."
  if ! run_native_backend; then
    return 1
  fi
  info "Native installation completed successfully"
  return 0
}

# Auto-detect: prefer native, fallback to Nix
auto_install() {
  info "Auto-detecting best installation method..."

  # Ensure Nix is in PATH first (in case it was installed previously but PATH not set)
  ensure_nix_profile_in_path

  # 1. Existing Nix? Use it (developer fast path)
  debug "Checking if Nix is installed..."
  if check_nix_installed; then
    info "Nix detected - using Nix install"
    debug "Running try_nix_install..."
    if try_nix_install; then return 0; fi
    warn "Nix install failed, trying native..."
  else
    debug "Nix not found in PATH"
  fi

  # 2. Prefer native packages (no Nix needed for users)
  debug "Trying native installation..."
  # Suppress stderr in non-verbose mode to avoid cluttering output
  if [[ "$VERBOSE" == "true" ]]; then
    if try_native_install; then return 0; fi
  else
    if try_native_install 2>/dev/null; then return 0; fi
  fi
  debug "Native installation not available"

  # 3. Fallback to installing Nix
  warn "Native packages not available, will install via Nix"
  if try_nix_install; then return 0; fi

  die "Both installation methods failed"
}

main() {
  parse_args "$@"

  # An Intel Mac has nothing to install: stop before any check, prompt or
  # download. The native and Nix backends also refuse it, but they run under
  # `if` (errexit is off there), so this gate is the one that stops the script
  # (PKG-AREQ4, specs/Packaging.md).
  require_apple_silicon_on_macos

  # Check if already installed (skips install if true)
  check_existing_installation || return 0

  print_banner

  # If no install mode specified, prompt interactively or fall back to auto
  if [[ -z "$INSTALL_MODE" ]]; then
    if ! is_non_interactive; then
      # Interactive terminal: show system checks and let user choose
      if ! prompt_install_method; then
        die "Installation method selection failed"
      fi
    else
      # Non-interactive (CI, piped): silently auto-detect
      INSTALL_MODE="auto"
    fi
  fi

  local confirm_status="yes"
  [[ "$NO_CONFIRM" == "true" ]] && confirm_status="no"
  info "Mode: $INSTALL_MODE | Version: $VERSION | Variant: $PACKAGE_VARIANT | Confirm: $confirm_status"

  case "$INSTALL_MODE" in
    nix)
      try_nix_install || die "Nix install failed"
      # Offer AI coding agent installation (Nix only)
      prompt_agent_install || true
      ;;
    native) try_native_install || die "Native install failed" ;;
    auto)
      auto_install || die "Installation failed"
      # Offer agents if Nix was used (auto may have chosen Nix)
      if [[ "$INSTALL_MODE" == "nix" ]] || check_nix_installed 2>/dev/null; then
        prompt_agent_install || true
      fi
      ;;
    *) die "Unknown mode: $INSTALL_MODE" ;;
  esac

  # Verify installation using shared function (don't fail if just PATH issue)
  verify_installation || true
}

main "$@"
BASH

chmod +x "$OUTPUT_DIR/install.sh"

# Ensure the domain root serves the installer content directly.
# Cloudflare Pages applies this rewrite so `curl https://install.agent-harbor.com`
# returns the bundled script without requiring `/install.sh`.
cat >"$OUTPUT_DIR/_redirects" <<'REDIRECTS'
/ /install.sh 200
REDIRECTS

echo "Bundled install script generated at: $OUTPUT_DIR/install.sh"
echo "Script size: $(wc -c <"$OUTPUT_DIR/install.sh") bytes"
