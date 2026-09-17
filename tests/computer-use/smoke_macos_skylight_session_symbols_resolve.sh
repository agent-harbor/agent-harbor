#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: M0.c Stage A — the private SkyLight session API surface this
# project would have to build on still exists, and the probe that measures it
# stays read-only.
#
# Two different regressions are guarded here, and they are guarded for two
# different reasons.
#
#   1. *Surface drift.* `SLSCreateLoginSession` and friends are private symbols
#      with no compatibility promise. A macOS update can delete or rename one
#      silently, and nothing else in the tree would notice until a session
#      failed to come up. This test pins the exact names M0.c's verdict rests
#      on, so the breakage surfaces the first time the suite runs on a new
#      macOS build rather than in a downstream milestone.
#
#   2. *Safety drift.* The probe is run on developer workstations. Creating or
#      switching a WindowServer login session there can preempt the interactive
#      user's session, so the probe resolves those symbols and stops. That is a
#      property of the source, not of a comment, so it is asserted against the
#      source: every mutating entry point must be marked CALL_NEVER.
#
# The probe also carries deliberate negative controls — plausible names that do
# not exist — and this test requires them to stay unresolved. Without that, a
# probe whose lookups silently succeeded for everything (a leaked global symbol
# namespace, a stubbed dlsym) would read as a clean pass.
#
# What this test does NOT establish is Stage B: that a session created through
# these symbols is actually usable (gui/<uid> domain, LaunchAgents, Appium
# reachability, persistence). Symbol presence is necessary, not sufficient.
#
# Run inside the Nix dev shell (just computer-use-macos-skylight-session-probe).

set -euo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
probe_source="$repo_root/tests/computer-use/support/macos_skylight_session_probe.c"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up: the FAIL messages point at files in here, so they
# have to outlive the run, like the other computer-use smoke tests' logs.
work_dir="$(mktemp -d "$log_dir/skylight-session-probe-XXXXXX")"

ok() {
  echo "  PASS  $1${2:+  ($2)}"
  pass=$((pass + 1))
}

ko() {
  echo "  FAIL  $1${2:+  ($2)}"
  fail=$((fail + 1))
}

skipped() {
  echo "  SKIP  $1${2:+  ($2)}"
  skip=$((skip + 1))
}

results() {
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  if ((fail > 0)); then
    exit 1
  fi
  exit 0
}

echo "=== macOS SkyLight session-creation symbol probe (M0.c Stage A) ==="
echo ""

# --- 1. The probe source ----------------------------------------------------
#
# Checked before the macOS gate: the source-level safety property is the half of
# this test that a Linux CI runner can still enforce, and it is the half whose
# violation is most costly.

if [[ -f "$probe_source" ]]; then
  ok "the probe source exists" "${probe_source#"$repo_root"/}"
else
  ko "the probe source exists" "missing $probe_source"
  results
fi

# --- 2. The safety contract, asserted against the source --------------------
#
# Each symbol row in the probe's table names the symbol and its disposition on
# the same line, so "is this entry point ever invoked?" is a grep away. Anything
# that creates, releases, switches or otherwise mutates WindowServer session
# state must carry CALL_NEVER.
mutating_symbols=(
  SLSCreateLoginSession
  CGSCreateLoginSession
  SLSCreateLoginSessionWithDataAndVisibility
  CGSCreateLoginSessionWithDataAndVisibility
  SLSCreateSession
  SLSCreateSessionWithDataAndOptions
  SLSCreateSessionWithDataAndVisibility
  SLSSessionCreateLoginSessionID
  SLSSessionCreateSessionIDWithOptions
  SLSessionOwnerCreateNewSessionWithAuditSessionID
  SLSessionOwnerCreateBySettingLoginwindowConnection
  SLSReleaseSession
  CGSReleaseSession
  SLSSessionReleaseSessionID
  SLSSessionSwitchToSessionID
  SLSSessionSwitchToAuditSessionID
  SLSSwitchConsoleToSession
)
unsafe=""
for symbol in "${mutating_symbols[@]}"; do
  row="$(grep -F "{\"$symbol\"," "$probe_source" || true)"
  if [[ -z "$row" ]]; then
    unsafe+=" $symbol(absent-from-table)"
  elif [[ "$row" != *CALL_NEVER* ]]; then
    unsafe+=" $symbol(not-CALL_NEVER)"
  fi
done
if [[ -z "$unsafe" ]]; then
  ok "every mutating session symbol is marked CALL_NEVER in the probe source" \
    "${#mutating_symbols[@]} symbols"
else
  ko "every mutating session symbol is marked CALL_NEVER in the probe source" "$unsafe"
fi

# --- macOS gate -------------------------------------------------------------

macos_checks=(
  "the probe builds with clang -Wall and no warnings"
  "the probe links only system libraries"
  "the probe runs to completion"
  "SkyLight.framework loads through dlopen"
  "the session-creation symbols resolve"
  "the session-teardown symbols resolve"
  "the read-only session queries resolve"
  "no probed symbol contradicts its expectation"
  "the CGS spellings are aliases of the SLS symbols"
  "SLSCopySessionList returns an array of session dictionaries"
  "the enumerated session carries the WindowServer identity keys"
  "the private query exposes a session ID the public API withholds"
  "the probe records that no create call was attempted"
)

if [[ "$(uname -s)" != "Darwin" ]]; then
  for check in "${macos_checks[@]}"; do
    skipped "$check" "not macOS"
  done
  results
fi

# --- 3. Hermetic build ------------------------------------------------------
#
# The dev shell's clang against the Nix-pinned SDK, no Xcode toolchain. A
# warning is treated as a failure rather than noise: this file is the reference
# for how the private API is reached, and a warning here means the reference is
# doing something the compiler cannot vouch for.
probe_bin="$work_dir/probe"
build_log="$work_dir/build.log"
build_ok=0
if clang -Wall -o "$probe_bin" "$probe_source" -framework CoreFoundation \
  >"$build_log" 2>&1 && [[ -x "$probe_bin" ]]; then
  if [[ -s "$build_log" ]]; then
    ko "the probe builds with clang -Wall and no warnings" "diagnostics in $build_log"
    sed 's/^/    /' "$build_log"
  else
    ok "the probe builds with clang -Wall and no warnings"
    build_ok=1
  fi
else
  ko "the probe builds with clang -Wall and no warnings" "build failed; log=$build_log"
  sed 's/^/    /' "$build_log"
fi

if ((build_ok == 0)); then
  # Everything below reads the probe's output; reporting twelve consequential
  # failures would bury the compiler diagnostics that actually explain them.
  for check in "${macos_checks[@]:1}"; do
    skipped "$check" "probe did not build"
  done
  results
fi

# --- 4. The artifact's own dependencies -------------------------------------
#
# SkyLight is reached through dlopen and must never appear as a link-time
# dependency; nor may the Nix store or an Xcode SDK leak into the binary.
bad_libs="$(otool -L "$probe_bin" | tail -n +2 | awk '{print $1}' |
  grep -E '^(/nix/store|/Applications/Xcode|.*/Xcode\.app|.*SkyLight)' || true)"
if [[ -z "$bad_libs" ]]; then
  ok "the probe links only system libraries" \
    "$(otool -L "$probe_bin" | tail -n +2 | wc -l | tr -d ' ') entries"
else
  ko "the probe links only system libraries"
  printf '    %s\n' $bad_libs
fi

# --- 5. Run it --------------------------------------------------------------

probe_log="$work_dir/probe.log"
probe_status=0
"$probe_bin" --enumerate >"$probe_log" 2>&1 || probe_status=$?
if ((probe_status == 0)); then
  ok "the probe runs to completion" "log=$probe_log"
else
  ko "the probe runs to completion" "exit=$probe_status; log=$probe_log"
fi

resolved() {
  grep -qE "^SYMBOL $1 RESOLVED " "$probe_log"
}

symbol_address() {
  awk -v want="$1" '$1 == "SYMBOL" && $2 == want && $3 == "RESOLVED" {print $4; exit}' "$probe_log"
}

if grep -q "^FRAMEWORK .*/SkyLight LOADED$" "$probe_log"; then
  ok "SkyLight.framework loads through dlopen"
else
  ko "SkyLight.framework loads through dlopen" "$(grep '^FRAMEWORK ' "$probe_log" || echo '<no line>')"
fi

# --- 6. The symbols M0.c's verdict rests on ---------------------------------

check_group() {
  local label="$1"
  shift
  local missing=""
  local symbol
  for symbol in "$@"; do
    resolved "$symbol" || missing+=" $symbol"
  done
  if [[ -z "$missing" ]]; then
    ok "$label" "$# symbols"
  else
    ko "$label" "unresolved:$missing"
  fi
}

# The exact three names M0.c enumerates, plus the modern spelling of the third.
check_group "the session-creation symbols resolve" \
  SLSCreateLoginSession \
  CGSCreateLoginSession \
  CGSCreateLoginSessionWithDataAndVisibility \
  SLSCreateLoginSessionWithDataAndVisibility

# A create path is only usable if the matching teardown exists.
check_group "the session-teardown symbols resolve" \
  SLSReleaseSession \
  CGSReleaseSession \
  SLSSessionReleaseSessionID

check_group "the read-only session queries resolve" \
  SLSCopySessionList \
  CGSCopySessionList \
  SLSCopyCurrentSessionDictionary

# Covers the negative controls in both directions: the probe reports a mismatch
# whenever an expected-present symbol vanishes or an expected-absent one starts
# resolving.
if grep -qE "^SYMBOL-SUMMARY resolved=[0-9]+ probed=[0-9]+ mismatched=0$" "$probe_log"; then
  ok "no probed symbol contradicts its expectation" \
    "$(grep '^SYMBOL-SUMMARY ' "$probe_log")"
else
  ko "no probed symbol contradicts its expectation" \
    "$(grep -E '^SYMBOL-(SUMMARY|MISMATCH) ' "$probe_log" | tr '\n' ' ')"
fi

# --- 7. CGS* and SLS* are one function under two names ----------------------
#
# CoreGraphics publishes the CGS names as re-exports of the SkyLight ones. If
# that ever stops being true the two spellings become separate code paths and
# every "fallback to the older spelling" assumption in M0.c has to be revisited.
alias_mismatch=""
for pair in \
  "SLSCreateLoginSession CGSCreateLoginSession" \
  "SLSCreateLoginSessionWithDataAndVisibility CGSCreateLoginSessionWithDataAndVisibility" \
  "SLSReleaseSession CGSReleaseSession" \
  "SLSCopySessionList CGSCopySessionList"; do
  sls_addr="$(symbol_address "${pair%% *}")"
  cgs_addr="$(symbol_address "${pair##* }")"
  if [[ -z "$sls_addr" || -z "$cgs_addr" || "$sls_addr" != "$cgs_addr" ]]; then
    alias_mismatch+=" ${pair%% *}=${sls_addr:-<none>}/${pair##* }=${cgs_addr:-<none>}"
  fi
done
if [[ -z "$alias_mismatch" ]]; then
  ok "the CGS spellings are aliases of the SLS symbols" "4 pairs share an address"
else
  ko "the CGS spellings are aliases of the SLS symbols" "$alias_mismatch"
fi

# --- 8. What the read-only enumeration actually returned --------------------

if grep -q "^QUERY SLSCopySessionList RESULT array$" "$probe_log"; then
  session_count="$(awk '/^SESSION-COUNT /{print $2; exit}' "$probe_log")"
  if [[ -n "$session_count" ]] && ((session_count >= 1)); then
    ok "SLSCopySessionList returns an array of session dictionaries" \
      "$session_count session(s)"
  else
    ko "SLSCopySessionList returns an array of session dictionaries" \
      "count='${session_count:-<none>}'"
  fi
else
  ko "SLSCopySessionList returns an array of session dictionaries" \
    "$(grep '^QUERY SLSCopySessionList ' "$probe_log" || echo '<not called>')"
fi

# The keys a session-creation design would have to read back: the WindowServer
# session ID, the owning uid, the audit session ID that ties the session to
# launchd's gui/<uid> domain, and whether it holds the console.
missing_keys=""
for key in kCGSSessionIDKey kCGSSessionUserIDKey kCGSSessionAuditIDKey kCGSSessionOnConsoleKey; do
  grep -qE "^SESSION 0 $key = " "$probe_log" || missing_keys+=" $key"
done
if [[ -z "$missing_keys" ]]; then
  ok "the enumerated session carries the WindowServer identity keys" \
    "id=$(awk '$1=="SESSION" && $3=="kCGSSessionIDKey" {print $5; exit}' "$probe_log")"
else
  ko "the enumerated session carries the WindowServer identity keys" "missing:$missing_keys"
fi

# The reason the private query is worth having at all: the public
# CGSessionCopyCurrentDictionary omits kCGSSessionIDKey, which is precisely the
# handle a create/release cycle would need. If a future macOS adds it to the
# public dictionary, the private dependency can be dropped — so this asserts the
# gap rather than assuming it.
if grep -qE "^CURRENT-SESSION 0 kCGSSessionIDKey = " "$probe_log" &&
  ! grep -qE "^PUBLIC-CURRENT-SESSION 0 kCGSSessionIDKey = " "$probe_log"; then
  ok "the private query exposes a session ID the public API withholds"
elif grep -qE "^PUBLIC-CURRENT-SESSION 0 kCGSSessionIDKey = " "$probe_log"; then
  ko "the private query exposes a session ID the public API withholds" \
    "the public dictionary now carries kCGSSessionIDKey; the private query may be unnecessary"
else
  ko "the private query exposes a session ID the public API withholds" \
    "the private query no longer carries kCGSSessionIDKey either"
fi

# --- 9. The probe's own record of what it did not do ------------------------

if grep -q "^CREATE-CALL NOT-ATTEMPTED " "$probe_log"; then
  ok "the probe records that no create call was attempted"
else
  ko "the probe records that no create call was attempted" \
    "no CREATE-CALL line in $probe_log"
fi

results
