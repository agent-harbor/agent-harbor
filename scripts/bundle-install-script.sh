#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle the install script (install/) into the single self-contained file
# served at https://install.agent-harbor.com.
#
# The bundle is:
#   1. the POSIX sh entry, install/posix-entry.sh, so `curl -fsSL https://install.agent-harbor.com | sh`
#      works whatever sh is (dash on Debian/Ubuntu, busybox ash on Alpine). It
#      finds bash, offering `apk add bash` on Alpine, and runs
#   2. the bash installer, carried as a quoted here-document: install/lib/common.sh,
#      install/install-nix.sh, install/install-native.sh and install/install.sh,
#      in that order, each without its `# >>> install-dev-only` block (the
#      `source` lines and the backends' standalone entry points). The
#      dispatcher is install/install.sh's own usage, parse_args and main; the
#      bundler adds no shell function of its own.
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

# The line that ends the here-document carrying the bash installer. A body
# line equal to it would end the here-document early and run the rest of the
# installer as sh, so the bundler refuses such a body.
AH_BODY_TERMINATOR=AH_INSTALLER_BASH_BODY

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
work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT
body="${work}/body.sh"
bundle="${work}/install.sh"

echo "Generating bundled install script..."
echo "  Output: $OUTPUT_DIR/install.sh"

# embed FILE: append FILE to the body without its shebang, its SPDX line and
# its install-dev-only blocks.
embed() {
  printf '\n# ============================================================================\n'
  printf '# Embedded %s\n' "${1#"$ROOT_DIR"/}"
  printf '# ============================================================================\n'
  sed -e '1{/^#!/d;}' -e '/SPDX-License-Identifier/d' \
    -e '/^# >>> install-dev-only/,/^# <<< install-dev-only/d' "$1"
}

{
  printf 'set -euo pipefail\n\n'
  printf '# Build provenance (embedded at bundle time)\n'
  printf 'BUILD_COMMIT_SHA=%q\n' "${GIT_COMMIT_SHA:-}"
  printf 'BUILD_PR_URL=%q\n' "${GIT_PR_URL:-}"
  printf 'BUILD_IS_PR=%q\n' "${GIT_IS_PR_BUILD:-}"
  for part in install/lib/common.sh install/install-nix.sh install/install-native.sh install/install.sh; do
    embed "${ROOT_DIR}/${part}"
  done
} >"$body"

# Every dev-only block must have closed: an unclosed one drops the rest of
# its file, silently.
for part in install/lib/common.sh install/install-nix.sh install/install-native.sh install/install.sh; do
  opened="$(grep -c '^# >>> install-dev-only' "${ROOT_DIR}/${part}" || true)"
  closed="$(grep -c '^# <<< install-dev-only' "${ROOT_DIR}/${part}" || true)"
  if [[ "$opened" != "$closed" ]]; then
    echo "error: ${part} has ${opened} '# >>> install-dev-only' and ${closed} '# <<< install-dev-only' lines" >&2
    exit 1
  fi
done

# Inject the Nix store paths the caller evaluated (just generate-install-script)
# into their empty defaults in the embedded common.sh.
for var in STORE_PATH_x86_64_linux STORE_PATH_aarch64_linux STORE_PATH_aarch64_darwin \
  STORE_PATH_AGENTS_x86_64_linux STORE_PATH_AGENTS_aarch64_linux STORE_PATH_AGENTS_aarch64_darwin; do
  val="${!var:-}"
  if [[ -n "$val" ]]; then
    sed -i "s|${var}=\"\${${var}:-}\"|${var}=\"\${${var}:-${val}}\"|" "$body"
  fi
done

if grep -qxF "$AH_BODY_TERMINATOR" "$body"; then
  echo "error: the installer contains a line equal to '${AH_BODY_TERMINATOR}', which would end its here-document early" >&2
  exit 1
fi

# The POSIX sh entry (install/posix-entry.sh), with the body in place of its
# placeholder line, inside the here-document that ends at the terminator.
entry="${ROOT_DIR}/install/posix-entry.sh"
if ! grep -qF "<<'${AH_BODY_TERMINATOR}'" "$entry" || ! grep -qxF "$AH_BODY_TERMINATOR" "$entry" ||
  [[ "$(grep -cxF '# @INSTALLER_BODY@' "$entry")" != 1 ]]; then
  echo "error: install/posix-entry.sh must hold one '# @INSTALLER_BODY@' line inside a here-document ending at '${AH_BODY_TERMINATOR}'" >&2
  exit 1
fi
sed -e "/^# @INSTALLER_BODY@\$/{r ${body}" -e 'd;}' "$entry" >"$bundle"

chmod +x "$bundle"
mv "$bundle" "$OUTPUT_DIR/install.sh"

# Ensure the domain root serves the installer content directly.
# Cloudflare Pages applies this rewrite so `curl https://install.agent-harbor.com`
# returns the bundled script without requiring `/install.sh`.
cat >"$OUTPUT_DIR/_redirects" <<'REDIRECTS'
/ /install.sh 200
REDIRECTS

echo "Bundled install script generated at: $OUTPUT_DIR/install.sh"
echo "Script size: $(wc -c <"$OUTPUT_DIR/install.sh") bytes"
