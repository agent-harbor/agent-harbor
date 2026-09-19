#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — `ah desktop windows` and `ah desktop list-apps`, on the isolated route.
#
# What this measures, and why the verb list matters
# -------------------------------------------------
# M3.c put `tree`, `action`, `focus`, `type`, `key` and `click` on the isolated
# route and M3.d added `screenshot` and `record`. These two were left running in
# the caller's context, and on the managed executor image the caller's context
# is an SSH child: TCC attributes a decision to the *responsible process*, that
# process is `sshd`, and M0.d deliberately revokes the base image's blanket
# `sshd` grants.
#
# The two verbs degrade differently under that, and the difference is the whole
# reason this file exists rather than a single assertion:
#
#   * `windows` walks `AXUIElement`, so it hits `ensure_trusted()` and *fails
#     loudly* with "macOS Accessibility permission is not granted to this
#     binary". Bad, but visible.
#
#   * `list-apps` shells out to `lsappinfo`, which needs no TCC grant at all.
#     An SSH child running as the admin account gets an *empty listing and exit
#     0* — no error anywhere, a well-formed `[]` that a caller cannot tell from
#     "nothing is running". That is the M0.d NULL-`csreq` failure shape again: a
#     pass that means nothing.
#
# The `list-apps` control has one measured subtlety that this file states rather
# than papers over. `lsappinfo` answers for the caller's *privilege*, not for
# its TCC identity: run as **root** over SSH it reads the same Launch Services
# database the console session uses and returns exactly what the isolated route
# returns. So a root-vs-root comparison does not discriminate for this verb on
# this image, and the anti-vacuity control is deliberately the *unprivileged*
# SSH child — which is also the realistic one, since an agent over SSH is not
# root. Check 10 below pins that coincidence down so the day it stops holding,
# this test says so instead of silently changing what it proves.
#
# Because of that, "the listing was produced by the isolated session" is not
# left resting on the payload alone. `IsolatedSession::dispatch` is the only
# thing in the tree that creates `/var/tmp/agent-harbor/isolated`, so the live
# half removes that directory and requires each verb to bring it back — direct,
# race-free evidence that the verb's work went through a LaunchAgent in
# `gui/<uid>` rather than running where it was called. (The job itself is
# observable too: a poll of `launchctl print gui/502` during a `list-apps` run
# catches `dev.agentharbor.desktop-isolated.<uuid>` in the domain. That is a
# race against a 0.4 s dispatch, so it is not what the check asserts.)
#
# There is no shared cross-platform schema to re-parse at this boundary the way
# M1.c's `ArtifactManifest` serves the captures. Linux's `list-apps` emits an
# AT-SPI-shaped `AppInfo` (`role`, `states`, `childCount`) read out of an
# accessibility tree; macOS's emits a Launch Services `{name, pid}`; and
# `windows` has no Linux implementation at all. Rather than inventing a common
# type from the macOS side, the macOS shapes are *named* — `WindowInfo` and
# `MacAppSummary` in `macos_substrate.rs` — and the dispatch boundary re-parses
# through them. Being macOS-local they can carry `deny_unknown_fields`, which
# the shared manifest deliberately does not, so this boundary rejects an added
# field as well as a renamed, dropped or mistyped one.
#
# Live-half configuration: see e2e_macos_isolated_session_cli_and_mcp_contract_match.sh.
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-listings).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

isolated_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs"
windows_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/windows.rs"
convenience_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/convenience.rs"
substrate_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_substrate.rs"
domain_types_dir="$repo_root/crates/ah-domain-types/src"

echo "=== M3.c: the window and application listings, on the isolated route ==="
echo ""
echo "--- the routing, asserted at the source ---"

# --- 1/2. Each verb's macOS arm dispatches rather than reading locally -------
#
# Asserted per verb rather than once, because the two live in different files
# and one could be routed while the other silently was not — which is exactly
# the state this task found them in.

route_check() { # file impl-marker verb method
  local src="$1" marker="$2" verb="$3" method="$4"
  if [[ -f "$src" ]] &&
    python3 - "$src" "$marker" "$method" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
marker, method = sys.argv[2], sys.argv[3]
block = text.split(marker, 1)
if len(block) < 2:
    raise SystemExit(1)
body = block[1]
# The macOS arm must consult the isolated route *and* call the dispatching
# method on it. Consulting `active()` without calling through would compile and
# read locally anyway.
window = body[:3000]
ok = "macos_isolated::active()" in window and re.search(rf"\.{method}\(", window)
raise SystemExit(0 if ok else 1)
PY
    ok "\`ah desktop $verb\` dispatches into the isolated session" \
      "${src#"$repo_root"/} calls IsolatedSession::$method"
  else
    ko "\`ah desktop $verb\` dispatches into the isolated session" \
      "${src#"$repo_root"/} still reads in the caller's context — on the managed image that is an SSH child"
  fi
}

route_check "$windows_src" "impl WindowsArgs {" "windows" "list_windows"
route_check "$convenience_src" "impl ListAppsArgs {" "list-apps" "list_apps"

# --- 3. The dispatch is skipped when this process *is* the inner leg ---------
#
# Without the `running_inside()` guard the dispatched job would dispatch a job,
# and the dispatch would recurse until the 180 s timeout — reported as "the verb
# did not complete", which reads like a broken guest rather than a loop.

recursion_guarded=1
for src in "$windows_src" "$convenience_src"; do
  grep -q 'running_inside()' "$src" || recursion_guarded=0
done
if ((recursion_guarded == 1)); then
  ok "the in-session leg never dispatches again" \
    "both arms guard on !isolated.running_inside()"
else
  ko "the in-session leg never dispatches again" \
    "a missing running_inside() guard makes the dispatched job dispatch a job"
fi

# --- 4. Both dispatched argvs spell out --json ------------------------------
#
# Whatever the outer leg was asked for. Without it the outer leg would be
# parsing `3 window(s) found.` as a listing.

if [[ -f "$isolated_src" ]] &&
  python3 - "$isolated_src" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
for fn in ("windows_argv", "list_apps_argv"):
    match = re.search(rf"fn {fn}\([\s\S]*?\n\}}", text)
    if not match or '"--json"' not in match.group(0):
        raise SystemExit(1)
raise SystemExit(0)
PY
  ok "the dispatched listing always asks the inner leg for JSON" \
    "windows_argv and list_apps_argv both spell out --json"
else
  ko "the dispatched listing always asks the inner leg for JSON" \
    "an argv without --json makes the outer leg scrape prose for a listing"
fi

# --- 5. The filters travel with the dispatch --------------------------------
#
# The alternative — dispatch unfiltered and filter the result on the way back —
# gives the same answer today and is a second matcher that can drift from the
# first tomorrow. A drift there shows up as a window list that is subtly wrong,
# which is worse than one that is missing.

if [[ -f "$isolated_src" ]] &&
  python3 - "$isolated_src" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
match = re.search(r"fn windows_argv\([\s\S]*?\n\}", text)
if not match:
    raise SystemExit(1)
body = match.group(0)
raise SystemExit(0 if all(f'"{flag}"' in body for flag in ("--app", "--focused", "--workspace")) else 1)
PY
  ok "the window listing's filters travel into the guest" \
    "--app, --focused and --workspace are all forwarded"
else
  ko "the window listing's filters travel into the guest" \
    "a filter applied only on the way back is a second matcher that can drift"
fi

# --- 6. The boundary re-parses through a type, not opaque JSON --------------

if [[ -f "$isolated_src" ]] &&
  grep -q 'fn parse_window_listing' "$isolated_src" &&
  grep -q 'fn parse_app_listing' "$isolated_src" &&
  python3 - "$isolated_src" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
for fn, parser in (("list_windows", "parse_window_listing"), ("list_apps", "parse_app_listing")):
    match = re.search(rf"pub async fn {fn}\([\s\S]*?\n    \}}", text)
    if not match or parser not in match.group(0):
        raise SystemExit(1)
raise SystemExit(0)
PY
  ok "the dispatch boundary re-parses the listing through its type" \
    "list_windows and list_apps go through parse_window_listing/parse_app_listing"
else
  ko "the dispatch boundary re-parses the listing through its type" \
    "a boundary that passes serde_json::Value through cannot notice a schema drift"
fi

# --- 7. Being macOS-local, these types are strict in both directions --------
#
# `ArtifactManifest` is shared cross-platform, so it cannot carry
# `deny_unknown_fields` on a decision made from the macOS side, and M3.d records
# that an *added* field therefore crosses its boundary silently. These two types
# are macOS-local, so that gap is closed here — and it stays closed only if the
# attribute stays on.

strict=1
python3 - "$substrate_src" <<'PY' || strict=0
import re, sys
text = open(sys.argv[1]).read()
for name in ("WindowInfo", "MacAppSummary"):
    match = re.search(rf"((?:#\[[^\n]*\]\n)+)pub struct {name} \{{", text)
    if not match or "deny_unknown_fields" not in match.group(1):
        raise SystemExit(1)
    if "Deserialize" not in match.group(1):
        raise SystemExit(1)
raise SystemExit(0)
PY
if ((strict == 1)); then
  ok "the macOS listing types reject an added field, not only a renamed one" \
    "WindowInfo and MacAppSummary both carry deny_unknown_fields"
else
  ko "the macOS listing types reject an added field, not only a renamed one" \
    "without deny_unknown_fields this boundary is no stricter than the capture one"
fi

# --- 8. No cross-platform listing schema was invented -----------------------
#
# The honest finding is that there is none to reuse: `windows` has no Linux
# implementation, and the two `list-apps` implementations describe different
# things. Naming the macOS shape is not the same as promoting it to a shared
# contract, and the difference is only visible if it is checked — a
# `WindowInfo` or `MacAppSummary` that appeared in `ah-domain-types` would be
# claiming a cross-platform contract that nothing on Linux produces.

listing_types="$(grep -rln 'struct WindowInfo\|struct MacAppSummary' "$repo_root/crates/ah-cli/src" "$domain_types_dir" 2>/dev/null || true)"
domain_leak="$(grep -rln 'struct WindowInfo\|struct MacAppSummary\|struct AppInfo' "$domain_types_dir" 2>/dev/null || true)"
if [[ "$listing_types" == "$substrate_src" && -z "$domain_leak" ]]; then
  ok "no cross-platform listing schema was invented for these two verbs" \
    "the macOS shapes live only in ${substrate_src#"$repo_root"/}; ah-domain-types has none"
else
  ko "no cross-platform listing schema was invented for these two verbs" \
    "definitions: ${listing_types:-none}; in ah-domain-types: ${domain_leak:-none}"
fi

# ---------------------------------------------------------------------------
# The live half
# ---------------------------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the executor account holds a long-lived Aqua session"
  "the fixture runs in the isolated session"
  "\`windows\` on the isolated route sees the fixture's window"
  "\`windows\` in the same SSH context is refused outright"
  "\`list-apps\` on the isolated route sees the fixture"
  "\`list-apps\` in an unprivileged SSH context sees nothing at all"
  "each listing is produced by a LaunchAgent in the executor's session"
  "the --app filter is applied inside the guest"
  "lsappinfo answers for privilege, not for the route"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

command -v python3 >/dev/null || live_skip "python3 is not on PATH (run inside the dev shell)"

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

stage_fixture || {
  ko "the fixture runs in the isolated session" \
    "staging failed; see ${work_dir#"$repo_root"/}/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "fixture unavailable"; done
  results
}

launch_fixture
fixture_pid="$(vm "pgrep -f '$fixture_app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the fixture runs in the isolated session" "pid $fixture_pid"
else
  ko "the fixture runs in the isolated session" "no fixture process"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no fixture"; done
  results
fi

isolated_env="AH_DESKTOP_SESSION_BACKEND=macos-isolated AH_MACOS_ISOLATED_MANIFEST=$manifest"

# Count the entries naming the fixture, and say how the payload was read.
#
# Prints `<verdict> <total> <matching>`, where verdict is `json` when the
# payload parsed as the verb's own listing shape and `nonjson` when it did not.
# The distinction is load-bearing for the SSH-context legs: `windows` fails
# there with an error on stderr and nothing on stdout, while `list-apps`
# *succeeds* and returns a well-formed but empty listing, and reporting both as
# "0 matching" would hide the difference this test exists to show.
count_named() { # file key
  python3 - "$1" "$2" <<'PY'
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
    assert isinstance(doc, list)
except Exception:
    print("nonjson 0 0")
    raise SystemExit(0)
key = sys.argv[2]
matching = sum(1 for e in doc if "Fixture" in str(e.get(key, "")))
print("json", len(doc), matching)
PY
}

# The provisioner pre-creates this directory when the image is built; at run
# time `IsolatedSession::dispatch` is the only code in the tree that creates it
# directory, so its reappearance after a removal is evidence the verb went
# through a LaunchAgent rather than reading where it was called.
dispatch_dir="/var/tmp/agent-harbor/isolated"
dispatch_evidence=""
dispatched_via_launchagent() { # verb-label command...
  local label="$1"
  shift
  vm "sudo rm -rf '$dispatch_dir'" >/dev/null 2>&1
  "$@"
  local present
  present="$(vm "[ -d '$dispatch_dir' ] && echo yes || echo no" 2>/dev/null | tr -d '\r\n')"
  dispatch_evidence+="$label=$present "
  [[ "$present" == "yes" ]]
}

# --- `windows` -------------------------------------------------------------

read_windows_isolated() {
  vm "sudo env $isolated_env $bundle_exec desktop windows --json" \
    >"$work_dir/windows-isolated.json" 2>"$work_dir/windows-isolated.err"
}
windows_dispatched=0
dispatched_via_launchagent windows read_windows_isolated && windows_dispatched=1
read -r win_iso_kind win_iso_total win_iso_match <<<"$(count_named "$work_dir/windows-isolated.json" app)"
if [[ "$win_iso_kind" == "json" ]] && ((win_iso_match > 0)); then
  ok "\`windows\` on the isolated route sees the fixture's window" \
    "$win_iso_match of $win_iso_total window(s) belong to $fixture_name"
else
  ko "\`windows\` on the isolated route sees the fixture's window" \
    "$win_iso_kind, $win_iso_total window(s), $win_iso_match matching; $(tr '\n' ' ' <"$work_dir/windows-isolated.err" | cut -c1-160)"
fi

# The privilege-matched control: same binary, same guest, same fixture, same
# `sudo`. Only the route differs, and `windows` walks `AXUIElement`, so the
# unrouted leg is refused rather than degraded.
vm "sudo $bundle_exec desktop windows --json" \
  >"$work_dir/windows-ssh.json" 2>"$work_dir/windows-ssh.err"
read -r win_ssh_kind win_ssh_total win_ssh_match <<<"$(count_named "$work_dir/windows-ssh.json" app)"
win_ssh_err="$(tr '\n' ' ' <"$work_dir/windows-ssh.err" | cut -c1-120)"
if ((win_ssh_match == 0)) && grep -q 'Accessibility permission is not granted' "$work_dir/windows-ssh.err"; then
  ok "\`windows\` in the same SSH context is refused outright" \
    "$win_ssh_kind, $win_ssh_total window(s); ${win_ssh_err:-no stderr}"
else
  ko "\`windows\` in the same SSH context is refused outright" \
    "$win_ssh_kind, $win_ssh_total window(s), $win_ssh_match matching; ${win_ssh_err:-no stderr}"
fi

# --- `list-apps` -----------------------------------------------------------

read_apps_isolated() {
  vm "sudo env $isolated_env $bundle_exec desktop list-apps --json" \
    >"$work_dir/list-apps-isolated.json" 2>"$work_dir/list-apps-isolated.err"
}
apps_dispatched=0
dispatched_via_launchagent list-apps read_apps_isolated && apps_dispatched=1
read -r app_iso_kind app_iso_total app_iso_match <<<"$(count_named "$work_dir/list-apps-isolated.json" name)"
if [[ "$app_iso_kind" == "json" ]] && ((app_iso_match > 0)); then
  ok "\`list-apps\` on the isolated route sees the fixture" \
    "$app_iso_match of $app_iso_total application(s) named $fixture_name"
else
  ko "\`list-apps\` on the isolated route sees the fixture" \
    "$app_iso_kind, $app_iso_total application(s), $app_iso_match matching; $(tr '\n' ' ' <"$work_dir/list-apps-isolated.err" | cut -c1-160)"
fi

# The control, unprivileged — see the header. No `sudo`: this is what an agent
# arriving over SSH actually is, and what it gets is `[]` with exit 0.
vm "$bundle_exec desktop list-apps --json" \
  >"$work_dir/list-apps-ssh.json" 2>"$work_dir/list-apps-ssh.err"
read -r app_ssh_kind app_ssh_total app_ssh_match <<<"$(count_named "$work_dir/list-apps-ssh.json" name)"
if [[ "$app_ssh_kind" == "json" ]] && ((app_ssh_total == 0)); then
  ok "\`list-apps\` in an unprivileged SSH context sees nothing at all" \
    "an empty listing and exit 0 — no error to notice, against $app_iso_total on the isolated route"
else
  ko "\`list-apps\` in an unprivileged SSH context sees nothing at all" \
    "$app_ssh_kind, $app_ssh_total application(s), $app_ssh_match matching — re-measure what the unrouted verb reports"
fi

# --- the dispatch itself ---------------------------------------------------

if ((windows_dispatched == 1 && apps_dispatched == 1)); then
  ok "each listing is produced by a LaunchAgent in the executor's session" \
    "$dispatch_dir was removed before each verb and recreated by it ($dispatch_evidence)"
else
  ko "each listing is produced by a LaunchAgent in the executor's session" \
    "IsolatedSession::dispatch never ran for one of them ($dispatch_evidence)"
fi

# --- the filter, applied where the windows are -----------------------------

vm "sudo env $isolated_env $bundle_exec desktop windows --app $fixture_name --json" \
  >"$work_dir/windows-filtered.json" 2>"$work_dir/windows-filtered.err"
read -r win_flt_kind win_flt_total win_flt_match <<<"$(count_named "$work_dir/windows-filtered.json" app)"
if [[ "$win_flt_kind" == "json" ]] &&
  ((win_flt_total > 0 && win_flt_total == win_flt_match)) &&
  ((win_flt_total <= win_iso_total)); then
  ok "the --app filter is applied inside the guest" \
    "$win_flt_total window(s), all $fixture_name, narrowed from $win_iso_total"
else
  ko "the --app filter is applied inside the guest" \
    "$win_flt_kind, $win_flt_total window(s), $win_flt_match matching (unfiltered: $win_iso_total)"
fi

# --- why the `list-apps` control is the unprivileged one --------------------
#
# The measurement that would otherwise be an unexplained asymmetry between the
# two verbs, and the one that keeps this file honest: as *root* over SSH,
# `lsappinfo` reads the same Launch Services database the console session uses,
# so the unrouted verb returns exactly what the routed one does. That is why
# check 7 uses the unprivileged leg — and pinning it here means a future image
# on which root's view stops coinciding fails this check rather than quietly
# turning check 7 into a weaker claim than it reads as.

vm "sudo $bundle_exec desktop list-apps --json" \
  >"$work_dir/list-apps-ssh-root.json" 2>"$work_dir/list-apps-ssh-root.err"
read -r app_root_kind app_root_total app_root_match <<<"$(count_named "$work_dir/list-apps-ssh-root.json" name)"
if [[ "$app_root_kind" == "json" ]] &&
  ((app_root_total == app_iso_total && app_root_match == app_iso_match)); then
  ok "lsappinfo answers for privilege, not for the route" \
    "root over SSH sees the same $app_root_total application(s) the isolated route does, so root-vs-root cannot be the control here"
else
  ko "lsappinfo answers for privilege, not for the route" \
    "root: $app_root_kind $app_root_total/$app_root_match; isolated: $app_iso_total/$app_iso_match — the coincidence this file documents no longer holds"
fi

results
