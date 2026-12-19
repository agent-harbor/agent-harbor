#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# TPWI local-lane smoke check: stand the three third-party ingresses up and
# prove, FROM THE RUNNING PROCESSES, that
#
#   1. each of the three loopback listeners answers at all,
#   2. a declared contract row on each origin is answered by its own HANDLER
#      rather than by the router (not 404, not 405), and
#   3. the embed document the browser loads answers 200 for the registered
#      client -- and 404 for an unregistered one, which is what makes the 200
#      attributable to the handler,
#
# and, as a FOURTH condition on the verdict rather than a reported check, that
# the lane THIS RUN started is still running and is the process the probes
# reached.
#
# Usage:
#   just smoke-tpwi-local-lane                        # expect the lane UP
#   just smoke-tpwi-local-lane-with-negative-control  # both arms, one command
#   scripts/tpwi-local-lane-smoke.sh [--expect-up|--expect-down]
#
# ---------------------------------------------------------------------------
# WHY CHECK 2 NEEDS A NEGATIVE HALF, AND WHERE THE PER-ROW PROOF LIVES
# ---------------------------------------------------------------------------
#
# "The listener answered" is satisfied by anything that accepts a connection,
# including a router with no routes at all -- axum answers 404 perfectly well.
# So each positive probe is paired with an UNDECLARED path on the same origin,
# which must come back 404. Without that pair, a lane whose composition had
# dropped every surface would pass check 2 on every row.
#
# This file deliberately does NOT enumerate the contract. It probes ONE row per
# origin. The per-row assertion -- every `ENDPOINTS` row of HTTP or
# WebSocket-upgrade kind, at its declared method and path, through the entry
# point its own `host_origin` names -- is
# `platform/crates/ah-platform-dev-serve/tests/tpwi_m30_every_contract_row_is_served.rs`,
# which derives the row set from the contract instead of from a list a shell
# script would have to keep in step. A second, hand-typed copy of the row table
# here would be the thing that drifts, and it would drift silently because both
# copies would be green.
#
# What this check adds that the Rust suite cannot: the Rust suite drives a
# composed `Router` in-process and binds one row per `serve_*` over a socket.
# This one drives the SHIPPED BINARY, built with the feature it needs, on the
# ports the committed route table names. It is the step between "the
# composition is right" and "the stack is up".
#
# ---------------------------------------------------------------------------
# WHAT IS NOT COVERED HERE, AND WHERE IT IS
# ---------------------------------------------------------------------------
#
#   * TLS, and the `*.agent-harbor.test` hostnames. This script probes loopback
#     ports over plain HTTP, because that is what the lane serves; the edge
#     terminates TLS and owns the names. That a request to
#     `https://embed.agent-harbor.test:8443/…` reaches the relay port is
#     asserted by `infra/tests/integration-real/
#     dev-edge-routes-what-it-declares.sh`, which starts the real nginx against
#     the real org development certificates with a distinguishable stub behind
#     each upstream and reports WHICH BACKEND ANSWERED.
#   * that the committed route table names these ports. That is
#     `infra/tests/unit/test-dev-edge-route-table.sh`, which reads
#     `scripts/tpwi-local-lane-env.sh` from this repository.
#   * a browser completing a consent flow. The lane's stores start empty by
#     design (see the lane binary's module header); populating them is M30 D6.

set -uo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root" || exit 1

# shellcheck source=scripts/tpwi-local-lane-env.sh
source scripts/tpwi-local-lane-env.sh

EXPECT="up"
case "${1:-}" in
"" | --expect-up) EXPECT="up" ;;
--expect-down) EXPECT="down" ;;
*)
  echo "usage: $0 [--expect-up|--expect-down]" >&2
  exit 2
  ;;
esac

pass=0
fail=0
ok() {
  printf '  PASS %s\n' "$*"
  pass=$((pass + 1))
}
no() {
  printf '  FAIL %s\n' "$*"
  fail=$((fail + 1))
}

LANE_PID=""
cleanup() {
  if [ -n "$LANE_PID" ]; then
    kill "$LANE_PID" 2>/dev/null || true
    # Give the listeners time to be released, so a second run of this script
    # does not race the previous lane's sockets and read a refused connection
    # as a lane that failed to start.
    for _ in $(seq 1 50); do
      kill -0 "$LANE_PID" 2>/dev/null || break
      sleep 0.1
    done
  fi
}
trap cleanup EXIT

CANONICAL="127.0.0.1:$AH_TPWI_LANE_CANONICAL_PORT"
RELAY="127.0.0.1:$AH_TPWI_LANE_RELAY_PORT"
CALLBACK="127.0.0.1:$AH_TPWI_LANE_CALLBACK_PORT"

# The embed client the lane registers. Its default lives in the lane binary;
# repeated here because this script has to address it, and asserted rather than
# assumed: the lane prints the client it registered on its `ready` line, and
# check 3 reads it back from there.
EMBED_CLIENT="ide-codetracer"

# The origin every probe presents. Registered nowhere, deliberately, so each
# handler refuses at admission and the status is attributable to the handler
# rather than to a fixture whose own correctness would then be part of the
# measurement. It is the same value and the same reasoning as
# `tpwi_m30_every_contract_row_is_served.rs`'s `PROBE_ORIGIN`; sending it rather
# than nothing matters because several rows key their admission decision on the
# `Origin` header, and a MISSING one is a different refusal from an unregistered
# one.
PROBE_ORIGIN="https://probe.unregistered.invalid"

probe() { # <method> <addr> <path> -> status code, or "" when nothing answered
  curl -s -o /dev/null -w '%{http_code}' --max-time 5 \
    -H "Origin: $PROBE_ORIGIN" \
    -X "$1" "http://$2$3" 2>/dev/null || true
}

# ---------------------------------------------------------------------------
# The down arm: nothing is started, and the check must REPORT not-up.
# ---------------------------------------------------------------------------
if [ "$EXPECT" = "down" ]; then
  echo "tpwi-local-lane-smoke: expecting the lane DOWN"
  answered=0
  for addr in "$CANONICAL" "$RELAY" "$CALLBACK"; do
    code="$(probe GET "$addr" /)"
    if [ -n "$code" ] && [ "$code" != "000" ]; then
      no "something answered on http://$addr/ (status $code) while the lane is expected down"
      answered=$((answered + 1))
    else
      ok "nothing answers on http://$addr/"
    fi
  done
  if [ "$answered" -ne 0 ]; then
    echo "tpwi-local-lane-smoke: NOT UP was expected, but $answered listener(s) answered." >&2
    echo "  Another lane is already running on these ports; stop it first." >&2
    exit 1
  fi
  printf 'tpwi-local-lane-smoke: %s passed, %s failed -- the lane is correctly reported NOT UP\n' \
    "$pass" "$fail"
  [ "$fail" -eq 0 ]
  exit $?
fi

# ---------------------------------------------------------------------------
# The up arm.
# ---------------------------------------------------------------------------
echo "tpwi-local-lane-smoke: starting the lane (log: $AH_TPWI_LANE_LOG)"
: >"$AH_TPWI_LANE_LOG"
bash "$repo_root/scripts/tpwi-local-lane-serve.sh" >>"$AH_TPWI_LANE_LOG" 2>&1 &
LANE_PID=$!

# Wait on the lane's own `ready` line, not on a sleep. The build runs inside
# this child, so the wait covers a cold compile; a fixed sleep would either be
# minutes long or race the build.
ready=0
for _ in $(seq 1 3000); do
  if grep -q '^tpwi-local-lane: ready' "$AH_TPWI_LANE_LOG" 2>/dev/null; then
    ready=1
    break
  fi
  kill -0 "$LANE_PID" 2>/dev/null || break
  sleep 0.2
done
if [ "$ready" -ne 1 ]; then
  echo "tpwi-local-lane-smoke: the lane never reported ready. Last 30 log lines:" >&2
  tail -30 "$AH_TPWI_LANE_LOG" >&2
  exit 1
fi
ok "the lane reported ready: $(grep -m1 '^tpwi-local-lane: ready' "$AH_TPWI_LANE_LOG")"

# The three origins it says it is serving, read from the process's own output
# rather than from this script's idea of them.
served_origins="$(sed -n 's/^tpwi-local-lane: serving \([^ ]*\).*/\1/p' "$AH_TPWI_LANE_LOG" | tr '\n' ' ')"
echo "  ---- the lane reports serving: ${served_origins:-<nothing>}"
served_count="$(grep -c '^tpwi-local-lane: serving ' "$AH_TPWI_LANE_LOG" || true)"
if [ "${served_count:-0}" -eq 3 ]; then
  ok "all three ingresses reported themselves bound"
else
  no "the lane reported ${served_count:-0} bound ingress(es), not 3"
fi
# Every origin it named must be a `.test` name. The binary refuses otherwise;
# this is the same property read off the running process, which is the
# difference between a guard that exists and a guard that ran.
if grep '^tpwi-local-lane: serving ' "$AH_TPWI_LANE_LOG" |
  grep -qv 'serving https://[A-Za-z0-9.-]*\.test '; then
  no "the lane reported serving a non-.test origin"
else
  ok "every origin the lane reported is a .test name"
fi

# ── check 1 + 2 — a declared row answers from its handler, and an
#                 undeclared path on the same origin does not ──────────
#
# One row per origin, chosen because each is unambiguous: `POST /oauth/token`
# and `POST /oauth/callback/{client_id}` are the only methods their rows
# declare, and `GET /tp/{client_id}/embed/origins` is the relay origin's
# simplest. The bar is "not 404 and not 405" -- axum's own answers for no such
# path and wrong method -- so anything else came from the row's handler. See
# the header for why this file probes one row rather than the table.
check_row() { # <label> <addr> <method> <declared-path>
  local label="$1" addr="$2" method="$3" path="$4"
  local code undeclared
  code="$(probe "$method" "$addr" "$path")"
  case "$code" in
  "" | 000) no "$label: nothing answered $method http://$addr$path" ;;
  404) no "$label: $method $path answered 404 -- the row is not mounted on this ingress" ;;
  405) no "$label: $method $path answered 405 -- mounted, but not for its declared method" ;;
  *) ok "$label: $method $path answered $code, so the row's handler ran" ;;
  esac
  # The negative half, on the SAME listener: without it a router that answered
  # everything would pass the line above.
  undeclared="$(probe "$method" "$addr" /a-path-no-contract-row-declares)"
  if [ "$undeclared" = "404" ]; then
    ok "$label: an undeclared path on the same listener answers 404 (probe control)"
  else
    no "$label: an undeclared path answered ${undeclared:-<nothing>}, not 404; this listener's
       answers are not attributable to a mounted route"
  fi
}

check_row "canonical app" "$CANONICAL" POST /oauth/token
check_row "relay" "$RELAY" GET "/tp/$EMBED_CLIENT/embed/origins"
check_row "callback" "$CALLBACK" POST "/oauth/callback/$EMBED_CLIENT"

# ── check 3 — the embed document, where a 404 means something else ─────
#
# `embed.rs`'s `refusal_response` maps EVERY `RelayEmbedRouteRefusal` to 404 on
# purpose, so that a probe cannot tell `ClientIdNotAllowed` from an
# unregistered client. For this one route a 404 therefore does not mean "not
# mounted", which is why it is checked by its 200 for the REGISTERED client and
# by a 404 for an unregistered one rather than by the not-404 bar above.
doc="$(probe GET "$RELAY" "/tp/$EMBED_CLIENT/embed")"
if [ "$doc" = "200" ]; then
  ok "the embed document answers 200 for the registered client $EMBED_CLIENT"
else
  no "the embed document answered ${doc:-<nothing>} for $EMBED_CLIENT, not 200"
fi
doc_unregistered="$(probe GET "$RELAY" /tp/a-client-the-lane-did-not-register/embed)"
if [ "$doc_unregistered" = "404" ]; then
  ok "...and 404 for an unregistered client, so the 200 came from the handler"
else
  no "the embed document answered ${doc_unregistered:-<nothing>} for an unregistered client,
     not 404; the 200 above is not attributable"
fi

# ── M32: an EXTERNAL process starts a flow ─────────────────────────────
#
# Every check above is a status code, and none of them answers the question M32
# was opened for: can a caller that is NOT this lane begin a flow at all? Until
# M32 the answer was no, and not for want of a route -- the only key a
# redemption could be bound to was the lane's own `Demonstrator`, whose private
# half has no accessor ("usable by this process and unexportable from it"). So
# every in-process test was green and both consumers of this surface are
# separate processes.
#
# The driver is Python because the registration is an ES256 JWS over a canonical
# payload: doing that in `sh` means DER-to-`r||s` conversion by hand, and a
# wrong byte is a refusal that says nothing about why. It carries its own two
# controls, so this arm reports a measurement rather than a 200.
#
# It is SKIPPED rather than failed when `cryptography` is absent: that is a
# missing dependency in the caller's environment, not a statement about the
# lane, and conflating the two is how a check gets disabled.
if python3 -c "import cryptography" >/dev/null 2>&1; then
  if mint_out="$(python3 "$(dirname "$0")/tpwi-local-lane-external-mint.py" \
    --canonical "$CANONICAL" --relay "$RELAY" --client "$EMBED_CLIENT" 2>&1)"; then
    ok "an external process registered its OWN key and minted a transaction against it,
     and both controls were refused"
  else
    no "the external mint failed; a caller that is not this lane cannot start a flow:
     $(printf '%s' "$mint_out" | tail -3)"
  fi
else
  # Deliberately NOT `ok`: a skip is not a pass, and this script's `ok` is what
  # the verdict counts.
  printf '  SKIP %s\n' "the external-mint arm: python3 has no cryptography, which is this
     environment's gap and not the lane's. Remedy: run it from the dev shell."
fi

# ── the fourth condition on the verdict ────────────────────────────────
#
# Checks 1-3 are each true statements about what they measure, and their
# conjunction is still not "the lane is up": every one of them would hold
# against a lane left over from a previous run while the one this script
# started had already died. So the pid is a condition on the verdict, not a
# reported check, and it is matched against the process's own `cmdline` rather
# than against a command-line pattern -- a `pgrep -f` for the lane's name
# matches the grep itself.
if ! kill -0 "$LANE_PID" 2>/dev/null; then
  echo "tpwi-local-lane-smoke: the lane this run started (pid $LANE_PID) is gone, so every" >&2
  echo "  check above was answered by some other process. Last 30 log lines:" >&2
  tail -30 "$AH_TPWI_LANE_LOG" >&2
  exit 1
fi
# ...and that pid is the LANE, not a shell that spawned one and stayed. The
# serve script `exec`s the binary for exactly this reason, so the assertion is
# that the exec happened. Read from `/proc/<pid>/cmdline`, which is the
# process's own argv.
if [ -r "/proc/$LANE_PID/cmdline" ]; then
  lane_argv="$(tr '\0' ' ' <"/proc/$LANE_PID/cmdline")"
  case "$lane_argv" in
  *tpwi-local-lane*--canonical*) ;;
  *)
    echo "tpwi-local-lane-smoke: pid $LANE_PID is not the lane binary; its argv is" >&2
    echo "  $lane_argv" >&2
    echo '  The serve script must exec the binary, or the pid this script holds is a' >&2
    echo "  shell whose death would leave the lane orphaned on its three ports." >&2
    exit 1
    ;;
  esac
fi

printf 'tpwi-local-lane-smoke: %s passed, %s failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
