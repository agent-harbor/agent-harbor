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
#   windows/latest/SHA256SUMS                     no-cache, written LAST, never moved back
#
# SHA256SUMS is computed here, from the files being uploaded (the signed
# ones, downloaded by the publish job), never from build output. The latest
# file is written last, so a reader never sees a latest that names a file not
# yet uploaded. There are no latest MSIs: the script reads the version from
# windows/latest/SHA256SUMS, whose file names carry it.
#
# The publication rule (specs/Packaging.md, "Code Signing"; BPP-M2u, UPD3,
# Approved by Zahary Karadjov, 2026-11-25). The install script and the
# Windows updater both read windows/latest/SHA256SUMS, so it never moves
# backwards and a versioned file never changes:
#   - every versioned file is checked before anything is uploaded: one that
#     already exists with other bytes fails the job (versioned files are
#     immutable); an identical one is not rewritten;
#   - windows/latest/SHA256SUMS is written only when the version it names
#     today is absent or older. Equal: left as it is when the bytes are
#     identical, the job fails otherwise. Newer: left in place, and the log
#     says "windows/latest names <newer>; not moved back to <ver>". A latest
#     file that names no version, or more than one, fails the job.
# `republish_tag` runs this script on the tag's MSIs from its GitHub release,
# so republishing an older release restores its versioned files and never
# moves latest back. Versions compare by their first three numbers, as the
# install script's Compare-AhVersion does.
#
# The release job runs this only when the installers were signed and
# verified (release.yml, build-windows-x64 output `signed`); the publish job
# checks each file's signature again first
# (scripts/verify-windows-msi-authenticode.sh). A release dry run dispatched with
# stage_windows_feed uploads its unsigned MSI with --staging-run-id <run id>, under
# _staging/<run id>/windows/, which is the feed every non-release build of the
# updater reads; it never writes windows/. arm64 is left out until a real
# arm64 build exists: today the arm64 MSI carries x64 CLI binaries
# (issues/2026-11-12-the-windows-x64-release-job-also-builds-and-publishes-arm64-installers-whose-cli-binaries-are-x64.org).
#
# Usage:
#   ./scripts/upload-windows-cloudflare.sh --version 1.2.3 [--artifact-dir dist] [--include-arm64]
#       [--staging-run-id <id>] [--dry-run]
#
# Input files (electron-builder's names): "Agent Harbor <ver>.msi" (x64) and
# "Agent Harbor <ver> arm64.msi".
#
# --staging-run-id <id>  publish under _staging/<id>/windows/ instead of
#                        windows/ (<id>: letters, digits, "-" and "_").
# --dry-run              print the plan; read and write nothing remote.
#
# Environment: CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY
# (not needed with --dry-run or WINDOWS_UPLOAD_RCLONE_CONFIG);
# WINDOWS_DOWNLOADS_BUCKET (default downloads-agent-harbor);
# WINDOWS_UPLOAD_RCLONE_CONFIG, an rclone configuration whose remote `r2` is
# used instead of the R2 one built from the credentials (the publish test
# points it at a local directory).

set -euo pipefail

ARTIFACT_DIR="dist"
VERSION=""
DRY_RUN=false
INCLUDE_ARM64=false
STAGING_RUN_ID=""
STAGING=false
BUCKET="${WINDOWS_DOWNLOADS_BUCKET:-downloads-agent-harbor}"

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
  --staging-run-id)
    [[ $# -ge 2 ]] || die "--staging-run-id needs a value"
    STAGING_RUN_ID="$2"
    STAGING=true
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
    usage >&2
    die "Unknown option: $1"
    ;;
  esac
done

VERSION="${VERSION#v}"
[[ "$VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] ||
  die "--version must be a release version such as 1.2.3"

# The prefix is chosen here and nowhere else: windows/ for a release, and
# _staging/<run id>/windows/ for a dry run. A run id that could name another
# directory is refused, so a staging upload can never reach windows/.
PREFIX="windows"
if [[ "$STAGING" == true ]]; then
  [[ "$STAGING_RUN_ID" =~ ^[A-Za-z0-9_-]+$ ]] ||
    die "--staging-run-id must be letters, digits, '-' and '_' (got '${STAGING_RUN_ID}')"
  PREFIX="_staging/${STAGING_RUN_ID}/windows"
fi

work="$(mktemp -d)"
RCLONE_CONFIG=""
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "${work}/upload" "${work}/remote"

# Stage the MSIs under their channel 3 names.
declare -a staged=()
stage() {
  local src="$1" dst="$2"
  [[ -f "$src" ]] || die "Not found: $src"
  cp "$src" "${work}/upload/${dst}"
  staged+=("$dst")
}
stage "${ARTIFACT_DIR}/Agent Harbor ${VERSION}.msi" "AgentHarbor-${VERSION}-x64.msi"
if [[ "$INCLUDE_ARM64" == true ]]; then
  stage "${ARTIFACT_DIR}/Agent Harbor ${VERSION} arm64.msi" "AgentHarbor-${VERSION}-arm64.msi"
fi

(cd "${work}/upload" && sha256sum -- "${staged[@]}") >"${work}/upload/SHA256SUMS"
echo "SHA256SUMS:"
cat "${work}/upload/SHA256SUMS"

IMMUTABLE="Cache-Control: public, max-age=31536000, immutable"
NO_CACHE="Cache-Control: no-cache, max-age=0, must-revalidate"

rc_() { rclone --config="${RCLONE_CONFIG}" "$@"; }

put() {
  local file="$1" key="$2" cache="$3" type="$4"
  echo "upload: ${file##*/} -> r2:${BUCKET}/${key} (${cache%%,*})"
  [[ "$DRY_RUN" == true ]] && return 0
  rc_ copyto --header-upload="${cache}" --header-upload="Content-Type: ${type}" \
    "$file" "r2:${BUCKET}/${key}"
}

# remote_fetch <key> <local file>: download an existing object. Returns 1
# when it does not exist; any other failure stops the job (a listing that
# cannot be read must not be mistaken for "absent").
remote_fetch() {
  local key="$1" out="$2" dir name listing status=0
  dir="${key%/*}"
  name="${key##*/}"
  listing="$(rc_ lsf --files-only "r2:${BUCKET}/${dir}/" 2>"${work}/lsf.err")" || status=$?
  if [[ $status -eq 3 ]]; then
    return 1 # rclone: directory not found
  elif [[ $status -ne 0 ]]; then
    cat "${work}/lsf.err" >&2
    die "Cannot list r2:${BUCKET}/${dir}/ (rclone exit ${status})"
  fi
  grep -Fxq -- "$name" <<<"$listing" || return 1
  rc_ copyto "r2:${BUCKET}/${key}" "$out" || die "Cannot read r2:${BUCKET}/${key}"
}

# The version a SHA256SUMS text names, from its AgentHarbor-<ver>-<arch>.msi
# file names. Fails when it names none, or more than one.
sums_version() {
  local versions
  versions="$(sed -n 's/^[0-9a-f]\{64\} [ *]AgentHarbor-\(.*\)-\(x64\|arm64\)\.msi$/\1/p' "$1" | sort -u)"
  if [[ -z "$versions" ]]; then
    echo "names no AgentHarbor-<ver>-<arch>.msi"
    return 1
  fi
  if [[ "$(wc -l <<<"$versions")" -ne 1 ]]; then
    echo "names more than one version: $(tr '\n' ' ' <<<"$versions")"
    return 1
  fi
  printf '%s' "$versions"
}

# Compare-AhVersion of install/install.ps1: the first three numbers only.
# Prints -1, 0 or 1.
compare_versions() {
  local a b i
  IFS=. read -r -a a <<<"${1%%-*}"
  IFS=. read -r -a b <<<"${2%%-*}"
  for i in 0 1 2; do
    if ((10#${a[i]:-0} < 10#${b[i]:-0})); then
      echo -1
      return
    fi
    if ((10#${a[i]:-0} > 10#${b[i]:-0})); then
      echo 1
      return
    fi
  done
  echo 0
}

if [[ "$DRY_RUN" == false ]]; then
  command -v rclone >/dev/null 2>&1 || die "rclone is required for uploads"
  if [[ -n "${WINDOWS_UPLOAD_RCLONE_CONFIG:-}" ]]; then
    [[ -f "$WINDOWS_UPLOAD_RCLONE_CONFIG" ]] || die "Not found: $WINDOWS_UPLOAD_RCLONE_CONFIG"
    RCLONE_CONFIG="$WINDOWS_UPLOAD_RCLONE_CONFIG"
  else
    for v in CLOUDFLARE_ACCOUNT_ID R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY; do
      [[ -n "${!v:-}" ]] || die "Required environment variable not set: $v"
    done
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
fi

# Decide everything before uploading anything.
declare -a versioned=("${staged[@]}" SHA256SUMS)
declare -a to_upload=()
write_latest=true
if [[ "$DRY_RUN" == false ]]; then
  for f in "${versioned[@]}"; do
    key="${PREFIX}/v${VERSION}/${f}"
    if remote_fetch "$key" "${work}/remote/${f}"; then
      cmp -s "${work}/upload/${f}" "${work}/remote/${f}" ||
        die "${key} exists with other bytes; versioned files are immutable. Nothing was uploaded."
      echo "unchanged: ${key} is already published with these bytes"
    else
      to_upload+=("$f")
    fi
  done

  latest_key="${PREFIX}/latest/SHA256SUMS"
  if remote_fetch "$latest_key" "${work}/remote/latest-SHA256SUMS"; then
    current="$(sums_version "${work}/remote/latest-SHA256SUMS")" ||
      die "${latest_key} ${current}; it is not overwritten. Nothing was uploaded."
    case "$(compare_versions "$current" "$VERSION")" in
    -1) ;;
    0)
      cmp -s "${work}/upload/SHA256SUMS" "${work}/remote/latest-SHA256SUMS" ||
        die "${latest_key} already names ${current} with other content; it is not overwritten. Nothing was uploaded."
      echo "unchanged: ${latest_key} already names ${VERSION} with these bytes"
      write_latest=false
      ;;
    1)
      echo "${PREFIX}/latest names ${current}; not moved back to ${VERSION}"
      write_latest=false
      ;;
    esac
  fi
else
  to_upload=("${versioned[@]}")
fi

for f in "${to_upload[@]}"; do
  if [[ "$f" == SHA256SUMS ]]; then
    put "${work}/upload/SHA256SUMS" "${PREFIX}/v${VERSION}/SHA256SUMS" "$IMMUTABLE" "text/plain; charset=utf-8"
  else
    put "${work}/upload/${f}" "${PREFIX}/v${VERSION}/${f}" "$IMMUTABLE" "application/x-msi"
  fi
done
# Last: the file the install script and the updater read first.
if [[ "$write_latest" == true ]]; then
  put "${work}/upload/SHA256SUMS" "${PREFIX}/latest/SHA256SUMS" "$NO_CACHE" "text/plain; charset=utf-8"
fi
echo "Windows MSIs for ${VERSION} $([[ "$DRY_RUN" == true ]] && echo 'would be' || echo 'were') published on channel 3 under ${PREFIX}/."
