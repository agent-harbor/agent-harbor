#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage macOS CLI tarballs and Homebrew cask into the public homebrew-tap
# repository on a temporary release-assets branch. A workflow in that
# repository publishes the tarballs as GitHub release assets (the nixpkgs
# darwin package downloads the CLI tarball from there) and updates the cask
# using its own GITHUB_TOKEN. The cask is the one Homebrew package: the
# CLI-only formula is retired (BPP-M2p, specs/Packaging.md PKG-AREQ10).
#
# macOS is Apple Silicon only (specs/Packaging.md, PKG-AREQ4): the cask is
# staged for arm64 with one DMG checksum and no Intel branch. The arm64 DMG is
# required, because the cask is a public channel (PKG-AREQ1) and a release must
# not silently leave it out: until v0.6.17 this script staged the cask only when
# an x86_64 DMG hash was also present, which no release has carried since
# v0.4.0, so the tap never had a cask.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

VERSION=""
TARBALL_DIR="dist"
DMG_DIR="dist"
TAP_REPO="git@github.com:agent-harbor/homebrew-tap.git"
BRANCH_PREFIX="release-assets"
DRY_RUN=false

usage() {
  cat <<'EOF'
Usage:
  ./scripts/stage-homebrew-tap-release-assets.sh --version VERSION [OPTIONS]

Options:
  --version VERSION      Release version (accepts 1.2.3 or v1.2.3)
  --tarball-dir DIR      Directory containing ah-macos-*.tar.gz (default: dist)
  --dmg-dir DIR          Directory containing AgentHarbor-<version>-arm64.dmg,
                         required for the cask (default: dist)
  --tap-repo REPO        Homebrew tap remote or local path
                         (default: git@github.com:agent-harbor/homebrew-tap.git)
  --branch-prefix NAME   Prefix for staging branches (default: release-assets)
  --dry-run              Build the staged checkout without pushing
  -h, --help             Show this help message

Environment:
  HOMEBREW_TAP_SSH_KEY   Required when --tap-repo uses SSH
EOF
}

log_info() {
  printf '[INFO] %s\n' "$*"
}

log_error() {
  printf '[ERROR] %s\n' "$*" >&2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --version)
    VERSION="${2:-}"
    shift 2
    ;;
  --tarball-dir)
    TARBALL_DIR="${2:-}"
    shift 2
    ;;
  --dmg-dir)
    DMG_DIR="${2:-}"
    shift 2
    ;;
  --tap-repo)
    TAP_REPO="${2:-}"
    shift 2
    ;;
  --branch-prefix)
    BRANCH_PREFIX="${2:-}"
    shift 2
    ;;
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    log_error "Unknown option: $1"
    usage >&2
    exit 1
    ;;
  esac
done

if [[ -z "$VERSION" ]]; then
  log_error "--version is required"
  usage >&2
  exit 1
fi

VERSION="${VERSION#v}"
RELEASE_TAG="v${VERSION}"
BRANCH_NAME="${BRANCH_PREFIX}/${RELEASE_TAG}"
ARM64_TARBALL="${TARBALL_DIR}/ah-macos-arm64.tar.gz"
X86_64_TARBALL="${TARBALL_DIR}/ah-macos-x86_64.tar.gz"
ARM64_DMG="${DMG_DIR}/AgentHarbor-${VERSION}-arm64.dmg"
CASK_TEMPLATE="${REPO_ROOT}/packaging/homebrew/agent-harbor.rb.cask"
WORKTREE=""
SSH_KEY_PATH=""
KNOWN_HOSTS_PATH=""

cleanup() {
  if [[ -n "$WORKTREE" && -d "$WORKTREE" ]]; then
    rm -rf "$WORKTREE"
  fi
  if [[ -n "$SSH_KEY_PATH" && -f "$SSH_KEY_PATH" ]]; then
    rm -f "$SSH_KEY_PATH"
  fi
}
trap cleanup EXIT

detect_sha256_cmd() {
  if command -v sha256sum >/dev/null 2>&1; then
    echo "sha256sum"
    return 0
  fi

  if command -v shasum >/dev/null 2>&1; then
    echo "shasum -a 256"
    return 0
  fi

  log_error "Neither sha256sum nor shasum is available"
  exit 1
}

compute_sha256() {
  local file_path="$1"
  local checksum output

  output="$(${SHA256_CMD} "${file_path}")"
  IFS=' ' read -r checksum _ <<<"${output}"

  if [[ -z "${checksum}" ]]; then
    log_error "Failed to compute SHA-256 for ${file_path}"
    exit 1
  fi

  printf '%s\n' "${checksum}"
}

uses_ssh_remote() {
  [[ "$1" == git@* || "$1" == ssh://* ]]
}

setup_ssh() {
  if [[ -z "${HOMEBREW_TAP_SSH_KEY:-}" ]]; then
    log_error "HOMEBREW_TAP_SSH_KEY is required for SSH tap remotes"
    exit 1
  fi

  mkdir -p "${HOME}/.ssh"
  chmod 700 "${HOME}/.ssh"

  SSH_KEY_PATH="${RUNNER_TEMP:-/tmp}/homebrew-tap-stage-key"
  KNOWN_HOSTS_PATH="${HOME}/.ssh/known_hosts"

  printf '%s\n' "${HOMEBREW_TAP_SSH_KEY}" >"${SSH_KEY_PATH}"
  chmod 600 "${SSH_KEY_PATH}"
  touch "${KNOWN_HOSTS_PATH}"
  ssh-keyscan github.com >>"${KNOWN_HOSTS_PATH}" 2>/dev/null

  export GIT_SSH_COMMAND="ssh -i ${SSH_KEY_PATH} -o IdentitiesOnly=yes -o UserKnownHostsFile=${KNOWN_HOSTS_PATH} -o StrictHostKeyChecking=yes"
}

# arm64 (Apple Silicon) is required. x86_64 (Intel) is optional: macOS ships
# arm64-only because ort/ONNX Runtime has no x86_64-apple-darwin prebuilt. The
# cask is arm64-only regardless: it never reads an Intel DMG.
if [[ ! -f "$ARM64_TARBALL" ]]; then
  log_error "Missing required arm64 tarball: $ARM64_TARBALL"
  exit 1
fi
if [[ ! -f "$ARM64_DMG" ]]; then
  log_error "Missing required arm64 DMG for the Homebrew cask: $ARM64_DMG"
  exit 1
fi
if [[ ! -f "$CASK_TEMPLATE" ]]; then
  log_error "Missing cask template: $CASK_TEMPLATE"
  exit 1
fi

SHA256_CMD="$(detect_sha256_cmd)"
ARM64_SHA="$(compute_sha256 "${ARM64_TARBALL}")"
X86_64_SHA=""
if [[ -f "$X86_64_TARBALL" ]]; then
  X86_64_SHA="$(compute_sha256 "${X86_64_TARBALL}")"
fi

# DMG sha256 (for the Homebrew cask)
DMG_ARM64_SHA="$(compute_sha256 "${ARM64_DMG}")"

if uses_ssh_remote "$TAP_REPO"; then
  setup_ssh
fi

WORKTREE="$(mktemp -d "${TMPDIR:-/tmp}/homebrew-tap-stage.XXXXXX")"

log_info "Cloning ${TAP_REPO}"
git clone --branch main --single-branch "$TAP_REPO" "$WORKTREE"

git -C "$WORKTREE" checkout -B "$BRANCH_NAME" origin/main
rm -rf "$WORKTREE/.release-staging"
mkdir -p "$WORKTREE/.release-staging"

cp "$ARM64_TARBALL" "$WORKTREE/.release-staging/"
if [[ -f "$X86_64_TARBALL" ]]; then
  cp "$X86_64_TARBALL" "$WORKTREE/.release-staging/"
fi

# Stage release metadata
cat >"$WORKTREE/.release-staging/release.env" <<EOF
VERSION=${VERSION}
RELEASE_TAG=${RELEASE_TAG}
ARM64_SHA256=${ARM64_SHA}
X86_64_SHA256=${X86_64_SHA}
DMG_ARM64_SHA256=${DMG_ARM64_SHA}
EOF

# Stage the Homebrew cask with the release version and the arm64 DMG checksum.
# The template has a placeholder version and an all-zero checksum; a sed that
# matched nothing would stage the placeholder, so the result is checked.
log_info "Staging Homebrew cask (Apple Silicon only) with updated version and checksum"
mkdir -p "$WORKTREE/Casks"
sed \
  -e "s/^\([[:space:]]*version \)\"0\.0\.0\"/\1\"${VERSION}\"/" \
  -e "s/^\([[:space:]]*sha256 \)\"0\{64\}\"/\1\"${DMG_ARM64_SHA}\"/" \
  "$CASK_TEMPLATE" \
  >"$WORKTREE/Casks/agent-harbor.rb"
if ! grep -q "^[[:space:]]*version \"${VERSION}\"\$" "$WORKTREE/Casks/agent-harbor.rb" ||
  ! grep -q "^[[:space:]]*sha256 \"${DMG_ARM64_SHA}\"\$" "$WORKTREE/Casks/agent-harbor.rb"; then
  log_error "The cask template did not take the version and checksum; check packaging/homebrew/agent-harbor.rb.cask"
  exit 1
fi

git -C "$WORKTREE" config user.name "github-actions[bot]"
git -C "$WORKTREE" config user.email "41898282+github-actions[bot]@users.noreply.github.com"
git -C "$WORKTREE" add .release-staging Casks
git -C "$WORKTREE" commit -F - <<EOF
chore(release): stage macOS tarballs and cask for ${RELEASE_TAG}

Stage the standalone macOS CLI tarballs, Homebrew cask, and release metadata
for ${RELEASE_TAG} so the public homebrew-tap workflow can publish GitHub
release assets and update the Homebrew cask.
EOF

log_info "Prepared branch ${BRANCH_NAME}"
log_info "  tarball arm64 sha256:  ${ARM64_SHA}"
log_info "  tarball x86_64 sha256: ${X86_64_SHA}"
log_info "  dmg arm64 sha256:  ${DMG_ARM64_SHA}"

if [[ "$DRY_RUN" == "true" ]]; then
  log_info "Dry run complete; branch was not pushed"
  exit 0
fi

git -C "$WORKTREE" push --force origin "HEAD:${BRANCH_NAME}"
log_info "Pushed ${BRANCH_NAME} to ${TAP_REPO}"
