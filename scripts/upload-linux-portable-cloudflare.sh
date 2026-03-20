#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Upload versioned Linux portable tarballs to Cloudflare R2 for public
# downloads.
#
# Mirrors the macOS upload script (upload-macos-cloudflare.sh) but for
# Linux portable binaries. Versioned paths get immutable cache headers;
# "latest" aliases get no-cache headers.
#
# Usage:
#   ./scripts/upload-linux-portable-cloudflare.sh --version 1.2.3
#   ./scripts/upload-linux-portable-cloudflare.sh --version 1.2.3 --artifact-dir dist
#   ./scripts/upload-linux-portable-cloudflare.sh --version 1.2.3 --dry-run

set -euo pipefail

ARTIFACT_DIR="dist"
VERSION=""
DRY_RUN=false

DOWNLOADS_BUCKET="${DOWNLOADS_BUCKET:-downloads-agent-harbor}"
DOWNLOADS_DOMAIN="${DOWNLOADS_DOMAIN:-downloads.agent-harbor.com}"
DOWNLOADS_PREFIX="${DOWNLOADS_PREFIX:-linux}"

RED=''
GREEN=''
YELLOW=''
BLUE=''
NC=''

if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
fi

log_info() {
  printf '%b[INFO]%b %s\n' "${BLUE}" "${NC}" "$*"
}

log_error() {
  printf '%b[ERROR]%b %s\n' "${RED}" "${NC}" "$*" >&2
}

usage() {
  cat <<EOF
Upload versioned Linux portable tarballs to Cloudflare R2.

Usage:
  $0 --version VERSION [OPTIONS]

Options:
  --version VERSION       Release version (accepts 1.2.3 or v1.2.3)
  --artifact-dir DIR      Directory containing artifacts (default: dist)
  --dry-run               Show intended uploads without requiring credentials
  -h, --help              Show this help message

Environment Variables:
  CLOUDFLARE_ACCOUNT_ID   Required for actual uploads
  R2_ACCESS_KEY_ID        Required for actual uploads
  R2_SECRET_ACCESS_KEY    Required for actual uploads
  DOWNLOADS_BUCKET        Optional R2 bucket name (default: downloads-agent-harbor)
  DOWNLOADS_DOMAIN        Optional public domain (default: downloads.agent-harbor.com)
  DOWNLOADS_PREFIX        Optional prefix under the bucket (default: linux)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --version)
    VERSION="${2:-}"
    shift 2
    ;;
  --artifact-dir)
    ARTIFACT_DIR="${2:-}"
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

if [[ -z "${VERSION}" ]]; then
  log_error "--version is required"
  usage >&2
  exit 1
fi

VERSION="${VERSION#v}"
REMOTE_PREFIX="${DOWNLOADS_PREFIX}/v${VERSION}"
LATEST_PREFIX="${DOWNLOADS_PREFIX}/latest"
RCLONE_CONFIG=""

cleanup() {
  if [[ -n "${RCLONE_CONFIG}" ]] && [[ -f "${RCLONE_CONFIG}" ]]; then
    rm -f "${RCLONE_CONFIG}"
  fi
}
trap cleanup EXIT

require_env() {
  local name="$1"
  if [[ -z "${!name:-}" ]]; then
    log_error "Required environment variable not set: ${name}"
    exit 1
  fi
}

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

create_rclone_config() {
  RCLONE_CONFIG="$(mktemp)"
  cat >"${RCLONE_CONFIG}" <<EOF
[r2]
type = s3
provider = Cloudflare
access_key_id = ${R2_ACCESS_KEY_ID}
secret_access_key = ${R2_SECRET_ACCESS_KEY}
endpoint = https://${CLOUDFLARE_ACCOUNT_ID}.r2.cloudflarestorage.com
acl = private
no_check_bucket = true
EOF
}

# Upload a single file to R2 with versioned and latest paths.
#   upload_artifact <local_path> <remote_filename> <latest_filename> <content_type>
upload_artifact() {
  local local_path="$1"
  local remote_filename="$2"
  local latest_filename="$3"
  local content_type="$4"

  local checksum
  checksum="$(${SHA256_CMD} "${local_path}" | awk '{print $1}')"
  local versioned_url="https://${DOWNLOADS_DOMAIN}/${REMOTE_PREFIX}/${remote_filename}"
  local latest_url="https://${DOWNLOADS_DOMAIN}/${LATEST_PREFIX}/${latest_filename}"

  log_info "${remote_filename}"
  printf '  sha256: %s\n' "${checksum}"
  printf '  versioned url: %s\n' "${versioned_url}"
  printf '  latest url:    %s\n' "${latest_url}"

  if [[ "${DRY_RUN}" == "true" ]]; then
    return 0
  fi

  rclone copyto \
    --config="${RCLONE_CONFIG}" \
    --header-upload="Cache-Control: public, max-age=31536000, immutable" \
    --header-upload="Content-Type: ${content_type}" \
    "${local_path}" \
    "r2:${DOWNLOADS_BUCKET}/${REMOTE_PREFIX}/${remote_filename}"

  rclone copyto \
    --config="${RCLONE_CONFIG}" \
    --header-upload="Cache-Control: no-cache, max-age=0, must-revalidate" \
    --header-upload="Content-Type: ${content_type}" \
    "${local_path}" \
    "r2:${DOWNLOADS_BUCKET}/${LATEST_PREFIX}/${latest_filename}"
}

# Collect portable tarballs
mapfile -t TARBALLS < <(find "${ARTIFACT_DIR}" -maxdepth 1 -type f -name 'agent-harbor-portable-*.tar.gz' | sort)

if [[ "${#TARBALLS[@]}" -eq 0 ]]; then
  log_error "No portable Linux tarballs found in ${ARTIFACT_DIR} (looked for agent-harbor-portable-*.tar.gz)"
  exit 1
fi

SHA256_CMD="$(detect_sha256_cmd)"

if [[ "${DRY_RUN}" == "false" ]]; then
  require_env CLOUDFLARE_ACCOUNT_ID
  require_env R2_ACCESS_KEY_ID
  require_env R2_SECRET_ACCESS_KEY

  if ! command -v rclone >/dev/null 2>&1; then
    log_error "rclone is required for uploads"
    exit 1
  fi

  create_rclone_config
fi

log_info "Preparing Linux portable tarball upload for version ${VERSION}"
log_info "Target bucket: ${DOWNLOADS_BUCKET}"
log_info "Target prefix: ${REMOTE_PREFIX}"
log_info "Latest prefix: ${LATEST_PREFIX}"

for tarball in "${TARBALLS[@]}"; do
  filename="$(basename "${tarball}")"
  # Extract arch from filename: agent-harbor-portable-VERSION-ARCH-linux.tar.gz
  # Latest alias: agent-harbor-portable-latest-ARCH-linux.tar.gz
  latest_filename="${filename//${VERSION}/latest}"
  upload_artifact "${tarball}" "${filename}" "${latest_filename}" "application/gzip"
done

if [[ "${DRY_RUN}" == "true" ]]; then
  log_info "Dry run complete"
else
  log_info "Linux portable tarballs uploaded successfully"
fi
