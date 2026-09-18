#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — the macOS isolated executor session, reached through both public entry
# points.
#
# What this measures
# ------------------
# The AppKit fixture runs inside the managed image's long-lived `agent-harbor`
# Aqua session. Its accessibility tree is then fetched twice — once through
# `ah desktop tree --json` and once through the MCP server's
# `desktop_get_tree` tool — and the two normalized payloads must be identical.
#
# Why that is a real assertion and not a tautology
# ------------------------------------------------
# Three things are checked alongside the comparison, and without all three an
# "identical" result would mean nothing:
#
#   1. Both trees must contain every name the fixture's golden contract lists.
#      Two empty trees are identical too; two trees that both describe the
#      fixture are not empty.
#   2. The comparison itself must be able to fail. The test perturbs one node
#      name in the CLI payload and requires the same comparison to report a
#      difference.
#   3. The MCP payload must be the *production* payload, not a description of
#      the request. Before M3.c the server answered every `tools/call` by
#      echoing the parsed `DesktopRequest`; that echo has no `role`/`children`
#      and would fail (1), but the test also asserts the shape explicitly so the
#      regression is named rather than inferred.
#
# And the route itself is proved non-vacuous: the same command with the isolated
# backend *not* selected must fail, because the current-user macOS path is
# Appium Mac2 and the managed image carries no full Xcode. If it ever succeeds,
# the isolated route is not what produced the tree.
#
# What this does to the guest
# ---------------------------
# It stages a fixture app and launches it into the executor account's session.
# It does not reboot and does not rewrite the login configuration — the M3.c
# provisioner establishes the session at boot. Still guest-only, still refuses
# other fleets' VM-name prefixes.
#
# Live-half configuration:
#   AH_MACOS_EXECUTOR_VM        tart VM name (IP resolved with `tart ip`)
#   AH_MACOS_EXECUTOR_SSH_HOST  host/IP, as an alternative to the VM name
#   AH_MACOS_EXECUTOR_SSH_USER  admin account (default: image.json base.adminUser)
#   AH_MACOS_EXECUTOR_SSH_PASSWORD  its password (default: same as the user name)
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-session).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

echo "=== M3.c: CLI and MCP agree on the isolated session's tree ==="
echo ""
echo "--- instruments ---"

# --- 1. The image definition carries the isolated-session contract ------------
#
# Asserted at the source so this half runs on Linux CI too: the day somebody
# drops console auto-login from the image, or points the dispatch at a wrapper
# script instead of the signed bundle, this fails here rather than three hours
# later inside a guest.

if [[ -f "$image_json" ]]; then
  mechanism="$(json_get isolatedSession.mechanism 2>/dev/null || true)"
  auto_login="$(json_get isolatedSession.autoLoginUser 2>/dev/null || true)"
  account_declared="$(json_get account.name)"
  if [[ "$mechanism" == "console-auto-login" && "$auto_login" == "$account_declared" ]]; then
    ok "the image definition gives the executor account a long-lived Aqua session" \
      "$mechanism for $auto_login"
  else
    ko "the image definition gives the executor account a long-lived Aqua session" \
      "mechanism='$mechanism' autoLoginUser='$auto_login' account='$account_declared'"
  fi
else
  ko "the image definition gives the executor account a long-lived Aqua session" \
    "no ${image_json#"$repo_root"/}"
fi

if grep -q 'autoLoginUser' "$provisioner" && grep -q 'kcpassword' "$provisioner"; then
  ok "the provisioner establishes that session, rather than leaving it to a test" \
    "both halves of auto-login are written"
else
  ko "the provisioner establishes that session, rather than leaving it to a test" \
    "autoLoginUser/kcpassword missing from ${provisioner#"$repo_root"/}"
fi

# The single property that keeps TCC applying to dispatched work. See
# crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs.
routing_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs"
if [[ -f "$routing_src" ]] &&
  grep -q 'bundle_executable' "$routing_src" &&
  grep -q 'launchctl' "$routing_src"; then
  ok "dispatched work runs the signed bundle itself under launchctl" \
    "${routing_src#"$repo_root"/}"
else
  ko "dispatched work runs the signed bundle itself under launchctl" \
    "${routing_src#"$repo_root"/} does not dispatch the bundle executable"
fi

# The MCP server must execute rather than echo, or "CLI and MCP agree" is a
# statement about two different kinds of object.
mcp_exec_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_exec.rs"
if [[ -f "$mcp_exec_src" ]] && grep -q 'provider::fetch_tree' "$mcp_exec_src"; then
  ok "the MCP server executes tools through the same provider the CLI uses" \
    "${mcp_exec_src#"$repo_root"/}"
else
  ko "the MCP server executes tools through the same provider the CLI uses" \
    "no shared provider call in ${mcp_exec_src#"$repo_root"/}"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the executor account holds a long-lived Aqua session"
  "the fixture app runs in the isolated session"
  "the CLI reads the fixture's tree through the isolated session"
  "the CLI route fails without the isolated backend"
  "the MCP server reads the same tree through the same session"
  "the MCP payload is a tree, not an echo of the request"
  "the fixture's window has an accessibility element"
  "both trees carry every name the golden contract lists"
  "the CLI and MCP trees are identical after normalization"
  "the comparison detects a one-node difference"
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
if [[ -z "$account_uid" ]]; then
  ko "the executor account holds a long-lived Aqua session" "no $account account"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no $account account"; done
  results
fi

# The session is an image property now, so it is *observed*, not configured.
# Poll rather than sample once: a guest that has just booted is still starting
# the session's services.
gui_state=""
for _ in $(seq 1 48); do
  gui_state="$(vm "sudo launchctl print gui/$account_uid 2>&1 | head -1" 2>/dev/null)"
  grep -q "gui/$account_uid = {" <<<"$gui_state" && break
  sleep 5
done
console_user="$(vm "echo 'show State:/Users/ConsoleUser' | scutil 2>/dev/null | awk '/kCGSSessionUserNameKey/ {print \$3; exit}'" 2>/dev/null | tr -d '\r\n')"
if grep -q "gui/$account_uid = {" <<<"$gui_state" && [[ "$console_user" == "$account" ]]; then
  ok "the executor account holds a long-lived Aqua session" \
    "gui/$account_uid up, console user is $console_user"
else
  ko "the executor account holds a long-lived Aqua session" \
    "gui: $(tr '\n' ' ' <<<"$gui_state"); console user: ${console_user:-<none>}"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no Aqua session"; done
  results
fi

# --- stage and launch the fixture into that session --------------------------

stage_fixture || {
  ko "the fixture app runs in the isolated session" "staging failed; see ${work_dir#"$repo_root"/}/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "fixture unavailable"; done
  results
}

launch_fixture
fixture_pid="$(vm "pgrep -f '$fixture_app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the fixture app runs in the isolated session" "pid $fixture_pid, launched with launchctl asuser $account_uid"
else
  ko "the fixture app runs in the isolated session" "no fixture process"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no fixture"; done
  results
fi

# --- the CLI route -----------------------------------------------------------

isolated_env="AH_DESKTOP_SESSION_BACKEND=macos-isolated AH_MACOS_ISOLATED_MANIFEST=$manifest"

# Read until the tree settles, rather than reading once and hoping.
#
# An AppKit application answers accessibility queries before its view hierarchy
# has finished coming up: a read taken moments after launch can be a node short
# of the tree the same, unchanged application vends a second later. The MCP read
# below necessarily happens after this one, so comparing an *unsettled* CLI read
# against it reports a one-node difference on every run — a defect of this test,
# not a disagreement between the two entry points. A fixed sleep only moves the
# race; polling removes it. Two consecutive reads that normalize identically are
# the settling criterion, and the settled payload is what the comparison below
# uses.
#
# This is only ever allowed to make the test *stricter*: it never retries a
# failed read into a passing one — a read that does not settle is reported as
# such, with its last payload left on disk.
normalize="$repo_root/tests/computer-use/support/normalize_tree.py"
cli_prev="$work_dir/cli-previous-normalized.json"
cli_settled=0
: >"$cli_prev"
for _ in $(seq 1 20); do
  cli_out="$(vm "sudo env $isolated_env $bundle_exec desktop tree --app $fixture_name --json" 2>"$work_dir/cli.err")"
  printf '%s\n' "$cli_out" >"$work_dir/cli-tree.json"
  if ! python3 "$normalize" "$work_dir/cli-tree.json" >"$work_dir/cli-this-normalized.json" 2>/dev/null; then
    sleep 3
    continue
  fi
  if [[ -s "$cli_prev" ]] && cmp -s "$cli_prev" "$work_dir/cli-this-normalized.json"; then
    cli_settled=1
    break
  fi
  cp "$work_dir/cli-this-normalized.json" "$cli_prev"
  sleep 3
done

if ((cli_settled == 1)); then
  nodes="$(python3 "$normalize" --count "$work_dir/cli-tree.json")"
  ok "the CLI reads the fixture's tree through the isolated session" \
    "$nodes nodes, stable across two consecutive reads"
else
  ko "the CLI reads the fixture's tree through the isolated session" \
    "$(tr '\n' ' ' <"$work_dir/cli.err" | cut -c1-200); see ${work_dir#"$repo_root"/}/cli-tree.json"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no settled CLI tree"; done
  results
fi

# The anti-vacuity control for the route. Without the isolated backend the macOS
# provider goes to Appium Mac2, whose WebDriverAgentMac is XCTest and needs a
# full Xcode this image does not carry. If this *succeeds*, the isolated session
# is not what produced the tree above and the whole result is meaningless.
control_out="$(vm "sudo $bundle_exec desktop tree --app $fixture_name --json" 2>&1)"
printf '%s\n' "$control_out" >"$work_dir/cli-no-backend.log"
if python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$work_dir/cli-no-backend.log" 2>/dev/null; then
  ko "the CLI route fails without the isolated backend" \
    "the current-user path returned a tree too, so the isolated route is not the discriminator"
else
  ok "the CLI route fails without the isolated backend" \
    "$(tr '\n' ' ' <<<"$control_out" | cut -c1-90)"
fi

# --- the MCP route -----------------------------------------------------------

mcp_request="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"desktop_get_tree\",\"arguments\":{\"app\":\"$fixture_name\"}}}"
mcp_out="$(vm "printf '%s\n' '$mcp_request' | sudo env $isolated_env $bundle_exec desktop mcp-server --stdio" 2>"$work_dir/mcp.err")"
printf '%s\n' "$mcp_out" >"$work_dir/mcp-response.json"
if python3 - "$work_dir/mcp-response.json" "$work_dir/mcp-tree.json" <<'PY'; then
import json, sys
envelope = json.load(open(sys.argv[1]))
if "error" in envelope:
    raise SystemExit(f"JSON-RPC error: {envelope['error']}")
text = envelope["result"]["content"][0]["text"]
json.dump(json.loads(text), open(sys.argv[2], "w"))
PY
  ok "the MCP server reads the same tree through the same session" \
    "tools/call returned a payload"
else
  ko "the MCP server reads the same tree through the same session" \
    "$(tr '\n' ' ' <<<"$mcp_out" | cut -c1-200); see ${work_dir#"$repo_root"/}/mcp-response.json"
  for check in "${live_checks[@]:6}"; do skipped "$check" "no MCP tree"; done
  results
fi

# Before M3.c the server echoed the parsed DesktopRequest. That echo is JSON and
# would survive the parse above, so the shape is asserted by name.
if python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
raise SystemExit(0 if ("role" in doc and "children" in doc and "type" not in doc) else 1)
' "$work_dir/mcp-tree.json"; then
  ok "the MCP payload is a tree, not an echo of the request" "role/children present"
else
  ko "the MCP payload is a tree, not an echo of the request" \
    "$(head -c 200 "$work_dir/mcp-tree.json")"
fi

# --- the comparison ----------------------------------------------------------

# The window element is asserted separately from the golden-contract names
# below, because the two say different things when they fail and conflating them
# sends the reader to the wrong place.
#
# "The entry points disagree" is a contract regression in this repository. "The
# application has no AXWindow" is not: on a *freshly built* image it does have
# one, and the whole contract is reachable beneath it. That check fails only on a
# guest whose executor account had already logged in before it was provisioned —
# Setup Assistant's full-screen loginwindow window is then already up, and every
# application's AXWindows answers `count = 1` with an element CFEqual to the
# application itself, returning kAXErrorAttributeUnsupported (-25205) for
# position, size and subrole. The fix is to delete that guest and build a fresh
# one with build-macos-executor-image.sh; it is never a reason to debug the
# AXUIElement reader. See M3.c's Implementation Details.
if python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for child in doc.get("children", []):
    if child.get("role") in ("frame", "window") and child.get("bounds"):
        raise SystemExit(0)
raise SystemExit(1)
' "$work_dir/cli-tree.json"; then
  ok "the fixture's window has an accessibility element" \
    "a window child with bounds is present"
else
  ko "the fixture's window has an accessibility element" \
    "no window child with bounds; on a guest provisioned after its executor account had already logged in, Setup Assistant owns the session and AXWindows[0] is CFEqual to the application element (-25205 for position/size). Delete this guest and build a fresh one with build-macos-executor-image.sh"
fi

golden_missing=""
while IFS= read -r control; do
  [[ -z "$control" ]] && continue
  for file in "$work_dir/cli-tree.json" "$work_dir/mcp-tree.json"; do
    grep -qF "\"$control\"" "$file" || golden_missing+=" '$control'(${file##*/})"
  done
done <<<"$(golden_control_names)"
if [[ -z "$golden_missing" ]]; then
  ok "both trees carry every name the golden contract lists" \
    "$(golden_control_names | grep -c .) names, in both payloads"
else
  ko "both trees carry every name the golden contract lists" "missing:$golden_missing"
fi

python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  "$work_dir/cli-tree.json" >"$work_dir/cli-normalized.json"
python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  "$work_dir/mcp-tree.json" >"$work_dir/mcp-normalized.json"
if diff -q "$work_dir/cli-normalized.json" "$work_dir/mcp-normalized.json" >/dev/null 2>&1; then
  ok "the CLI and MCP trees are identical after normalization" \
    "$(wc -c <"$work_dir/cli-normalized.json" | tr -d ' ') bytes, byte for byte"
else
  ko "the CLI and MCP trees are identical after normalization" \
    "$(diff "$work_dir/cli-normalized.json" "$work_dir/mcp-normalized.json" | head -6 | tr '\n' ' ')"
fi

# The control for the comparison. Perturb one node name in the CLI payload and
# require the same normalize-and-diff to notice: a comparison that cannot fail
# is not evidence that the two entry points agree.
python3 "$repo_root/tests/computer-use/support/normalize_tree.py" \
  --perturb "$work_dir/cli-tree.json" >"$work_dir/cli-perturbed.json"
if diff -q "$work_dir/cli-perturbed.json" "$work_dir/mcp-normalized.json" >/dev/null 2>&1; then
  ko "the comparison detects a one-node difference" \
    "a perturbed tree still compared equal, so the comparison proves nothing"
else
  ok "the comparison detects a one-node difference" \
    "one renamed node is enough to make the diff fail"
fi

results
