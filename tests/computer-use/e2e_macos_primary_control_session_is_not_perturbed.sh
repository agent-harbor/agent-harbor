#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — automation in the isolated agent session must not perturb the primary
# control session.
#
# Where the control session *is*, and why that is not a detail
# ------------------------------------------------------------
# M0.c Stage B established that a macOS guest admits exactly one Aqua session:
# the off-console SkyLight create yields a uid-0 loginwindow session with no
# `gui/<uid>` for anybody, the console-taking create cannot be released, and
# `CGSession -switchToUserID` no longer ships on macOS 26.5. The managed image
# gives that single session to the executor account.
#
# So on macOS there is no second session on the same machine to be the control
# session — the control session is the *operator's own Mac*, and the isolation
# boundary is the VM. That is the concrete reason M3.c supports macOS isolated
# mode only on the managed executor image family. This test measures the
# property that actually matters under that model: work driven into the agent
# session leaves the host's session untouched.
#
# How the assertion is kept honest
# --------------------------------
# "Nothing changed" is the easiest assertion in the world to pass by accident —
# it passes when the automation never ran, when the probe reads a constant, and
# when the two are on different machines and the probe was never capable of
# noticing anything. So the *same two probes*, in the *same spelling*, are run
# against both sessions, and the test requires:
#
#   * the frontmost-application probe to report *different* applications for the
#     two sessions, so it is demonstrably reading per-session state and not a
#     constant, and
#   * the agent session's clipboard to **change** while the control session's
#     does not.
#
# A probe that cannot tell the two sessions apart, or cannot detect a change,
# fails those requirements first, and the "unchanged" results then prove nothing.
# That is the anti-vacuity control, and it needs no mutation of the host
# whatsoever — the token that must not leak is written into the *guest's*
# pasteboard.
#
# What this does to the host
# --------------------------
# Nothing. Both host probes are read-only and need no TCC grant:
# `lsappinfo front` is LaunchServices, and `pbpaste` reads the pasteboard the
# operator already owns. Neither raises a consent dialog, neither writes
# anything, and the host clipboard is only ever *read* — the token that must not
# leak is written into the **guest's** pasteboard.
#
# Live-half configuration: see e2e_macos_isolated_session_cli_and_mcp_contract_match.sh.
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-session).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

echo "=== M3.c: the primary control session is not perturbed ==="
echo ""
echo "--- instruments ---"

# --- 1. The host probes exist and are the read-only ones ---------------------

missing_probe=""
for tool in /usr/bin/lsappinfo /usr/bin/pbpaste; do
  [[ -x "$tool" ]] || missing_probe+=" $tool"
done
if [[ "$(uname -s)" != "Darwin" ]]; then
  skipped "the control-session probes are present" "not macOS"
elif [[ -z "$missing_probe" ]]; then
  ok "the control-session probes are present" "lsappinfo + pbpaste, both read-only"
else
  ko "the control-session probes are present" "missing:$missing_probe"
fi

# --- 2. The image records why there is only one Aqua session ------------------
#
# Asserted at the source so it runs on Linux CI too: if somebody later claims a
# second concurrent session on the same guest, this is the statement that has to
# be revisited, and it should fail loudly rather than sit here as folklore.

if [[ -f "$image_json" ]] &&
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
why = doc.get("isolatedSession", {}).get("why", "")
why = why.lower()
raise SystemExit(0 if "console auto-login" in why and "exactly one" in why else 1)
' "$image_json"; then
  ok "the image records that a guest admits exactly one Aqua session" \
    "isolatedSession.why"
else
  ko "the image records that a guest admits exactly one Aqua session" \
    "isolatedSession.why does not state it"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the fixture app runs in the isolated session"
  "the isolated automation endpoint answers from the agent session"
  "the frontmost probe reads per-session state, not a constant"
  "the agent session's clipboard changed"
  "the control session's frontmost application is unchanged"
  "the control session's clipboard is unchanged"
  "the agent session's clipboard token did not leak to the control session"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do skipped "$check" "image unreachable"; done
  results
fi

account="$(json_get account.name)"
bundle_exec="$(json_get bundle.path)/$(json_get bundle.executable)"
manifest="$(json_get manifestPath)"
account_uid="$(vm "id -u $account" 2>/dev/null | tr -d '\r\n')"
isolated_env="AH_DESKTOP_SESSION_BACKEND=macos-isolated AH_MACOS_ISOLATED_MANIFEST=$manifest"

# ---------------------------------------------------------------------------
# The two probes. Identical spelling on both sides; only the execution context
# differs. That symmetry is what makes the agent-side change evidence about the
# control-side stability.
# ---------------------------------------------------------------------------

# `lsappinfo front` prints an ASN; `lsappinfo info -only name` then prints
# `"LSDisplayName"="Finder"`. Only the value is wanted, so both sides unwrap it
# the same way.
lsappinfo_name() { sed -n 's/.*"LSDisplayName"="\([^"]*\)".*/\1/p'; }

host_frontmost() {
  local asn name
  asn="$(/usr/bin/lsappinfo front 2>/dev/null | tr -d '\r\n')"
  [[ -n "$asn" ]] || {
    echo "<none>"
    return
  }
  name="$(/usr/bin/lsappinfo info -only name "$asn" 2>/dev/null | lsappinfo_name)"
  echo "${name:-<unnamed>}"
}

host_clipboard_digest() {
  /usr/bin/pbpaste 2>/dev/null | shasum -a 256 | awk '{print $1}'
}

# `launchctl asuser <uid>` is what puts a probe in the agent session's context;
# without it `lsappinfo`/`pbpaste` answer for whatever session the SSH login is
# attached to, which is none.
agent_frontmost() {
  local asn name
  asn="$(vm "sudo launchctl asuser $account_uid sudo -u $account /usr/bin/lsappinfo front" 2>/dev/null | tr -d '\r\n')"
  [[ -n "$asn" ]] || {
    echo "<none>"
    return
  }
  # The ASN is passed unquoted on purpose: `lsappinfo` wants its own
  # `ASN:0x0-0x3003:` spelling as a bare word and answers nothing at all for a
  # quoted one, which shows up as a nameless application rather than an error.
  name="$(vm "sudo launchctl asuser $account_uid sudo -u $account /usr/bin/lsappinfo info -only name $asn" 2>/dev/null | lsappinfo_name)"
  echo "${name:-<unnamed>}"
}

agent_clipboard_digest() {
  vm "sudo launchctl asuser $account_uid sudo -u $account /usr/bin/pbpaste" 2>/dev/null |
    shasum -a 256 | awk '{print $1}'
}

# --- before ------------------------------------------------------------------

stage_fixture || {
  ko "the fixture app runs in the isolated session" "staging failed"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no fixture"; done
  results
}
launch_fixture
fixture_pid="$(vm "pgrep -f '$fixture_app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the fixture app runs in the isolated session" "pid $fixture_pid"
else
  ko "the fixture app runs in the isolated session" "no fixture process"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no fixture"; done
  results
fi

host_front_before="$(host_frontmost)"
host_clip_before="$(host_clipboard_digest)"
agent_front_before="$(agent_frontmost)"
agent_clip_before="$(agent_clipboard_digest)"
echo "      host  before: frontmost=$host_front_before clipboard=${host_clip_before:0:12}"
echo "      agent before: frontmost=$agent_front_before clipboard=${agent_clip_before:0:12}"

# --- the automation ----------------------------------------------------------
#
# Something has to actually happen in the agent session, or the control
# session's stability is a statement about a machine nobody touched. Two things
# do: the isolated automation endpoint is driven (a real tree read through the
# routed CLI, which executes as a LaunchAgent inside gui/<uid>), and the agent
# session's pasteboard is written.
#
# The endpoint drive is deliberately a *read* rather than a click, and that is a
# scoping choice rather than a limitation: the routed write path is measured by
# the contract test, which drives the fixture's Login button through
# `ah desktop action ... click` and observes the label change. What this test is
# for is the control session's stability, so it keeps its own perturbation of the
# agent session to the smallest thing that is still unambiguously automation.

tree_json="$(vm "sudo env $isolated_env $bundle_exec desktop tree --app $fixture_name --json --max-depth 3" 2>"$work_dir/tree.err")"
printf '%s\n' "$tree_json" >"$work_dir/tree.json"
if python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
raise SystemExit(0 if doc.get("role") == "application" and doc.get("name") else 1)
' "$work_dir/tree.json" 2>/dev/null; then
  ok "the isolated automation endpoint answers from the agent session" \
    "$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc["name"])' "$work_dir/tree.json")"
else
  ko "the isolated automation endpoint answers from the agent session" \
    "$(tr '\n' ' ' <"$work_dir/tree.err" | cut -c1-160)"
fi

# A unique token in the *guest's* pasteboard. This is the value that must not
# appear on the host: a shared pasteboard is the most plausible way an isolated
# session could leak into the operator's, so it is tested directly rather than
# only through a digest comparison.
token="ah-m3c-$(date +%s)-$RANDOM"
vm "sudo launchctl asuser $account_uid sudo -u $account sh -c 'printf %s \"$token\" | /usr/bin/pbcopy'" \
  >/dev/null 2>&1
sleep 2

# --- after -------------------------------------------------------------------

host_front_after="$(host_frontmost)"
host_clip_after="$(host_clipboard_digest)"
agent_front_after="$(agent_frontmost)"
agent_clip_after="$(agent_clipboard_digest)"
host_clip_text="$(/usr/bin/pbpaste 2>/dev/null)"
echo "      host  after:  frontmost=$host_front_after clipboard=${host_clip_after:0:12}"
echo "      agent after:  frontmost=$agent_front_after clipboard=${agent_clip_after:0:12}"

# The two controls. Without these, "unchanged" is worthless.
#
# The frontmost probe is the same two commands on both sides; if it returned the
# same answer for both sessions it would be reading something session-independent
# and the host result would carry no information.
if [[ -n "$host_front_after" && -n "$agent_front_after" &&
  "$host_front_after" != "$agent_front_after" ]]; then
  ok "the frontmost probe reads per-session state, not a constant" \
    "host=$host_front_after agent=$agent_front_after"
else
  ko "the frontmost probe reads per-session state, not a constant" \
    "both sessions report $host_front_after, so the probe cannot distinguish them"
fi

if [[ -n "$agent_clip_after" && "$agent_clip_after" != "$agent_clip_before" ]]; then
  ok "the agent session's clipboard changed" \
    "${agent_clip_before:0:12} -> ${agent_clip_after:0:12}"
else
  ko "the agent session's clipboard changed" \
    "still ${agent_clip_after:0:12}, so the clipboard probe detects no drift"
fi

# The assertions the milestone actually asks for.
if [[ "$host_front_after" == "$host_front_before" ]]; then
  ok "the control session's frontmost application is unchanged" "$host_front_after"
else
  ko "the control session's frontmost application is unchanged" \
    "$host_front_before -> $host_front_after"
fi

if [[ "$host_clip_after" == "$host_clip_before" ]]; then
  ok "the control session's clipboard is unchanged" "sha256 ${host_clip_after:0:12}"
else
  ko "the control session's clipboard is unchanged" \
    "${host_clip_before:0:12} -> ${host_clip_after:0:12}"
fi

if grep -qF "$token" <<<"$host_clip_text"; then
  ko "the agent session's clipboard token did not leak to the control session" \
    "the host pasteboard now contains $token"
else
  ok "the agent session's clipboard token did not leak to the control session" \
    "$token is only in the guest"
fi

results
