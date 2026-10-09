#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bump the Agent Harbor version across all version locations.
#
# This script updates:
#   - Cargo.toml (workspace.package.version)
#   - All project package.json files
#   - macOS Info.plist files (CFBundleShortVersionString and CFBundleVersion)
#   - The lockfiles of both first-party Cargo workspaces: the root Cargo.lock
#     and platform/Cargo.lock (via scripts/refresh-cargo-locks.py)
#   - The published OpenAPI contract, public-repo/api/openapi.json, whose
#     info.version is the workspace version (see regenerate_openapi below)
#
# The lockfile step is not optional bookkeeping. `platform/` is a separate Cargo
# workspace that depends on root crates by relative path, so the workspace
# version is pinned inside `platform/Cargo.lock` as well as the root lock.
# Bumping the version without refreshing both leaves the platform lock pinning
# the OLD version, which fails `scripts/hooks/check-cargo-lock.py` on every
# subsequent commit (this is what happened at 0.4.0 -> 0.5.0, e214be408).
#
# The repository's other tracked lockfiles are intentionally untouched: the
# golden-test-crate fixture and the vendored agent-client-protocol-schema are
# each their own workspace root, so neither carries the workspace version and
# neither can be invalidated by a bump. See refresh-cargo-locks.py's header.
#
# Usage:
#   ./scripts/bump-version.sh <major|minor|patch>
#   ./scripts/bump-version.sh --set X.Y.Z
#
# Examples:
#   ./scripts/bump-version.sh patch    # 0.1.0 -> 0.1.1
#   ./scripts/bump-version.sh minor    # 0.1.0 -> 0.2.0
#   ./scripts/bump-version.sh major    # 0.1.0 -> 1.0.0
#   ./scripts/bump-version.sh --set 2.0.0

set -euo pipefail

# Script directory for relative paths
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Color output helpers
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

info() { echo -e "${BLUE}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[OK]${NC} $*"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

# Refuse to run unless PROJECT_ROOT looks like an Agent Harbor checkout.
#
# The resolution above has one silent failure mode, and it is reachable:
# `dirname` understands only `/`, so when the script is spawned by a
# *Windows-style* absolute path (`bash 'C:\...\scripts\bump-version.sh'`, which
# is what Python's `str(Path)` produces under the native CPython in
# `scripts/windows-devenv/`) `dirname` returns `.`. SCRIPT_DIR then becomes the
# CURRENT DIRECTORY, PROJECT_ROOT becomes its parent, and every path below --
# the Cargo.toml that is rewritten, the package.json list, the refresher that is
# invoked -- points at a tree that has nothing to do with the release.
#
# What the probes below DO establish: PROJECT_ROOT is the root of a Cargo
# workspace that carries a workspace version, and it ships this repository's
# lockfile refresher. That is enough to rule out the class the `dirname`
# collapse actually lands in -- a directory that is not an Agent Harbor checkout
# at all, typically `%TEMP%` or some caller's unrelated parent -- and it turns
# what used to be `grep: .../Cargo.toml: No such file or directory` followed by
# unpredictable downstream damage into a refusal that names PROJECT_ROOT.
#
# What they do NOT establish is identity, and this comment used to claim
# otherwise. Two paths and a grep anchor are a heuristic. A checkout of a fork
# or a second clone passes -- and must, because the script is meant to work
# there -- and so would any unrelated directory that happened to hold both
# markers. The first probe alone was weaker still: it was satisfied by ANY
# Cargo workspace, so a foreign workspace in the cwd's parent was rewritten
# (Cargo.toml and package.json both) before the run died at the refresh step.
# Read the guard as "not pointed at something that is plainly not a checkout",
# never as "can only run against this repository".
#
# `scripts/refresh-cargo-locks.py` is the second probe rather than some
# repository-specific sentinel because this script already invokes it
# unconditionally (see `refresh_cargo_locks` below). The guard therefore asserts
# a precondition the script genuinely has: a root without that file cannot
# complete a bump anyway, and refusing up front is strictly better than failing
# at the refresh with three manifests already rewritten. That also preserves the
# property the `[workspace.package]` probe has -- it greps the same anchor as
# `get_current_version` -- of never refusing a root the script could have
# handled.
#
# The fix on the caller's side is to spawn this script by a relative or
# POSIX-style path (`bash scripts/bump-version.sh`), which every bash resolves
# correctly; this guard is what turns the mistake into a diagnosable error
# instead of damage.
#
# The refusal names the condition that failed. A message that says only
# "missing or carries no [workspace.package]" is actively misleading in the
# foreign-workspace case, where the reader can see that section in the file the
# message points at.
root_probe_failure=""
if [[ ! -f "${PROJECT_ROOT}/Cargo.toml" ]]; then
  root_probe_failure="${PROJECT_ROOT}/Cargo.toml does not exist,"
  root_probe_failure+=" so PROJECT_ROOT is not a Cargo workspace root."
elif ! grep -q '^\[workspace\.package\]' "${PROJECT_ROOT}/Cargo.toml"; then
  root_probe_failure="${PROJECT_ROOT}/Cargo.toml carries no [workspace.package]"
  root_probe_failure+=" section, so PROJECT_ROOT is not a versioned workspace root."
elif [[ ! -f "${PROJECT_ROOT}/scripts/refresh-cargo-locks.py" ]]; then
  root_probe_failure="${PROJECT_ROOT}/scripts/refresh-cargo-locks.py does not exist,"
  root_probe_failure+=" so PROJECT_ROOT is a Cargo workspace but not an Agent Harbor"
  root_probe_failure+=" checkout -- and the lockfile refresh this bump ends with"
  root_probe_failure+=" could not run there."
fi
if [[ -n "${root_probe_failure}" ]]; then
  error "Could not locate the Agent Harbor repository root."
  error "  script      : ${BASH_SOURCE[0]}"
  error "  SCRIPT_DIR  : ${SCRIPT_DIR}"
  error "  PROJECT_ROOT: ${PROJECT_ROOT}"
  error "${root_probe_failure}"
  error "Nothing was modified."
  error "Run the script by a relative path from the repository root"
  error "(e.g. 'bash scripts/bump-version.sh minor'); a Windows-style absolute"
  error "path defeats 'dirname' and resolves SCRIPT_DIR to the current directory."
  exit 1
fi

# In-place sed that works with both GNU and BSD sed.
#
# The two disagree about `-i`: BSD sed requires a backup suffix argument (the
# familiar `-i ''`), GNU sed takes the suffix only when it is ATTACHED to the
# flag and otherwise consumes `''` as the script. `uname` is the wrong probe
# for the difference — on macOS inside this repository's Nix dev shell `sed` is
# GNU sed, so the Darwin branch failed with `sed: can't read /^\[workspace…`
# and aborted the bump before any file was touched. Ask the binary what it is.
sed_inplace() {
  local expression="$1"
  local file="$2"
  if sed --version >/dev/null 2>&1; then
    sed -i "$expression" "$file"
  else
    sed -i '' "$expression" "$file"
  fi
}

# Package.json files to update (relative to project root)
# Excludes: vendor/, node_modules/, .yarn/sdks/
PACKAGE_JSON_FILES=(
  "electron-app/package.json"
  "apps/agent-harbor.com/package.json"
  "apps/docs.agent-harbor.com/package.json"
  "webui/app/package.json"
  "webui/mock-server/package.json"
  "webui/shared/package.json"
  "webui/e2e-tests/package.json"
  "js-libs/sse-client/package.json"
  "js-libs/milestones-file/package.json"
  "js-libs/rest-client/package.json"
  "packages/loop-driver/package.json"
)

# Info.plist files to update (relative to project root)
INFO_PLIST_FILES=(
  "apps/macos/AgentHarbor/AgentHarbor/Info.plist"
  "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/Info.plist"
)

usage() {
  cat <<EOF
Usage: $0 <command>

Commands:
  major       Bump major version (X.0.0)
  minor       Bump minor version (0.X.0)
  patch       Bump patch version (0.0.X)
  --set X.Y.Z Set version to specific value
  --show      Show current version

Examples:
  $0 patch           # 0.1.0 -> 0.1.1
  $0 minor           # 0.1.0 -> 0.2.0
  $0 major           # 0.1.0 -> 1.0.0
  $0 --set 2.0.0     # Set to 2.0.0
  $0 --show          # Display current version
EOF
}

# Get current version from Cargo.toml
get_current_version() {
  grep -A5 '^\[workspace\.package\]' "${PROJECT_ROOT}/Cargo.toml" |
    grep '^version' |
    head -1 |
    sed 's/.*"\([^"]*\)".*/\1/'
}

# Parse version into components
parse_version() {
  local version="$1"
  if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    error "Invalid version format: $version (expected X.Y.Z)"
    exit 1
  fi
  echo "$version"
}

# Bump version based on type
bump_version() {
  local current="$1"
  local bump_type="$2"

  local major minor patch
  IFS='.' read -r major minor patch <<<"$current"

  case "$bump_type" in
  major)
    major=$((major + 1))
    minor=0
    patch=0
    ;;
  minor)
    minor=$((minor + 1))
    patch=0
    ;;
  patch)
    patch=$((patch + 1))
    ;;
  *)
    error "Unknown bump type: $bump_type"
    exit 1
    ;;
  esac

  echo "${major}.${minor}.${patch}"
}

# Update Cargo.toml workspace version
update_cargo_toml() {
  local new_version="$1"
  local cargo_file="${PROJECT_ROOT}/Cargo.toml"

  info "Updating Cargo.toml..."

  # Use sed to update the version in [workspace.package] section
  # Match the version line that comes after [workspace.package]
  sed_inplace \
    "/^\[workspace\.package\]/,/^\[/ s/^version = \"[^\"]*\"/version = \"${new_version}\"/" \
    "$cargo_file"

  success "  Updated Cargo.toml to ${new_version}"
}

# Update a package.json file
update_package_json() {
  local file="$1"
  local new_version="$2"
  local full_path="${PROJECT_ROOT}/${file}"

  if [[ ! -f "$full_path" ]]; then
    warn "  Skipping missing file: $file"
    return
  fi

  # Use jq if available, otherwise use sed
  if command -v jq >/dev/null 2>&1; then
    local tmp_file
    tmp_file=$(mktemp)
    if ! jq ".version = \"${new_version}\"" "$full_path" >"$tmp_file"; then
      rm -f "$tmp_file"
      error "Could not rewrite the version in $file with jq."
      exit 1
    fi
    # Copy rather than mv, as regenerate_openapi does: mktemp creates the file
    # 0600, and mv would replace the package.json with that inode, leaving a
    # tracked file unreadable to group/other (and recorded as a mode change if
    # the checkout tracks permissions). Writing through the existing file keeps
    # its mode and ownership.
    cat "$tmp_file" >"$full_path"
    rm -f "$tmp_file"
  else
    sed_inplace "s/\"version\": \"[^\"]*\"/\"version\": \"${new_version}\"/" "$full_path"
  fi

  success "  Updated $file"
}

# Update Info.plist file
update_info_plist() {
  local file="$1"
  local new_version="$2"
  local full_path="${PROJECT_ROOT}/${file}"

  if [[ ! -f "$full_path" ]]; then
    warn "  Skipping missing file: $file"
    return
  fi

  # Extract major.minor for CFBundleShortVersionString
  local short_version
  short_version=$(echo "$new_version" | cut -d. -f1,2)

  # Get current build number and increment it
  local current_build
  current_build=$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$full_path" 2>/dev/null || echo "0")
  local new_build=$((current_build + 1))

  # Update using PlistBuddy (macOS) or sed (Linux)
  if command -v /usr/libexec/PlistBuddy >/dev/null 2>&1; then
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString ${short_version}" "$full_path"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion ${new_build}" "$full_path"
  else
    # No PlistBuddy (i.e. not macOS): edit the XML directly.
    sed_inplace \
      "/<key>CFBundleShortVersionString<\/key>/{ n; s/<string>[^<]*<\/string>/<string>${short_version}<\/string>/; }" \
      "$full_path"
    sed_inplace \
      "/<key>CFBundleVersion<\/key>/{ n; s/<string>[^<]*<\/string>/<string>${new_build}<\/string>/; }" \
      "$full_path"
  fi

  success "  Updated $file (${short_version}, build ${new_build})"
}

# Regenerate both first-party Cargo lockfiles so neither keeps pinning the old
# version. (The fixture and vendored locks are separate workspace roots that do
# not carry the workspace version -- see refresh-cargo-locks.py's header.)
#
# Hard failure on purpose. The alternative — warn and continue — produces a
# commit whose root lock says the new version and whose platform lock says the
# old one, and the developer only finds out when an unrelated commit trips the
# lock gate. If the platform submodule is not checked out, the refresher says so
# and exits non-zero; initialize it and re-run rather than committing half a
# version bump.
refresh_cargo_locks() {
  info "Refreshing Cargo lockfiles (root + platform/ submodule)..."
  if ! python3 "${PROJECT_ROOT}/scripts/refresh-cargo-locks.py"; then
    error "Cargo lockfile refresh failed — the version bump is INCOMPLETE."
    error "Fix the problem above and re-run, or revert with: git checkout -- ."
    exit 1
  fi
  success "  Refreshed the root and platform/ Cargo.lock files"
}

# The published OpenAPI contract, relative to PROJECT_ROOT.
OPENAPI_GOLDEN="public-repo/api/openapi.json"

# Regenerate the published OpenAPI contract from the contract crate.
#
# utoipa fills `info.version` from CARGO_PKG_VERSION, so the generated schema
# carries the workspace version, and the golden tests in
# crates/ah-rest-api-contract/tests/public_contract_tests.rs require the
# committed file to equal the generated one exactly. The version is meaningful
# there: it is what API consumers read to learn which release the contract
# describes. A bump that leaves the file alone turns those tests red on the
# very next run (this happened at 0.6.1 -> 0.6.4 and again at 0.6.4 -> 0.6.5).
#
# The `dump_openapi` example calls the same `openapi_schema()` with the same
# pretty-printing as `ah server --dump-openapi` (the command the public sync
# workflow uses), so the output is byte-identical, but it compiles only the
# contract crate instead of the whole CLI.
#
# `--locked` is correct because this runs after refresh_cargo_locks. The output
# goes to a temporary file first so that a failed build cannot truncate the
# committed contract.
#
# A root without the golden file has nothing to keep in sync, so the step is
# skipped there (the lockfile-refresh test fixture is such a root). Where the
# file exists, failure is fatal, for the same reason the lock refresh is.
regenerate_openapi() {
  local golden="${PROJECT_ROOT}/${OPENAPI_GOLDEN}"
  if [[ ! -f "$golden" ]]; then
    warn "  ${OPENAPI_GOLDEN} does not exist; skipping OpenAPI regeneration"
    return
  fi

  info "Regenerating ${OPENAPI_GOLDEN}..."
  local tmp_file
  tmp_file=$(mktemp)
  if ! cargo run --quiet --locked --example dump_openapi -p ah-rest-api-contract >"$tmp_file"; then
    rm -f "$tmp_file"
    error "OpenAPI regeneration failed — the version bump is INCOMPLETE."
    error "${OPENAPI_GOLDEN} still carries the old version, so the"
    error "ah-rest-api-contract golden tests will fail. Fix the problem above"
    error "and re-run, or revert with: git checkout -- ."
    exit 1
  fi
  # Copy rather than mv: mktemp creates the file 0600, and mv would carry that
  # mode onto the committed contract.
  cat "$tmp_file" >"$golden"
  rm -f "$tmp_file"
  success "  Regenerated ${OPENAPI_GOLDEN}"
}

# Main logic
main() {
  if [[ $# -lt 1 ]]; then
    usage
    exit 1
  fi

  cd "$PROJECT_ROOT"

  local command="$1"
  local new_version=""

  case "$command" in
  --show | -s)
    get_current_version
    exit 0
    ;;
  --set)
    if [[ $# -lt 2 ]]; then
      error "Missing version argument for --set"
      usage
      exit 1
    fi
    new_version=$(parse_version "$2")
    ;;
  major | minor | patch)
    local current_version
    current_version=$(get_current_version)
    new_version=$(bump_version "$current_version" "$command")
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    error "Unknown command: $command"
    usage
    exit 1
    ;;
  esac

  local current_version
  current_version=$(get_current_version)

  echo ""
  info "Version bump: ${current_version} -> ${new_version}"
  echo ""

  # Update Cargo.toml
  update_cargo_toml "$new_version"

  # Update package.json files
  info "Updating package.json files..."
  for pkg_file in "${PACKAGE_JSON_FILES[@]}"; do
    update_package_json "$pkg_file" "$new_version"
  done

  # Update Info.plist files
  info "Updating Info.plist files..."
  for plist_file in "${INFO_PLIST_FILES[@]}"; do
    update_info_plist "$plist_file" "$new_version"
  done

  # Must run AFTER update_cargo_toml: it re-resolves against the new version.
  refresh_cargo_locks

  # Must run AFTER refresh_cargo_locks: it builds with --locked.
  regenerate_openapi

  echo ""
  success "Version bumped to ${new_version}"
  echo ""
  info "Next steps:"
  echo "  1. Review changes: git diff && git -C platform diff"
  echo "  2. Commit the platform lock IN THE SUBMODULE first, then bump the gitlink:"
  echo "       git -C platform commit -m \"chore(release): refresh Cargo.lock for ${new_version}\" Cargo.lock"
  echo "  3. Commit: git add -A && git commit -m \"chore(release): Bump version to ${new_version}\""
  echo "  4. Create tag: just create-version-tag"
}

main "$@"
