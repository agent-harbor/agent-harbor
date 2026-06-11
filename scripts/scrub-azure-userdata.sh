#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# scrub-azure-userdata.sh — Azure-specific IMDS userData scrubber.
#
# Azure is the one cloud whose `userData` IMDS field is mutable from
# inside the VM via IMDSv2 PUT.  Per
# `specs/Public/Cloud-VM-Bootstrap-Wire.md §6` and `BI3`, the image
# issues an IMDS PUT of an empty string immediately after
# `ah server bootstrap-from-carrier` copies the bootstrap payload to
# `/var/lib/ah/bootstrap.json`.  That closes the leak window in which
# a non-`ah-enroll` process could read the original token from IMDS.
#
# On non-Azure VMs this script detects the absence of Azure IMDS and
# exits 0 — `ah server bootstrap-from-carrier` calls it
# unconditionally and the BI3 design relies on this being a safe no-op
# elsewhere.
#
# FLAGS
#   --imds-endpoint URL      Override the IMDS base URL. Tests inject a
#                            127.0.0.1 mock; production reads the default
#                            (`http://169.254.169.254`).
#   --check-syntax           Validate the script (no network calls).
#   -h, --help               Show this message.
#
# EXIT CODES
#   0  scrubbed successfully OR detected non-Azure (no-op).
#   1  fatal error (curl missing, scrub PUT returned an HTTP failure).
#   2  ran in --check-syntax mode.

set -euo pipefail

PROG="$(basename "$0")"
IMDS_DEFAULT="http://169.254.169.254"
IMDS_API_VERSION="2021-02-01"
CURL_TIMEOUT_SECS=2

usage() {
  cat <<EOF
$PROG — clear Azure IMDS userData via an IMDSv2 PUT.

Usage: $PROG [--imds-endpoint URL] [--check-syntax] [-h|--help]

Options:
  --imds-endpoint URL  Base IMDS URL (default: $IMDS_DEFAULT).
                       Tests inject a 127.0.0.1 mock.
  --check-syntax       Parse-only check; no network calls.
  -h, --help           Show this message and exit.
EOF
}

log() { printf '[%s] %s\n' "$PROG" "$*" >&2; }
die() {
  log "ERROR: $*"
  exit 1
}

IMDS_ENDPOINT="$IMDS_DEFAULT"
MODE="run"
while [[ $# -gt 0 ]]; do
  case "$1" in
  --imds-endpoint)
    IMDS_ENDPOINT="${2:-}"
    shift 2
    ;;
  --check-syntax)
    MODE="check"
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *) die "unknown argument: $1 (try --help)" ;;
  esac
done

if [[ "$MODE" == "check" ]]; then
  # Print the URL pattern we'd hit so the BI3 test can assert it.
  printf 'PUT %s/metadata/userdata?api-version=%s\n' "$IMDS_ENDPOINT" "$IMDS_API_VERSION"
  exit 2
fi

command -v curl >/dev/null 2>&1 || die "curl not on PATH"

# ---------------------------------------------------------------------------
# 1. Detect Azure: probe the IMDS instance endpoint; if it's not Azure
#    (no metadata route, or wrong vendor) the curl will fail fast and
#    the script will return 0 without modifying anything.
# ---------------------------------------------------------------------------
detect_url="$IMDS_ENDPOINT/metadata/instance?api-version=$IMDS_API_VERSION"

# `Metadata: true` is the IMDSv2 anti-SSRF header Azure requires.
if ! detect_body=$(curl --silent --show-error \
  --max-time "$CURL_TIMEOUT_SECS" \
  --header "Metadata: true" \
  --output - \
  "$detect_url" 2>/dev/null); then
  log "no Azure IMDS at $IMDS_ENDPOINT — assuming non-Azure VM, exiting 0"
  exit 0
fi

if ! grep -q 'azure\|Microsoft\|compute' <<<"$detect_body"; then
  log "IMDS at $IMDS_ENDPOINT does not look like Azure (body: ${detect_body:0:80})"
  exit 0
fi

# ---------------------------------------------------------------------------
# 2. Issue the PUT against `userdata`. Azure documents this endpoint as
#    accepting a base64-encoded body; an empty string base64-encodes to
#    "" (i.e. no body) and that's what we send.
#
#    Note: this only works against the userData field (the IMDSv2
#    surface). The boot-only customData blob is NOT IMDS-mutable; the
#    spec accounts for that by mandating boot-only carriers be scrubbed
#    at the cloud-init layer (the carrier-source delete that
#    `ah server bootstrap-from-carrier` already does).
# ---------------------------------------------------------------------------
scrub_url="$IMDS_ENDPOINT/metadata/userdata?api-version=$IMDS_API_VERSION"
http_code=$(curl --silent --show-error \
  --max-time "$CURL_TIMEOUT_SECS" \
  --header "Metadata: true" \
  --header "Content-Type: text/plain" \
  --request PUT \
  --data "" \
  --output /dev/null \
  --write-out '%{http_code}' \
  "$scrub_url" || true)

case "$http_code" in
200 | 201 | 202 | 204)
  log "scrub OK (HTTP $http_code)"
  exit 0
  ;;
000) die "scrub PUT failed: no response from $scrub_url" ;;
*) die "scrub PUT failed: HTTP $http_code from $scrub_url" ;;
esac
