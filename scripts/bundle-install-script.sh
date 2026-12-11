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
#      install/install-native.sh and install/install.sh, in that order, each
#      without its `# >>> install-dev-only` block (the `source` lines and the
#      backends' standalone entry points). The dispatcher is install/install.sh's
#      own usage, parse_args and main; the bundler adds no shell function of its
#      own.
#
# It also writes the Windows install script, install/install.ps1, as
# <output-dir>/install.ps1, and the Cloudflare Pages rewrites that serve it at
# /windows (specs/Packaging.md, "Windows Install Script"), unless
# --without-windows is given. The release passes --without-windows until a
# signed Windows release exists on downloads.agent-harbor.com (release.yml
# generate-install-script), so the public /windows goes live only then.
#
# The bundle also carries the fingerprints of the repository keys it trusts,
# ARCHIVE_KEYRING_FINGERPRINTS, generated here from the trusted keys
# directory (packaging/keys/, one <FINGERPRINT>.asc per key) by
# scripts/archive_keyring.py, which refuses a directory whose file names and
# keys disagree. The installer refuses a served keyring holding any other key
# (specs/Packaging.md § "The release key and its keyring package"). --keys-dir
# bundles another directory's keys: the end-to-end tests pin the throwaway key
# their test repositories are signed with. The bundle reads no environment
# variable for them.
#
# Usage:
#   ./scripts/bundle-install-script.sh [options] [output-dir]
#
# Options:
#   --keys-dir DIR      The trusted keys to pin (default: packaging/keys)
#   --without-windows   Do not write install.ps1 or its /windows rewrites
#   -h, --help          Show this help message
#
# Examples:
#   ./scripts/bundle-install-script.sh
#   GIT_COMMIT_SHA="$(git rev-parse HEAD)" ./scripts/bundle-install-script.sh dist
#
# Besides the pinned keys, the bundle carries nothing built at bundle time
# except its provenance, which the banner prints (set by CI):
#   GIT_COMMIT_SHA      Git commit SHA (short or full)
#   GIT_PR_URL          URL to the pull request (if applicable)

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The line that ends the here-document carrying the bash installer. A body
# line equal to it would end the here-document early and run the rest of the
# installer as sh, so the bundler refuses such a body.
AH_BODY_TERMINATOR=AH_INSTALLER_BASH_BODY

# The installer's files, in the order they are embedded: the library, the
# backend, then the dispatcher (install/install.sh), whose main runs last.
PARTS=(install/lib/common.sh install/install-native.sh install/install.sh)

# Default configuration
OUTPUT_DIR="apps/docs.agent-harbor.com/public"
WITH_WINDOWS=true
KEYS_DIR="${ROOT_DIR}/packaging/keys"

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -h | --help)
    echo "Bundle install scripts into a single self-contained file for deployment"
    echo ""
    echo "Usage: $0 [options] [output-dir]"
    echo ""
    echo "Options:"
    echo "  --keys-dir DIR    The trusted repository keys to pin (default: packaging/keys)"
    echo "  --without-windows Do not write install.ps1 or its /windows rewrites"
    echo "  -h, --help        Show this help message"
    echo ""
    echo "Build provenance, printed by the installer's banner:"
    echo "  GIT_COMMIT_SHA    Git commit SHA"
    echo "  GIT_PR_URL        URL of the pull request (if applicable)"
    echo ""
    echo "Examples:"
    echo "  $0"
    echo "  GIT_COMMIT_SHA=\"\$(git rev-parse HEAD)\" $0 dist"
    exit 0
    ;;
  --without-windows)
    WITH_WINDOWS=false
    shift
    ;;
  --keys-dir)
    [[ $# -ge 2 ]] || {
      echo "--keys-dir needs a directory" >&2
      exit 1
    }
    KEYS_DIR="$2"
    shift 2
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

# The pinned repository keys, one line of fingerprints. archive_keyring.py
# exits non-zero on a keys directory that breaks its rules.
if ! fingerprints="$(python3 -I "${ROOT_DIR}/scripts/archive_keyring.py" fingerprints "$KEYS_DIR")"; then
  echo "error: cannot read the trusted keys in ${KEYS_DIR}" >&2
  exit 1
fi
fingerprints="$(printf '%s\n' "$fingerprints" | tr '\n' ' ' | sed 's/ *$//')"
if [[ ! "$fingerprints" =~ ^[0-9A-F]{40}( [0-9A-F]{40})*$ ]]; then
  echo "error: unexpected fingerprints from ${KEYS_DIR}: ${fingerprints}" >&2
  exit 1
fi
echo "  Pinned repository keys: ${fingerprints}"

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
  printf '\n# The repository keys the installer trusts (generated from the trusted keys directory)\n'
  printf 'ARCHIVE_KEYRING_FINGERPRINTS=%q\n' "$fingerprints"
  for part in "${PARTS[@]}"; do
    embed "${ROOT_DIR}/${part}"
  done
} >"$body"

# Every dev-only block must have closed: an unclosed one drops the rest of
# its file, silently.
for part in "${PARTS[@]}"; do
  opened="$(grep -c '^# >>> install-dev-only' "${ROOT_DIR}/${part}" || true)"
  closed="$(grep -c '^# <<< install-dev-only' "${ROOT_DIR}/${part}" || true)"
  if [[ "$opened" != "$closed" ]]; then
    echo "error: ${part} has ${opened} '# >>> install-dev-only' and ${closed} '# <<< install-dev-only' lines" >&2
    exit 1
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

# The Windows install script. A 200 rule is a rewrite, not a redirect, so
# `irm https://install.agent-harbor.com/windows` gets the script in one
# response; `/windows/` is the same. `_headers` (`/*`) gives both paths
# text/plain. https://developers.cloudflare.com/pages/configuration/redirects/
rm -f "$OUTPUT_DIR/install.ps1"
if [[ "$WITH_WINDOWS" == true ]]; then
  ps1_src="${ROOT_DIR}/install/install.ps1"
  ps1="${work}/install.ps1"
  # Provenance only, and only values that cannot break out of the quotes.
  sha="${GIT_COMMIT_SHA:-}"
  [[ "$sha" =~ ^[0-9a-f]{7,40}$ ]] || sha=""
  pr="${GIT_PR_URL:-}"
  [[ "$pr" =~ ^https://github\.com/[A-Za-z0-9._/-]+$ ]] || pr=""
  for line in "\$AhBuildCommitSha = ''" "\$AhBuildPrUrl = ''" \
    "\$AhDownloadsBase = 'https://downloads.agent-harbor.com'" \
    "\$AhPublisherOrganization = 'Schelling Point Labs Inc'"; do
    if [[ "$(grep -cxF -- "    ${line}" "$ps1_src")" != 1 ]]; then
      echo "error: install/install.ps1 must hold the line '${line}' once (production constants and provenance)" >&2
      exit 1
    fi
  done
  sed -e "s|^    \\\$AhBuildCommitSha = ''\$|    \$AhBuildCommitSha = '${sha}'|" \
    -e "s|^    \\\$AhBuildPrUrl = ''\$|    \$AhBuildPrUrl = '${pr}'|" "$ps1_src" >"$ps1"
  # ASCII only: Windows PowerShell 5.1 decodes a response without a charset
  # as Latin-1 (see the script's header).
  if LC_ALL=C grep -q '[^ -~[:space:]]' "$ps1"; then
    echo "error: install/install.ps1 is not ASCII" >&2
    exit 1
  fi
  # The parse check needs pwsh. The deployments (release.yml, nix-ci.yml)
  # set AH_BUNDLE_REQUIRE_PWSH=1, so a deployed install.ps1 always parsed;
  # local and test bundles without pwsh only warn (the CI lint parses it in
  # tests/install_script_windows_served_test.py and the Pester tests).
  if ! command -v pwsh >/dev/null 2>&1; then
    if [[ "${AH_BUNDLE_REQUIRE_PWSH:-}" == 1 ]]; then
      echo "error: pwsh is needed to check that install.ps1 parses (AH_BUNDLE_REQUIRE_PWSH=1); run under 'nix shell --inputs-from . nixpkgs#powershell'" >&2
      exit 1
    fi
    echo "warning: pwsh is not on PATH, so install.ps1 was not checked to parse" >&2
  elif ! AH_PS1="$ps1" pwsh -NoProfile -NonInteractive -Command '$e = $null; [void] [System.Management.Automation.Language.Parser]::ParseFile($env:AH_PS1, [ref] $null, [ref] $e); if ($e.Count) { $e | ForEach-Object { [Console]::Error.WriteLine($_.ToString()) }; exit 1 }'; then
    echo "error: install/install.ps1 does not parse" >&2
    exit 1
  fi
  mv "$ps1" "$OUTPUT_DIR/install.ps1"
  printf '%s\n' '/windows /install.ps1 200' '/windows/ /install.ps1 200' >>"$OUTPUT_DIR/_redirects"
  echo "Windows install script generated at: $OUTPUT_DIR/install.ps1 (served at /windows)"
fi

echo "Bundled install script generated at: $OUTPUT_DIR/install.sh"
echo "Script size: $(wc -c <"$OUTPUT_DIR/install.sh") bytes"
