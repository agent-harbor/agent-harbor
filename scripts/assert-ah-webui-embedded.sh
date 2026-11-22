#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Prove that an INSTALLED/PACKAGED `ah` binary actually SERVES the WebUI from
# its compile-time embedded assets (rust-embed) — not the "WebUI not available"
# fallback page.
#
# This is the post-installation verification that every packaging channel
# (deb/rpm/apk/arch, the portable tarball, the macOS CLI tarball, the Docker
# image, the Windows build) can call to prove the bundle is present in the
# shipped artifact. It is deliberately dependency-light: it needs only `bash`
# and `curl` (no node, no playwright, no python3), so it runs inside minimal
# distro verification containers.
#
# Contrast with `scripts/test-webui-embedded-assets.sh`, which is a richer
# developer smoke test that also drives a headless browser (needs node +
# playwright) — use that during development; use THIS in package verification.
#
# Why a dedicated assertion: the legacy install checks fetched `/health` and
# accepted ANY non-000 HTTP code as PASS ("assets may not be embedded"), so a
# binary serving the 404 "WebUI not available" page passed. This script fetches
# the SPA root `/` and FAILS unless it is the real client shell.
#
# Usage:
#   scripts/assert-ah-webui-embedded.sh [/path/to/ah]
#   AH_BIN=/usr/bin/ah scripts/assert-ah-webui-embedded.sh
#   AH_WEBUI_PORT=18099 scripts/assert-ah-webui-embedded.sh ./result/bin/ah
#
# Exit status: 0 if the WebUI is served from embedded assets; non-zero otherwise.

set -euo pipefail

AH_BIN="${1:-${AH_BIN:-ah}}"
PORT="${AH_WEBUI_PORT:-$((18000 + RANDOM % 30000))}"
HOST="127.0.0.1"
MAX_WAIT_SECS="${AH_WEBUI_MAX_WAIT_SECS:-30}"

log() { echo "[assert-webui] $*"; }
die() {
  echo "[assert-webui] FAIL: $*" >&2
  exit 1
}

command -v curl >/dev/null 2>&1 || die "curl is required but not installed"

if ! command -v "$AH_BIN" >/dev/null 2>&1 && [ ! -x "$AH_BIN" ]; then
  die "ah binary not found or not executable: ${AH_BIN}"
fi

# Isolate runtime state so this never collides with a real install / daemon.
TEST_HOME="$(mktemp -d)"
# On macOS, /tmp and /var are symlinks to /private/tmp and /private/var.
# Resolve the physical path so SecureFileWriter's O_NOFOLLOW checks do not
# fail with ENOTDIR on the root /tmp symlink.
if [ -d "$TEST_HOME" ]; then
  TEST_HOME="$(cd -P "$TEST_HOME" && pwd)"
fi
mkdir -p "${TEST_HOME}/Library/Logs"
SOCKET_DIR="${TEST_HOME}/sockets"
mkdir -p "${SOCKET_DIR}"
STDOUT_FILE="$(mktemp)"
WEBUI_PID=""

cleanup() {
  if [ -n "${WEBUI_PID}" ] && kill -0 "${WEBUI_PID}" 2>/dev/null; then
    kill "${WEBUI_PID}" 2>/dev/null || true
    sleep 1
    kill -9 "${WEBUI_PID}" 2>/dev/null || true
    wait "${WEBUI_PID}" 2>/dev/null || true
  fi
  rm -rf "${TEST_HOME}" 2>/dev/null || true
  rm -f "${STDOUT_FILE}" 2>/dev/null || true
}
trap cleanup EXIT

log "Using ah binary: ${AH_BIN}"
log "Starting server on ${HOST}:${PORT} (embedded assets; AH_WEBUI_DIR unset)..."

# Unset AH_WEBUI_DIR so the server is forced to use the COMPILE-TIME embedded
# assets — exactly what a packaged binary serves in production.
# Use `server start --no-access-point-loop` so WEBUI_PID tracks the foreground
# server process rather than the thin `ah webui` launcher which forks and exits.
if "${AH_BIN}" server start --help >/dev/null 2>&1; then
  env -u AH_WEBUI_DIR \
    HOME="${TEST_HOME}" \
    AH_HOME="${TEST_HOME}" \
    AH_SOCKET_DIR="${SOCKET_DIR}" \
    AH_LOG_LEVEL="${AH_LOG_LEVEL:-debug}" \
    "${AH_BIN}" server start --no-access-point-loop --no-acp --no-recording --rest-port "${PORT}" --rest-host "${HOST}" >"${STDOUT_FILE}" 2>&1 &
else
  env -u AH_WEBUI_DIR \
    HOME="${TEST_HOME}" \
    AH_HOME="${TEST_HOME}" \
    AH_SOCKET_DIR="${SOCKET_DIR}" \
    "${AH_BIN}" webui --port "${PORT}" --host "${HOST}" >"${STDOUT_FILE}" 2>&1 &
fi
WEBUI_PID=$!

base_url="http://${HOST}:${PORT}"

# Wait for the HTTP listener to come up.
up=0
deadline=$((SECONDS + MAX_WAIT_SECS))
while [ "${SECONDS}" -lt "${deadline}" ]; do
  if curl --max-time 5 -s -o /dev/null "${base_url}/api/v1/healthz" 2>/dev/null ||
    curl --max-time 5 -s -o /dev/null "${base_url}/health" 2>/dev/null; then
    up=1
    break
  fi
  # If the server process died, fail fast.
  if [ -n "${WEBUI_PID}" ] && ! kill -0 "${WEBUI_PID}" 2>/dev/null; then
    if ! curl --max-time 5 -s -o /dev/null "${base_url}/" 2>/dev/null; then
      echo "--- server output ---" >&2
      cat "${STDOUT_FILE}" >&2 || true
      die "server process exited and nothing is listening on ${base_url}"
    fi
  fi
  sleep 0.5
done

[ "${up}" -eq 1 ] || {
  echo "--- ah webui output ---" >&2
  cat "${STDOUT_FILE}" >&2 || true
  # A server that is alive but silent leaves the capture above empty (release dry
  # run 44996473048, macOS: nothing logged, nothing listening after the wait),
  # which says nothing about what it is blocked on. Say whether it is still
  # running, what it has open and, where `sample` exists (macOS), where its
  # threads are, so the next failure is diagnosable from the job log alone.
  if [ -n "${WEBUI_PID}" ] && kill -0 "${WEBUI_PID}" 2>/dev/null; then
    echo "--- server process ${WEBUI_PID} is still running ---" >&2
    ps -o pid,ppid,stat,etime,command -p "${WEBUI_PID}" >&2 2>/dev/null || true
    if command -v lsof >/dev/null 2>&1; then
      echo "--- open files and sockets (lsof, first 60 lines) ---" >&2
      lsof -n -P -p "${WEBUI_PID}" 2>/dev/null | head -60 >&2 || true
    fi
    if command -v sample >/dev/null 2>&1; then
      echo "--- thread stacks (sample, 2 s) ---" >&2
      sample "${WEBUI_PID}" 2 2>&1 | head -120 >&2 || true
    fi
  else
    echo "--- server process is no longer running ---" >&2
  fi
  die "server did not become reachable at ${base_url} within ${MAX_WAIT_SECS}s"
}

# Fetch the SPA root. This is the load-bearing assertion.
root_code="$(curl --max-time 10 -s -o /dev/null -w '%{http_code}' "${base_url}/" 2>/dev/null || echo 000)"
root_body="$(curl --max-time 10 -s "${base_url}/" 2>/dev/null || echo '')"

# The hard failure mode we are guarding against: a binary built WITHOUT the
# embedded bundle serves the 'WebUI not available' fallback (HTTP 404, see
# crates/ah-rest-server/src/webui_assets.rs `no_assets_handler`). Check the body
# marker FIRST so the diagnosis names the real cause rather than just the code.
if printf '%s' "${root_body}" | grep -qi 'WebUI not available'; then
  die "GET / served the 'WebUI not available' fallback — the CSR bundle was NOT embedded in this build/package (run 'just build-webui-csr-embed' before building this artifact)"
fi

[ "${root_code}" = "200" ] || die "GET / returned HTTP ${root_code} (expected 200)"

# Positive markers of the real CSR shell produced by webui/app/scripts/build-csr.sh:
#   <div id="app"></div>  and  <script type="module" src="/...">
missing=""
printf '%s' "${root_body}" | grep -q 'id="app"' || missing="${missing} #app-container"
printf '%s' "${root_body}" | grep -q 'type="module"' || missing="${missing} module-script"
if [ -n "${missing}" ]; then
  echo "--- GET / body (first 1KB) ---" >&2
  printf '%s' "${root_body}" | head -c 1024 >&2
  echo >&2
  die "GET / is missing real SPA markers:${missing}"
fi

# Best-effort: confirm at least one referenced module asset is actually served
# (proves the asset files, not just index.html, made it into the embed).
asset_path="$(printf '%s' "${root_body}" | grep -oE 'src="(/[^"]*\.js)"' | head -1 | sed 's/src="//; s/"//' || true)"
if [ -n "${asset_path}" ]; then
  asset_code="$(curl --max-time 10 -s -o /dev/null -w '%{http_code}' "${base_url}${asset_path}" 2>/dev/null || echo 000)"
  [ "${asset_code}" = "200" ] || die "referenced asset ${asset_path} returned HTTP ${asset_code} (embed is incomplete)"
  log "Asset ${asset_path} served (HTTP 200)."
fi

log "PASS: '${AH_BIN}' serves the embedded WebUI (real CSR shell at ${base_url}/)."
