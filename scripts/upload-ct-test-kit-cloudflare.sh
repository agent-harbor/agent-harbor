#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Upload the CodeTracer test kit (`nix build .#ah-test-kit-tarball`) to
# Cloudflare R2 at ct-test-kit/<commit>/, where CodeTracer's CI fetches it by
# sha256 (codetracer-pm spec/GUI/Agent-Harbor-Front-End.md, "Running the Agent
# Harbor suites in CI").
#
# The path names a commit, so its contents never change: an object that is
# already there with the same sha256 is left alone, and one there with
# DIFFERENT bytes is a refusal (the tarball is byte-reproducible, so that
# means the build is not). There is no "latest" alias; a consumer pins a
# commit and its hash.
#
# Usage:
#   ./scripts/upload-ct-test-kit-cloudflare.sh --commit <sha> --artifact-dir <dir> [--dry-run]
set -euo pipefail

ARTIFACT_DIR=""
COMMIT=""
DRY_RUN=false
DOWNLOADS_BUCKET="${DOWNLOADS_BUCKET:-downloads-agent-harbor}"
DOWNLOADS_DOMAIN="${DOWNLOADS_DOMAIN:-downloads.agent-harbor.com}"
DOWNLOADS_PREFIX="${DOWNLOADS_PREFIX:-ct-test-kit}"

while [[ $# -gt 0 ]]; do
  case "$1" in
  --commit)
    COMMIT="$2"
    shift 2
    ;;
  --artifact-dir)
    ARTIFACT_DIR="$2"
    shift 2
    ;;
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  *)
    echo "unknown argument: $1" >&2
    exit 2
    ;;
  esac
done

if [[ ! "${COMMIT}" =~ ^[0-9a-f]{40}$ ]]; then
  echo "--commit must be a full 40-character commit sha, got '${COMMIT}'" >&2
  exit 2
fi
mapfile -t TARBALLS < <(find "${ARTIFACT_DIR}" -maxdepth 1 -name 'ah-test-kit-*.tar.gz' | sort)
if [[ "${#TARBALLS[@]}" -eq 0 ]]; then
  echo "no ah-test-kit-*.tar.gz in '${ARTIFACT_DIR}'" >&2
  exit 1
fi

if [[ "${DRY_RUN}" == "false" ]]; then
  : "${CLOUDFLARE_ACCOUNT_ID:?}" "${R2_ACCESS_KEY_ID:?}" "${R2_SECRET_ACCESS_KEY:?}"
  RCLONE_CONFIG="$(mktemp)"
  trap 'rm -f "${RCLONE_CONFIG}"' EXIT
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
fi

remote_dir="${DOWNLOADS_PREFIX}/${COMMIT}"
for tarball in "${TARBALLS[@]}"; do
  name="$(basename "${tarball}")"
  sum="$(sha256sum "${tarball}" | awk '{print $1}')"
  url="https://${DOWNLOADS_DOMAIN}/${remote_dir}/${name}"
  printf '%s\n  sha256: %s\n  url:    %s\n' "${name}" "${sum}" "${url}"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    # shellcheck disable=SC2016 # the backticks are Markdown, not a command
    printf -- '- `%s`: sha256 `%s`, %s\n' "${name}" "${sum}" "${url}" >>"${GITHUB_STEP_SUMMARY}"
  fi
  [[ "${DRY_RUN}" == "true" ]] && continue

  existing="$(rclone cat --config="${RCLONE_CONFIG}" "r2:${DOWNLOADS_BUCKET}/${remote_dir}/${name}.sha256" 2>/dev/null | awk '{print $1}' || true)"
  if [[ -n "${existing}" ]]; then
    if [[ "${existing}" == "${sum}" ]]; then
      echo "  already published with this sha256; left alone"
      continue
    fi
    echo "REFUSED: ${remote_dir}/${name} is already published with sha256 ${existing}, and this build is ${sum}." >&2
    echo "  The kit is meant to be byte-reproducible from its commit; this is a reproducibility bug, not something to overwrite." >&2
    exit 1
  fi
  for f in "${tarball}" "${tarball}.sha256"; do
    rclone copyto --config="${RCLONE_CONFIG}" \
      --header-upload="Cache-Control: public, max-age=31536000, immutable" \
      "${f}" "r2:${DOWNLOADS_BUCKET}/${remote_dir}/$(basename "${f}")"
  done
done
