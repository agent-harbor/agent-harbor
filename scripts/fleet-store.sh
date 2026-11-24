#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The fleet store of specs/Packaging.md PKG-AREQ9 item 7: list, fetch and
# publish one revision's signed macOS set in the `agent-harbor-fleet` bucket
# of high-mem-server's Garage store (PKG-AREQ8 item 10).
#
#   fleet-store.sh list     <revision> <listing-file>
#   fleet-store.sh download <revision> <dir>
#   fleet-store.sh upload   <revision> <dir>
#
# Keys (item 7): macos/<revision>/AgentHarbor-<rev12>-arm64.zip,
# macos/<revision>/ah-<rev12>-arm64.zip and macos/<revision>/SHA256SUMS.
# `upload` puts the two zips first and SHA256SUMS last, so a reader that finds
# SHA256SUMS finds the zips it lists.
#
# The write key is FLEET_S3_ACCESS_KEY_ID / FLEET_S3_SECRET_ACCESS_KEY, a key
# scoped to that bucket (PKG-AREQ9 item 3). Without it every subcommand fails
# with an ::error:: naming the missing secret and where it comes from: the
# key does not exist until BPP-M4 (h) mints it, and a run must not look
# published when it is not. The key reaches rclone only through its
# environment (RCLONE_CONFIG_FLEET_*), never through a file.
#
# rclone's S3 backend: https://rclone.org/s3/ (provider "Other", path-style
# addressing; Garage answers SigV4 only for its advertised region, "garage").
#
# RCLONE overrides the rclone command (tests run a stub; the workflow runs
# the pinned nixpkgs' rclone).

set -euo pipefail

readonly BUCKET="agent-harbor-fleet"
readonly ENDPOINT="${FLEET_S3_ENDPOINT:-https://s3.metacraft-labs.com/}"
readonly REGION="garage"

die() {
  printf '::error::fleet-store: %s\n' "$*" >&2
  exit 1
}

usage() {
  echo "usage: $0 {list|download|upload} <40-hex revision> <path>" >&2
  exit 2
}

[[ $# -eq 3 ]] || usage
command="$1"
revision="$2"
path="$3"
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || die "revision must be a full 40-hex commit SHA, got '$revision'"
rev12="${revision:0:12}"
prefix="macos/$revision"
files=("AgentHarbor-$rev12-arm64.zip" "ah-$rev12-arm64.zip" "SHA256SUMS")

if [[ -z "${FLEET_S3_ACCESS_KEY_ID:-}" || -z "${FLEET_S3_SECRET_ACCESS_KEY:-}" ]]; then
  die "the fleet store's write key is not configured: the repository secrets FLEET_S3_ACCESS_KEY_ID and \
FLEET_S3_SECRET_ACCESS_KEY are missing, so nothing is published to s3://$BUCKET/$prefix/. They are minted on \
high-mem-server (mcl-garage-issue-key agent-harbor-fleet-sign write $BUCKET) and rendered from age files in \
agent-harbor/infra (BPP-M4 (h))."
fi

read -r -a rclone_cmd <<<"${RCLONE:-rclone}"
export RCLONE_CONFIG_FLEET_TYPE=s3
export RCLONE_CONFIG_FLEET_PROVIDER=Other
export RCLONE_CONFIG_FLEET_ENDPOINT="$ENDPOINT"
export RCLONE_CONFIG_FLEET_REGION="$REGION"
export RCLONE_CONFIG_FLEET_FORCE_PATH_STYLE=true
export RCLONE_CONFIG_FLEET_NO_CHECK_BUCKET=true
export RCLONE_CONFIG_FLEET_ACCESS_KEY_ID="$FLEET_S3_ACCESS_KEY_ID"
export RCLONE_CONFIG_FLEET_SECRET_ACCESS_KEY="$FLEET_S3_SECRET_ACCESS_KEY"
remote="fleet:$BUCKET/$prefix"

case "$command" in
list)
  # A prefix with no objects lists nothing and exits zero; any error (the
  # store unreachable, the key refused) fails here rather than reading as
  # "nothing present", which would re-sign a published revision.
  listing="$("${rclone_cmd[@]}" lsf --files-only "$remote/")" ||
    die "could not list s3://$BUCKET/$prefix/ at $ENDPOINT"
  printf '%s\n' "$listing" >"$path"
  ;;
download)
  mkdir -p "$path"
  for name in "${files[@]}"; do
    "${rclone_cmd[@]}" copyto "$remote/$name" "$path/$name" ||
      die "could not download s3://$BUCKET/$prefix/$name"
  done
  ;;
upload)
  for name in "${files[@]}"; do
    [[ -f "$path/$name" ]] || die "$path/$name does not exist; refusing a partial upload"
  done
  # The zips first, SHA256SUMS last (item 7).
  for name in "${files[@]}"; do
    "${rclone_cmd[@]}" copyto "$path/$name" "$remote/$name" ||
      die "could not upload s3://$BUCKET/$prefix/$name"
    printf 'uploaded s3://%s/%s/%s\n' "$BUCKET" "$prefix" "$name"
  done
  ;;
*)
  usage
  ;;
esac
