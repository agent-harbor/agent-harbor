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
# On macOS the first launch's unified log (syspolicyd, XProtect, amfid) is
# printed after the "First launch took" line; AH_WEBUI_FIRST_LAUNCH_LOG=0 turns
# that off and =1 turns it on elsewhere (tests), and
# AH_WEBUI_FIRST_LAUNCH_LOG_FILE also saves all of it to a file. See "First
# launch" below.
#
# AH_WEBUI_EXPECT_VERSION, when set, is the version the server must report at
# /api/v1/version (its top-level `version`, e.g. 0.6.29 for a release build,
# 0.6.29-dev+<sha>.<branch> for a dev one). It proves the server that answered
# is the build under test: in release dry run 49976735281 the macOS check's
# `ah server start` re-execed into an older app bundle installed on the runner,
# and a check that read only `/` could have passed on that bundle's WebUI. Set
# but empty, it fails: the caller could not read the version.
#
# Exit status: 0 if the WebUI is served from embedded assets; non-zero otherwise.

set -euo pipefail

AH_BIN="${1:-${AH_BIN:-ah}}"
PORT="${AH_WEBUI_PORT:-$((18000 + RANDOM % 30000))}"
HOST="127.0.0.1"
# How long the server may take to answer HTTP, counted from its spawn. 120 s is
# what ah's own clients allow a daemon to come up before they call it broken
# (ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT) and what the Windows
# counterpart, scripts/assert-ah-webui-embedded.ps1, allows. The 30 s this
# script used to allow was not enough on the macOS release runners: their
# passing runs spent 45 s and 69 s on the first launch and the server start
# together, and the failing ones 32-43 s on the first launch alone
# (issues/2026-11-22-the-macos-release-webui-check-counts-a-slow-first-launch-and-hides-the-servers-log.org).
# A Linux runner answers in about 5 s. This check proves the embed, not start-up
# latency; the time it took is printed on every run so a regression is visible.
MAX_WAIT_SECS="${AH_WEBUI_MAX_WAIT_SECS:-120}"
# Bound on the first launch of the binary (see "First launch" below). Its longest
# observed duration is about 43 s, on macOS.
FIRST_LAUNCH_MAX_SECS="${AH_WEBUI_FIRST_LAUNCH_MAX_SECS:-180}"
# Whether to capture the unified log of the first launch: auto (on macOS only),
# 1 or 0. And where to save all of it, besides the excerpt printed here.
FIRST_LAUNCH_LOG="${AH_WEBUI_FIRST_LAUNCH_LOG:-auto}"
FIRST_LAUNCH_LOG_FILE="${AH_WEBUI_FIRST_LAUNCH_LOG_FILE:-}"
# How many lines of the capture the job log shows; the saved file has them all.
FIRST_LAUNCH_LOG_SHOWN_LINES=400

log() { echo "[assert-webui] $*"; }
die() {
  echo "[assert-webui] FAIL: $*" >&2
  exit 1
}

if [ "${AH_WEBUI_EXPECT_VERSION+set}" = set ] && [ -z "${AH_WEBUI_EXPECT_VERSION}" ]; then
  die "AH_WEBUI_EXPECT_VERSION is set but empty: the caller could not read the version this build must report"
fi
EXPECT_VERSION="${AH_WEBUI_EXPECT_VERSION:-}"
for budget_var in MAX_WAIT_SECS FIRST_LAUNCH_MAX_SECS; do
  case "${!budget_var}" in
  '' | *[!0-9]* | 0) die "${budget_var} must be a positive whole number of seconds, got '${!budget_var}'" ;;
  esac
done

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
# The server's stdout and stderr. `ah server start` writes its tracing log to a
# file, not to these, so the log gets a path of its own (SERVER_LOG) that the
# failure report prints; any other log the server opens lands under TEST_HOME
# and is printed too.
STDOUT_FILE="${TEST_HOME}/server.out"
SERVER_LOG="${TEST_HOME}/server.log"
FIRST_LAUNCH_OUT="${TEST_HOME}/first-launch.out"
WEBUI_PID=""
FIRST_LAUNCH_PID=""

# Stops a process this script started: TERM, then KILL if it lingers.
stop_pid() {
  local pid="$1"
  [ -n "$pid" ] || return 0
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    sleep 1
    kill -9 "$pid" 2>/dev/null || true
  fi
  wait "$pid" 2>/dev/null || true
}

cleanup() {
  stop_pid "${FIRST_LAUNCH_PID}"
  stop_pid "${WEBUI_PID}"
  rm -rf "${TEST_HOME:?}" 2>/dev/null || true
}
trap cleanup EXIT

# The binary under the test environment, so every launch sees the same isolated
# home. AH_WEBUI_DIR is unset so the server is forced to use the COMPILE-TIME
# embedded assets — exactly what a packaged binary serves. RUST_LOG (which
# overrides the log level) and AH_LOG_FILE (which moves the log) are unset so the
# server logs at AH_LOG_LEVEL into SERVER_LOG, where a failure report finds it,
# whatever the caller's shell exports. An array, not a function: `env` execs the
# binary, so the PID `$!` gives for a background launch is the binary's own, and
# stopping it stops the binary (a backgrounded function would run in a subshell
# whose PID is not the binary's).
AH_CMD=(env -u AH_WEBUI_DIR -u RUST_LOG -u AH_LOG_FILE
  HOME="${TEST_HOME}"
  AH_HOME="${TEST_HOME}"
  AH_SOCKET_DIR="${SOCKET_DIR}"
  AH_LOG_LEVEL="${AH_LOG_LEVEL:-debug}"
  "${AH_BIN}")

# Everything a failure needs to be diagnosed from the job log alone: what the
# server printed, its own log files, and whether it is still running and on
# what (lsof; `sample` where it exists, i.e. on macOS).
# Run a diagnostic command for at most N seconds, then kill it. The diagnostics
# below inspect a server that is already known to be stuck, and `lsof` and
# `sample` can block on exactly such a process. This one did: the check's failure
# path ran for an hour instead of ending in a minute (release dry run 45014008381,
# macOS). Plain bash, because macOS has no `timeout` unless coreutils is on PATH.
bounded() {
  local secs="$1"
  shift
  "$@" &
  local pid=$!
  (
    sleep "${secs}"
    kill -9 "${pid}" 2>/dev/null
  ) >/dev/null 2>&1 &
  local watchdog=$!
  local rc=0
  wait "${pid}" 2>/dev/null || rc=$?
  kill "${watchdog}" 2>/dev/null || true
  wait "${watchdog}" 2>/dev/null || true
  return "${rc}"
}

show_server_diagnostics() {
  echo "--- server stdout/stderr ---" >&2
  cat "${STDOUT_FILE}" >&2 2>/dev/null || true
  local found=0 file
  while IFS= read -r file; do
    found=1
    echo "--- server log ${file#"${TEST_HOME}"/} (last 200 lines) ---" >&2
    tail -n 200 "${file}" >&2 2>/dev/null || true
  done < <(find "${TEST_HOME}" -type f -name '*.log' 2>/dev/null | sort)
  [ "${found}" -eq 1 ] || echo "--- no server log file was written under ${TEST_HOME} ---" >&2
  if [ -n "${WEBUI_PID}" ] && kill -0 "${WEBUI_PID}" 2>/dev/null; then
    echo "--- server process ${WEBUI_PID} is still running ---" >&2
    bounded 10 ps -o pid,ppid,stat,etime,command -p "${WEBUI_PID}" >&2 2>/dev/null || true
    if command -v lsof >/dev/null 2>&1; then
      echo "--- open files and sockets (lsof, first 60 lines) ---" >&2
      bounded 20 lsof -n -P -p "${WEBUI_PID}" 2>/dev/null | head -60 >&2 || true
    fi
    if command -v sample >/dev/null 2>&1; then
      echo "--- thread stacks (sample, 2 s) ---" >&2
      bounded 30 sample "${WEBUI_PID}" 2 2>&1 | head -120 >&2 || true
    fi
  fi
}

# The unified log of the first launch's window, from the processes that assess
# a new executable on macOS: syspolicyd (Gatekeeper's policy daemon and its
# com.apple.syspolicy* subsystems), XProtect (its service and scanner
# processes, whatever their capitalisation), amfid (code signature validation,
# which an ad-hoc signature goes through), and any message naming the binary.
# This is the evidence NT1 waits on: whether one of them spends the 35-46 s the
# first launch takes on the release runners
# (issues/2026-11-22-the-macos-release-webui-check-counts-a-slow-first-launch-and-hides-the-servers-log.org).
# `log show` reads the persisted log; an administrator needs no root for it. A
# missing `log` or a refusal is reported and never fails the check, which is
# about the embedded WebUI. Predicate syntax: log(1), "PREDICATE-BASED
# FILTERING", and
# https://developer.apple.com/documentation/os/logging/viewing_log_messages.
first_launch_log_wanted() {
  case "${FIRST_LAUNCH_LOG}" in
  1) return 0 ;;
  0) return 1 ;;
  *) [ "$(uname -s 2>/dev/null)" = "Darwin" ] ;;
  esac
}

# show_first_launch_log START END: print (and save) the capture of that window,
# both local times as 'YYYY-MM-DD HH:MM:SS', the form `log show --start` takes.
show_first_launch_log() {
  local start="$1" end="$2" out="${TEST_HOME}/first-launch-unified.log" err="${TEST_HOME}/first-launch-unified.err"
  local binary_path="${AH_BIN}" predicate rc=0 lines
  if [ -x "${AH_BIN}" ]; then
    binary_path="$(cd "$(dirname "${AH_BIN}")" && pwd -P)/$(basename "${AH_BIN}")"
  fi
  predicate='process == "syspolicyd" OR subsystem BEGINSWITH "com.apple.syspolicy"'
  predicate+=' OR process BEGINSWITH[c] "xprotect" OR subsystem CONTAINS[c] "xprotect"'
  predicate+=" OR process == \"amfid\" OR eventMessage CONTAINS \"${binary_path}\""
  # The executable, not this script's own log() function.
  local log_command
  log_command="$(type -P log 2>/dev/null || true)"
  if [ -z "${log_command}" ]; then
    log "First launch unified log unavailable: no 'log' command on this host; continuing."
    return 0
  fi
  bounded 120 "${log_command}" show --style compact --info --start "${start}" --end "${end}" \
    --predicate "${predicate}" >"${out}" 2>"${err}" || rc=$?
  if [ "${rc}" -ne 0 ]; then
    log "First launch unified log unavailable: 'log show' exited with status ${rc}: $(head -c 300 "${err}" 2>/dev/null | tr '\n' ' '); continuing."
    return 0
  fi
  lines="$(wc -l <"${out}" | tr -d ' ')"
  echo "--- unified log of the first launch, ${start} to ${end} (syspolicyd, XProtect, amfid, ${binary_path}; ${lines} lines) ---"
  head -n "${FIRST_LAUNCH_LOG_SHOWN_LINES}" "${out}"
  if [ "${lines}" -gt "${FIRST_LAUNCH_LOG_SHOWN_LINES}" ]; then
    echo "--- (${FIRST_LAUNCH_LOG_SHOWN_LINES} of ${lines} lines shown${FIRST_LAUNCH_LOG_FILE:+; all of them in ${FIRST_LAUNCH_LOG_FILE}}) ---"
  fi
  echo "--- end of the first launch's unified log ---"
  if [ -n "${FIRST_LAUNCH_LOG_FILE}" ]; then
    {
      echo "# log show --style compact --info --start '${start}' --end '${end}' --predicate '${predicate}'"
      cat "${out}"
    } >"${FIRST_LAUNCH_LOG_FILE}" 2>/dev/null ||
      log "Could not save the first launch's unified log to ${FIRST_LAUNCH_LOG_FILE}; continuing."
  fi
}

log "Using ah binary: ${AH_BIN}"

# First launch. The probe below both selects how the server is started (`server
# start` in the foreground, or the legacy `webui` launcher of builds that have no
# `server start`) and is the first execution of the binary in this job, which is
# timed and bounded on its own instead of being charged to the server's budget.
#
# Why that matters: on the macOS release runners the binary under test was
# written and re-signed (ad hoc) minutes earlier by package-macos-cli-tarball.sh
# and has never run, and this `--help`, which only parses arguments, took about
# 32 s and 43 s there (release dry runs 44996473048 and 44977765846), against
# about 5 s for this whole script on Linux. That cost is paid before `ah` runs any
# code of its own; the likeliest cause is macOS assessing a new executable on its
# first launch (syspolicyd / XProtect), which has not been confirmed. It is not
# the server's start-up, so the readiness budget below starts at the server's
# spawn, after it. Bounded, because a launch that never finishes must fail the
# check rather than hang the job.
log "First launch: '${AH_BIN} server start --help' (bounded at ${FIRST_LAUNCH_MAX_SECS}s)..."
# One second of margin before the window, for the 1 s resolution of --start.
first_launch_wall_start="$(date -v-1S '+%Y-%m-%d %H:%M:%S' 2>/dev/null || date -d '-1 second' '+%Y-%m-%d %H:%M:%S' 2>/dev/null || date '+%Y-%m-%d %H:%M:%S')"
first_launch_start=${SECONDS}
"${AH_CMD[@]}" server start --help >"${FIRST_LAUNCH_OUT}" 2>&1 &
FIRST_LAUNCH_PID=$!
while kill -0 "${FIRST_LAUNCH_PID}" 2>/dev/null; do
  if [ $((SECONDS - first_launch_start)) -ge "${FIRST_LAUNCH_MAX_SECS}" ]; then
    stop_pid "${FIRST_LAUNCH_PID}"
    FIRST_LAUNCH_PID=""
    echo "--- first launch output ---" >&2
    cat "${FIRST_LAUNCH_OUT}" >&2 2>/dev/null || true
    if first_launch_log_wanted; then
      show_first_launch_log "${first_launch_wall_start}" "$(date '+%Y-%m-%d %H:%M:%S')" >&2
    fi
    die "first launch of ${AH_BIN} ('server start --help') did not finish within ${FIRST_LAUNCH_MAX_SECS}s"
  fi
  sleep 0.2
done
first_launch_status=0
wait "${FIRST_LAUNCH_PID}" || first_launch_status=$?
FIRST_LAUNCH_PID=""
log "First launch took $((SECONDS - first_launch_start))s (exit status ${first_launch_status})."
if first_launch_log_wanted; then
  # Two seconds of margin after the window: an assessment may log its verdict
  # just after the process it assessed has run.
  sleep 2
  show_first_launch_log "${first_launch_wall_start}" "$(date '+%Y-%m-%d %H:%M:%S')"
fi

# Use `server start --no-access-point-loop` so WEBUI_PID tracks the foreground
# server process rather than the thin `ah webui` launcher which forks and exits.
log "Starting server on ${HOST}:${PORT} (embedded assets; AH_WEBUI_DIR unset; ready budget ${MAX_WAIT_SECS}s from spawn)..."
if [ "${first_launch_status}" -eq 0 ]; then
  foreground=1
  "${AH_CMD[@]}" --log-file "${SERVER_LOG}" server start --no-access-point-loop --no-acp --no-recording \
    --rest-port "${PORT}" --rest-host "${HOST}" >"${STDOUT_FILE}" 2>&1 &
else
  foreground=0
  "${AH_CMD[@]}" webui --port "${PORT}" --host "${HOST}" >"${STDOUT_FILE}" 2>&1 &
fi
WEBUI_PID=$!
spawn_secs=${SECONDS}

base_url="http://${HOST}:${PORT}"

# Wait for the HTTP listener, from the spawn. Any HTTP response counts (curl
# without --fail exits 0 on every status): this only establishes that the
# server answers; the assertions below check what it serves. Each probe is
# capped at the time left, so a listener that accepts and never answers cannot
# carry the wait past the budget.
up=0
deadline=$((spawn_secs + MAX_WAIT_SECS))
while :; do
  remaining=$((deadline - SECONDS))
  [ "${remaining}" -gt 0 ] || break
  probe_secs=$((remaining < 5 ? remaining : 5))
  if curl --max-time "${probe_secs}" -s -o /dev/null "${base_url}/api/v1/healthz" 2>/dev/null; then
    up=1
    break
  fi
  # A server that exits fails the check at once, with its exit status. The
  # legacy launcher exits 0 by design once it has handed off to its daemon, so
  # only its failure ends the wait.
  if [ -n "${WEBUI_PID}" ] && ! kill -0 "${WEBUI_PID}" 2>/dev/null; then
    server_status=0
    wait "${WEBUI_PID}" || server_status=$?
    WEBUI_PID=""
    if [ "${foreground}" -eq 1 ] || [ "${server_status}" -ne 0 ]; then
      show_server_diagnostics
      die "server process exited with exit status ${server_status} after $((SECONDS - spawn_secs))s, before answering on ${base_url}"
    fi
  fi
  sleep 0.5
done

if [ "${up}" -ne 1 ]; then
  show_server_diagnostics
  die "server did not become reachable at ${base_url} within ${MAX_WAIT_SECS}s of its spawn"
fi
log "Server answered after $((SECONDS - spawn_secs))s (budget ${MAX_WAIT_SECS}s)."

# The server that answered must be the build under test (AH_WEBUI_EXPECT_VERSION
# above). `"version"` with its opening quote does not match build_info's
# `"pkg_version"`, which a dev build also sets to the plain version.
if [ -n "${EXPECT_VERSION}" ]; then
  version_body="$(curl --max-time 10 -s "${base_url}/api/v1/version" 2>/dev/null || echo '')"
  served_version="$(printf '%s' "${version_body}" | grep -oE '"version"[[:space:]]*:[[:space:]]*"[^"]*"' | head -1 |
    sed -E 's/.*"([^"]*)"$/\1/' || true)"
  if [ "${served_version}" != "${EXPECT_VERSION}" ]; then
    show_server_diagnostics
    die "the server at ${base_url} reports version '${served_version:-none}', not ${EXPECT_VERSION}: it is not the build under test (GET /api/v1/version: $(printf '%s' "${version_body}" | head -c 300))"
  fi
  log "Server reports version ${served_version}, the build under test."
fi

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
