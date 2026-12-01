#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Local REAL-HOSTED bring-up smoke check: stand the stack up and prove, from the
# RUNNING PROCESSES, that
#
#   1. PostgreSQL answers a query,
#   2. `ah-rest-server` answers on its bind address, and
#   3. the server logged its `third_party_posture` line, and that line names the
#      third-party refusal.
#
# and, as a FOURTH condition on the verdict rather than a reported check, that
# the server THIS RUN started is the process holding that bind address and is
# still running. See "WHY A FOURTH CONDITION ON THE VERDICT" below: checks 1-3
# are each a true statement about what they measure, and their conjunction is
# still not "the stack is up".
#
# Usage:
#   just smoke-hosted-local                        # expect the stack UP
#   just smoke-hosted-local-with-negative-control  # both arms, one command
#   scripts/hosted-local-smoke.sh [--expect-up|--expect-down]
#
# ---------------------------------------------------------------------------
# WHY CHECK 3 IS THE LOAD-BEARING ONE
# ---------------------------------------------------------------------------
#
# The third-party (BYOS) client surface is refused today, and the refusal is not
# a missing artifact: five of the eleven real planes have no production writer,
# so the isolation harness cannot come back green. The campaign's whole purpose
# is to remove that refusal, which means every later step is measured against
# it -- and a refusal read off the source is not a measurement of the deployment.
# `boot_prepared_hosted_serving_cell` logs it from the process itself, at
# platform/crates/ah-platform-api/src/hosted_boot.rs:377, immediately after
# arming the interlock:
#
#     tracing::info!(third_party_posture = %third_party.describe_posture(), ...)
#
# `describe_posture` (platform/.../third_party/real_plane/interlock.rs:707)
# renders `third_party_clients_enabled=<bool>` followed by the measured
# per-plane build pin, so the line carries both the refusal and the build it was
# measured against.
#
# ---------------------------------------------------------------------------
# WHY CHECK 2 AND CHECK 3 ARE BOTH REQUIRED, NOT EITHER
# ---------------------------------------------------------------------------
#
# The posture line is logged BEFORE the hosted cell's three database pools are
# opened -- it sits in the pre-side-effect block, deliberately, so a refusal
# cannot happen after serving credentials have been handed out. A consequence:
# a server that gets as far as arming the interlock and then fails on a pool
# still logs a perfectly good posture line and dies. Check 3 alone would
# therefore go green against a dead process. Check 2 alone would go green
# against the single-user surface, which boots and answers and arms no
# interlock whatsoever. The verdict is the AND of all three -- and of the fourth
# condition below -- and the per-check report prints each check separately so a
# partial result is readable rather than collapsing into one word.
#
# Which failures land where, measured 2026-10-30 on this host against
# agent-harbor `c80c7fd3ad0` + platform `9a25b4c8`: with PostgreSQL entirely
# DOWN the server does not reach the interlock at all, because
# `DefaultServerDependencies` opens the product pool
# (`Database::connect_existing_postgres`, crates/ah-rest-server/src/dependencies.rs:3968)
# before `boot_real_hosted_cell` runs, and dies with
# `Failed to connect to existing PostgreSQL database: pool timed out`. So the
# down arm reports 0/3, not 1/3. The "posture logged by a doomed process" case
# is the narrower one where that product pool connects and a hosted-cell
# principal is wrong -- a missing `ah_maintenance_login`, say.
#
# ---------------------------------------------------------------------------
# WHY A FOURTH CONDITION ON THE VERDICT
# ---------------------------------------------------------------------------
#
# Because checks 1-3 can all be true at once while this run's own server is
# dead. The case is a FOREIGN hosted server -- one left behind by a previous
# run, or serving another worktree -- that already holds the bind address:
#
#   - check 2's `curl` gets its 200 from THAT process on the loop's first
#     iteration, so it breaks out before the `kill -0` guard further down that
#     same loop is ever evaluated;
#   - this run's own server logs its posture line BEFORE it binds (the line sits
#     in the pre-side-effect block, as above), so it logs a perfectly good
#     posture line and only then dies with EADDRINUSE -- which makes check 3
#     green as well.
#
# Measured on this host 2026-10-30, against agent-harbor `6be833c22f9` with a
# second hosted server holding 127.0.0.1:8090: `3/3 checks passed;
# stack_up=yes`, exit 0, with this run's server dead. Every individual report
# was true. "Something answers on the bind address" and "our server is serving"
# are different propositions, and the conjunction of checks 1-3 establishes only
# the first. The negative control cannot catch this one either: it names "a port
# some other process is holding" as a vacuous-pass shape, but it demonstrates
# the instrument can read a negative, not that a green is attributable to the
# process this run started.
#
# So the verdict additionally requires the stronger proposition, and it is a
# condition on the verdict rather than a fourth reported check: checks 1-3 each
# measure something about the deployment and say so on their own line, while
# this one is a question about the identity of the process that was measured --
# the premise the other three share, not a fourth peer to them.
#
# ---------------------------------------------------------------------------
# THE NEGATIVE CONTROL
# ---------------------------------------------------------------------------
#
# `--expect-down` inverts the verdict: it passes only when the stack is NOT up.
# Run it with the dev services stopped. It exists because a smoke check whose
# failure mode is silence is worse than no smoke check: every assertion below is
# a grep or an HTTP probe, and each of those has a vacuous-pass shape (a log
# file that was never written, a pattern that matches everything, a port some
# other process is holding). The down arm is what demonstrates the instrument
# can read a negative. `just smoke-hosted-local-with-negative-control` runs both
# arms in one command so a green cannot be reported without it.

set -euo pipefail

expectation="up"
case "${1:-}" in
'' | --expect-up) expectation="up" ;;
--expect-down) expectation="down" ;;
*)
  echo "usage: $0 [--expect-up|--expect-down]" >&2
  exit 2
  ;;
esac

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

# shellcheck source=scripts/hosted-local-env.sh
source scripts/hosted-local-env.sh

server_log="$AH_HOSTED_LOCAL_STATE_DIR/hosted-local-smoke.server.log"
server_pid=""

# The log is truncated at the start of every run. Otherwise check 3 could match
# a posture line a PREVIOUS run wrote -- the single most plausible vacuous pass
# available here, and the one that would survive the server failing to start at
# all.
: >"$server_log"

# `scripts/hosted-local-serve.sh` ends in `exec <binary>`, so the pid recorded
# below IS the server process and a plain `kill` reaches it. That is why the
# serve script does not use `cargo run`: `cargo` would sit between us and the
# server, and a server that outlives this run keeps the bind address -- making
# the NEXT run's "the server answers" check pass against the orphan from this
# one, which is a vacuous pass that survives the server failing to start.
cleanup() {
  if [ -n "$server_pid" ] && kill -0 "$server_pid" 2>/dev/null; then
    kill -TERM "$server_pid" 2>/dev/null || true
    for _ in $(seq 1 50); do
      if ! kill -0 "$server_pid" 2>/dev/null; then
        break
      fi
      sleep 0.2
    done
    kill -KILL "$server_pid" 2>/dev/null || true
  fi
  wait "$server_pid" 2>/dev/null || true
}
trap cleanup EXIT

checks_total=0
checks_passed=0

# $1 = PASS|FAIL, $2 = check name, $3.. = detail. Written with `if` rather than
# `[ x = y ] && n=$((n+1))`: that form returns 1 on a FAIL, and under the `-e`
# this script runs with a non-zero return from a function body aborts the run --
# so the first failing check would end the report instead of appearing in it.
report() {
  local verdict="$1" name="$2"
  shift 2
  checks_total=$((checks_total + 1))
  if [ "$verdict" = PASS ]; then
    checks_passed=$((checks_passed + 1))
  fi
  printf '  [%-4s] %s%s\n' "$verdict" "$name" "${*:+ -- $*}"
}

echo "hosted-local-smoke: expectation=$expectation"
echo "hosted-local-smoke: postgres=${AH_DEV_PGHOST}:${AH_DEV_PGPORT} bind=${AH_HOSTED_LOCAL_BIND}"
echo "hosted-local-smoke: server log=$server_log"
echo

# ---------------------------------------------------------------------------
# Check 1 -- PostgreSQL answers.
# ---------------------------------------------------------------------------
# `pg_isready` AND a real query: `pg_isready` reports success against a server
# that is still in recovery and will refuse every statement, so on its own it
# answers a weaker question than the one asked.
postgres_up=no
if pg_isready -h "$AH_DEV_PGHOST" -p "$AH_DEV_PGPORT" -q &&
  [ "$(psql -h "$AH_DEV_PGHOST" -p "$AH_DEV_PGPORT" -U "$AH_HOSTED_LOCAL_SUPERUSER" \
    -d agent_harbor -XAtqc 'SELECT 42' 2>/dev/null)" = "42" ]; then
  postgres_up=yes
  report PASS "postgres answers" "SELECT 42 returned 42 on ${AH_DEV_PGHOST}:${AH_DEV_PGPORT}/agent_harbor"
else
  report FAIL "postgres answers" "no query response on ${AH_DEV_PGHOST}:${AH_DEV_PGPORT}/agent_harbor"
fi

# ---------------------------------------------------------------------------
# Start the server.
# ---------------------------------------------------------------------------
# Started even when check 1 failed. In the down arm that is the point: the
# server's own refusal is part of what we want on the record, and it also proves
# the launch path was exercised rather than skipped -- a skipped launch would
# make checks 2 and 3 fail for a reason that has nothing to do with the stack.
echo
# Check 3 asserts a `tracing::info!` event, so this script must CONTROL the
# launched server's log level instead of inheriting the caller's.
#
# `ah-rest-server` already defaults to a global `info`
# (`--log-level` defaults to `info` in crates/ah-rest-server/src/main.rs, and
# `ah_logging::default_env_filter_directive` turns that into `info,...`), but
# `ah_logging::init_with_writer` builds its filter with
# `EnvFilter::try_from_default_env()`, so a `RUST_LOG` in the caller's
# environment WINS over that default. A caller carrying a quieter level makes
# check 3 fail while the stack is entirely healthy.
#
# Measured 2026-11-30 against the same binary, three arms, nothing else varied:
# `RUST_LOG` unset -> 25 INFO lines; `RUST_LOG=error` -> none, leaving a log
# whose only content is this script's echoes plus the server's own
# `[ah-rest-server] Server listening on port` line; `RUST_LOG=info` -> 25
# again. An agent session exporting `RUST_LOG=error` hit exactly that and the
# absent line was read as a defect in the server's posture reporting.
#
# `AH_HOSTED_LOCAL_SMOKE_RUST_LOG` stays overridable for someone who wants
# `debug` out of a smoke run, but it is NOT defaulted from `RUST_LOG`: the
# point is to be immune to it.
AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-info}"
echo "hosted-local-smoke: launching scripts/hosted-local-serve.sh" \
  "(RUST_LOG=$AH_HOSTED_LOCAL_SMOKE_RUST_LOG, forced; caller's was ${RUST_LOG-<unset>})"
env RUST_LOG="$AH_HOSTED_LOCAL_SMOKE_RUST_LOG" \
  bash scripts/hosted-local-serve.sh >"$server_log" 2>&1 &
server_pid=$!

# ---------------------------------------------------------------------------
# Check 2 -- the REST server answers on its bind address.
# ---------------------------------------------------------------------------
# `/healthz` rather than `/api/v1/healthz`: on the real-hosted surface the root
# `/healthz` is `real_hosted_healthz` (crates/ah-rest-server/src/server.rs:3541),
# mounted at server.rs:3111 only on the branch that booted a hosted cell, and
# exempted from the front-door layer's session rules
# (platform/.../front_door.rs:576). So a 200 from it is evidence of the hosted
# branch, not merely of a listening socket.
#
# The wait is bounded, and it is cut short the moment the server process exits.
# Waiting out the whole window on a process that died in the first second turns
# a precise error into a hang, and the first thing a reader needs is the refusal
# the server printed.
http_up=no
http_detail="no response within the wait window"
# The window has to cover a `cargo build` as well as a boot: the serve script
# builds `ah-rest-server` before exec'ing it, and a cold debug build of that
# crate is minutes, not seconds. Override with AH_HOSTED_LOCAL_SMOKE_TIMEOUT.
deadline=$((SECONDS + ${AH_HOSTED_LOCAL_SMOKE_TIMEOUT:-900}))
while [ "$SECONDS" -lt "$deadline" ]; do
  status="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 \
    "http://${AH_HOSTED_LOCAL_BIND}/healthz" 2>/dev/null || true)"
  if [ "$status" = "200" ]; then
    http_up=yes
    http_detail="GET http://${AH_HOSTED_LOCAL_BIND}/healthz -> 200"
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    http_detail="the server process exited before answering (status=${status:-none})"
    break
  fi
  sleep 1
done
if [ "$http_up" = yes ]; then
  report PASS "rest server answers" "$http_detail"
else
  report FAIL "rest server answers" "$http_detail"
fi

# ---------------------------------------------------------------------------
# Check 3 -- the posture line, read from the running process's own output.
# ---------------------------------------------------------------------------
# Give the line a moment to reach the log even when check 2 failed fast: it is
# logged before the pools open, so it is normally present well before any
# refusal, but a process killed in its first instant has written nothing.
posture_deadline=$((SECONDS + 15))
while [ "$SECONDS" -lt "$posture_deadline" ]; do
  if grep -q 'third_party_posture' "$server_log"; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    # The process is gone and the line has not appeared. Nothing further will
    # write to this log, so stop waiting and let the assertion below record the
    # absence rather than spending the window on a dead process.
    break
  fi
  sleep 0.5
done

posture_line="$(grep -m1 'third_party_posture' "$server_log" || true)"

# The grep's own positive control, in the same command. Every assertion in this
# script is a pattern match, and a pattern that matches everything reports a
# clean pass forever. `third_party_posture_NOT_A_REAL_FIELD` is a near-miss of
# the real field name and must NOT match; if it does, the matcher -- not the
# server -- is what this run measured.
if grep -q 'third_party_posture_NOT_A_REAL_FIELD' "$server_log"; then
  echo "hosted-local-smoke: ABORT -- the log matches a sentinel that cannot exist;" >&2
  echo "  the pattern match is not discriminating and no verdict below is trustworthy." >&2
  exit 3
fi

posture_ok=no
if [ -z "$posture_line" ]; then
  # Name the level the server actually ran at. The absence of an `info!` event
  # has two very different causes -- the server did not report its posture, or
  # nothing at that level was recorded at all -- and they are indistinguishable
  # from the line's absence alone. Counting the log's level markers separates
  # them in the failure itself.
  level_markers="$(grep -cE 'TRACE|DEBUG| INFO|WARN|ERROR' "$server_log" || true)"
  report FAIL "third_party_posture logged" \
    "no 'third_party_posture' line in $server_log (server ran at RUST_LOG=$AH_HOSTED_LOCAL_SMOKE_RUST_LOG; $level_markers tracing lines in the log -- if that is 0 the level, not the posture, is what failed)"
elif ! printf '%s' "$posture_line" | grep -q 'third_party_clients_enabled=false'; then
  report FAIL "third_party_posture names the refusal" \
    "line present but does not carry third_party_clients_enabled=false: $posture_line"
else
  posture_ok=yes
  report PASS "third_party_posture names the refusal" "third_party_clients_enabled=false"
  echo
  echo "hosted-local-smoke: verbatim posture line from the running process:"
  echo "    $posture_line"
fi

# ---------------------------------------------------------------------------
# Condition 4 -- the server THIS RUN started is the one holding the bind
# address, and it is still running.
# ---------------------------------------------------------------------------
# See "WHY A FOURTH CONDITION ON THE VERDICT" in the header for the defect this
# closes. What follows is how it is established.
#
# A bare `kill -0 "$server_pid"` here would NOT have caught the measured case,
# and it is worth being precise about why, because it is the obvious form and it
# is racy. The boot order is: posture line, then the hosted cell's three pools,
# then the listener bind. Check 3 returns the instant the posture line appears,
# so the verdict is reached while the process is still opening pools -- alive,
# and a second or two away from dying on EADDRINUSE. In the 2026-10-30 run the
# server's own log ends mid-pool-open, before it ever reached the bind.
#
# The decisive signal is the server's own announcement of the port it ACTUALLY
# bound: `PORT_ANNOUNCEMENT_PREFIX` (crates/ah-rest-server/src/server.rs:115),
# printed from `serve_with_shutdown` (server.rs:4272). That method consumes a
# `BoundServer`, which exists only once `TcpListener::bind` has returned `Ok`
# (server.rs:3158) -- so the line cannot be printed by a process that lost the
# bind race, and `addr` is the listener's real `local_addr`, not the requested
# one. server.rs calls it a machine-readable protocol for a parent process to
# discover the bound port; this script is that parent.
#
# Both halves are required. The announcement attributes the socket to our
# process; `kill -0` says it is still there when the verdict is computed, since
# a server can announce its port and then die on something that follows. The
# port is compared rather than merely matched, which is also this pattern's own
# discriminator: a matcher gone slack would have to yield the configured port
# number as well to pass, so the vacuous shape the rest of this script guards
# against (a pattern that matches everything) cannot produce a green here.
#
# The wait is bounded and, like check 3's, is cut short the moment the process
# exits -- so the down arm, where the server is expected to die, spends no time
# in it. 15 seconds, the same allowance check 3 gives the line that immediately
# precedes this one in the same boot.
#
# That bound cannot make an honest run flaky, and the reason is causal rather
# than generous, which matters because the obvious reading -- "15 s is enough
# time to boot" -- is load-sensitive and would be wrong on a busy machine. The
# announcement is printed BEFORE the process accepts anything (server.rs:4272,
# then `Starting server on` at :4275, then `axum::serve`). So whenever check 2's
# 200 came from OUR server, our announcement is already in the log: check 2 is
# what did the waiting, in its own 900 s window that covers a cold `cargo
# build`, and the loop below finds the line on its first `sed`. This window is
# entered only when the 200 came from some OTHER process -- the defect being
# caught, where "not up" is the correct verdict rather than a flake.
#
# Measured on this host 2026-10-30, from the passing up arm's own log at
# agent-harbor `6be833c22f9` plus this unit, platform at `f2e33326`: posture
# 08:00:07.990, the three pools, `Binding server` 08:00:10.227, announcement,
# `Starting server on` 08:00:10.233. That 2.24 s from posture to bind is the
# same gap that makes `kill -0 "$server_pid"` read TRUE at the verdict.
bind_port="${AH_HOSTED_LOCAL_BIND##*:}"
announced_port=""
own_bind_deadline=$((SECONDS + 15))
while [ "$SECONDS" -lt "$own_bind_deadline" ]; do
  announced_port="$(sed -n \
    's/.*\[ah-rest-server\] Server listening on port \([0-9][0-9]*\).*/\1/p' \
    "$server_log" | head -n1)"
  if [ -n "$announced_port" ]; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    # Gone without ever announcing a bound port. Nothing further will write to
    # this log, so stop waiting and let the assertion below record the absence.
    break
  fi
  sleep 0.5
done

own_server_serving=no
if [ -z "$announced_port" ]; then
  own_server_detail="this run's server never announced a bound port, so it is not serving ${AH_HOSTED_LOCAL_BIND}"
elif [ "$announced_port" != "$bind_port" ]; then
  own_server_detail="this run's server bound port ${announced_port}, not the probed ${bind_port}"
elif ! kill -0 "$server_pid" 2>/dev/null; then
  own_server_detail="this run's server (pid ${server_pid}) bound port ${announced_port} and has since exited"
else
  own_server_serving=yes
  own_server_detail="pid ${server_pid} bound port ${announced_port} and is still running"
fi

# ---------------------------------------------------------------------------
# Verdict.
# ---------------------------------------------------------------------------
# The fourth condition is applied to `stack_up` itself rather than inside the
# `--expect-up` branch, so both arms read the same definition of "the stack is
# up". That is also why it cannot break the negative control: adding a conjunct
# can only move `stack_up` toward `no`, and `no` is what the down arm requires.
# Putting it in the up branch alone would leave the down arm able to pass for
# the wrong reason -- reporting a stack that is up as not up.
echo
stack_up=no
if [ "$postgres_up" = yes ] && [ "$http_up" = yes ] && [ "$posture_ok" = yes ] &&
  [ "$own_server_serving" = yes ]; then
  stack_up=yes
fi
echo "hosted-local-smoke: ${checks_passed}/${checks_total} checks passed; stack_up=${stack_up}"
echo "hosted-local-smoke: this run's own server -- ${own_server_detail}"

# Spell out the conjunction when the fourth condition is the only thing holding
# the verdict down, because that is the reading a reader will otherwise get
# wrong: three PASS lines above and a stack that is nonetheless not up.
if [ "$stack_up" = no ] && [ "$own_server_serving" = no ] &&
  [ "$checks_passed" = "$checks_total" ]; then
  echo
  echo "hosted-local-smoke: every check above passed and the stack is STILL not up:" >&2
  echo "  ${own_server_detail}." >&2
  echo "  So the 200 on ${AH_HOSTED_LOCAL_BIND} came from some OTHER process --" >&2
  echo "  most likely a hosted server left behind by an earlier run or serving" >&2
  echo "  another worktree. Stop it and run this again; nothing above is evidence" >&2
  echo "  about the server this run started." >&2
fi

if [ "$stack_up" = no ] && { [ "$http_up" = no ] || [ "$own_server_serving" = no ]; }; then
  echo
  echo "hosted-local-smoke: last 40 lines of $server_log --"
  tail -n 40 "$server_log" | sed 's/^/    /'
fi

if [ "$expectation" = up ]; then
  if [ "$stack_up" = yes ]; then
    echo "hosted-local-smoke: PASS (stack is up)"
    exit 0
  fi
  echo "hosted-local-smoke: FAIL (expected the stack UP; it is not)" >&2
  exit 1
fi

# Down arm. A pass here requires the check to have REPORTED not-up, which is a
# different claim from "something failed": a script that crashed, or that found
# a log it could not read, exits non-zero above and never reaches this line.
if [ "$stack_up" = no ]; then
  echo "hosted-local-smoke: PASS (negative control: the stack is correctly reported NOT up)"
  exit 0
fi
echo "hosted-local-smoke: FAIL (negative control: expected the stack DOWN, but it is up)" >&2
exit 1
