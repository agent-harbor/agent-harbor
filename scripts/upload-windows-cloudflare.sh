#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Upload the signed Windows MSIs of a release to Cloudflare R2, channel 3 of
# specs/Packaging.md (downloads.agent-harbor.com), for the Windows install
# script (install/install.ps1):
#
#   windows/v<ver>/AgentHarbor-<ver>-x64.msi      immutable
#   windows/v<ver>/AgentHarbor-<ver>-arm64.msi    immutable, with --include-arm64 only
#   windows/v<ver>/SHA256SUMS                     immutable
#   windows/latest/SHA256SUMS                     no-cache, written LAST
#
# SHA256SUMS is computed here, from the files being uploaded (the signed
# ones, downloaded by the publish job), never from build output. The latest
# file is written last, so a reader never sees a latest that names a file not
# yet uploaded. There are no latest MSIs: the script reads the version from
# windows/latest/SHA256SUMS, whose file names carry it.
#
# The release job runs this only when the installers were signed and
# verified (release.yml, build-windows-x64 output `signed`). arm64 is left
# out until a real arm64 build exists: today the arm64 MSI carries x64 CLI
# binaries (issues/2026-11-12-the-windows-x64-release-job-also-builds-and-publishes-arm64-installers-whose-cli-binaries-are-x64.org).
#
# Usage:
#   ./scripts/upload-windows-cloudflare.sh --version 1.2.3 [--artifact-dir dist] [--include-arm64] [--dry-run]
#
# Input files (electron-builder's names): "Agent Harbor <ver>.msi" (x64) and
# "Agent Harbor <ver> arm64.msi".
#
# Environment: CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY
# (not needed with --dry-run); WINDOWS_DOWNLOADS_BUCKET (default
# downloads-agent-harbor), WINDOWS_DOWNLOADS_PREFIX (default windows).

set -euo pipefail

ARTIFACT_DIR="dist"
VERSION=""
DRY_RUN=false
INCLUDE_ARM64=false
BUCKET="${WINDOWS_DOWNLOADS_BUCKET:-downloads-agent-harbor}"
PREFIX="${WINDOWS_DOWNLOADS_PREFIX:-windows}"

die() {
  printf '[ERROR] %s\n' "$*" >&2
  exit 1
}

usage() { sed -n '/^# Usage:/,/^# Environment/p' "$0" | sed 's/^# \{0,1\}//'; }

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
  --include-arm64)
    INCLUDE_ARM64=true
    shift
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
    usage >&2
    die "Unknown option: $1"
    ;;
  esac
done

VERSION="${VERSION#v}"
[[ "$VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] ||
  die "--version must be a release version such as 1.2.3"

work="$(mktemp -d)"
RCLONE_CONFIG=""
trap 'rm -rf "${work:?}"' EXIT

# Stage the MSIs under their channel 3 names.
declare -a staged=()
stage() {
  local src="$1" dst="$2"
  [[ -f "$src" ]] || die "Not found: $src"
  cp "$src" "${work}/${dst}"
  staged+=("$dst")
}
stage "${ARTIFACT_DIR}/Agent Harbor ${VERSION}.msi" "AgentHarbor-${VERSION}-x64.msi"
if [[ "$INCLUDE_ARM64" == true ]]; then
  stage "${ARTIFACT_DIR}/Agent Harbor ${VERSION} arm64.msi" "AgentHarbor-${VERSION}-arm64.msi"
fi

(cd "$work" && sha256sum -- "${staged[@]}") >"${work}/SHA256SUMS"
echo "SHA256SUMS:"
cat "${work}/SHA256SUMS"

IMMUTABLE="Cache-Control: public, max-age=31536000, immutable"
NO_CACHE="Cache-Control: no-cache, max-age=0, must-revalidate"

put() {
  local file="$1" key="$2" cache="$3" type="$4"
  echo "upload: ${file##*/} -> r2:${BUCKET}/${key} (${cache%%,*})"
  [[ "$DRY_RUN" == true ]] && return 0
  rclone copyto --config="${RCLONE_CONFIG}" \
    --header-upload="${cache}" --header-upload="Content-Type: ${type}" \
    "$file" "r2:${BUCKET}/${key}"
}

if [[ "$DRY_RUN" == false ]]; then
  for v in CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY; do
    [[ -n "${!v:-}" ]] || die "Required environment variable not set: $v"
  done
  command -v rclone >/dev/null 2>&1 || die "rclone is required for uploads"
  RCLONE_CONFIG="${work}/rclone.conf"
  cat >"$RCLONE_CONFIG" <<CONF
[r2]
type = s3
provider = Cloudflare
access_key_id = ${R2_ACCESS_KEY_ID}
secret_access_key = ${R2_SECRET_ACCESS_KEY}
endpoint = https://${CLOUDFLARE_ACCOUNT_ID}.r2.cloudflarestorage.com
acl = private
no_check_bucket = true
CONF
  chmod 600 "$RCLONE_CONFIG"
fi

for f in "${staged[@]}"; do
  put "${work}/${f}" "${PREFIX}/v${VERSION}/${f}" "$IMMUTABLE" "application/x-msi"
done
put "${work}/SHA256SUMS" "${PREFIX}/v${VERSION}/SHA256SUMS" "$IMMUTABLE" "text/plain; charset=utf-8"
# Last: the file the install script reads first.
put "${work}/SHA256SUMS" "${PREFIX}/latest/SHA256SUMS" "$NO_CACHE" "text/plain; charset=utf-8"
echo "Windows MSIs for ${VERSION} $([[ "$DRY_RUN" == true ]] && echo 'would be' || echo 'were') published on channel 3."
