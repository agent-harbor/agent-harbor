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
# root. The last live check pins that coincidence down so the day it stops
# holding, this test says so instead of silently changing what it proves.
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
provider_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/provider.rs"
windows_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/windows.rs"
convenience_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/convenience.rs"
substrate_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_substrate.rs"
mcp_exec_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_exec.rs"
mcp_tools_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_tools.rs"
domain_types_dir="$repo_root/crates/ah-domain-types/src"

echo "=== M3.c: the window and application listings, on the isolated route ==="
echo ""
echo "--- the routing, asserted at the source ---"

# --- 1/2. Each verb's route dispatches rather than reading locally -----------
#
# Asserted per verb rather than once, because one could be routed while the
# other silently was not — which is exactly the state this task found them in.
#
# The route lives in `provider.rs`, the same module every other macOS verb is
# dispatched from. It started out inline in the two command files; it was moved
# here so the MCP tools could execute the *same* code path rather than a second
# implementation of it (check 4 below).

route_check() { # file fn-marker verb method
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

route_check "$provider_src" "pub async fn list_windows(" "windows" "list_windows"
route_check "$provider_src" "pub async fn list_apps(" "list-apps" "list_apps"

# --- 3. The dispatch is skipped when this process *is* the inner leg ---------
#
# Without the `running_inside()` guard the dispatched job would dispatch a job,
# and the dispatch would recurse until the 180 s timeout — reported as "the verb
# did not complete", which reads like a broken guest rather than a loop.

recursion_guarded=1
python3 - "$provider_src" <<'PY' || recursion_guarded=0
import re, sys
text = open(sys.argv[1]).read()
for fn in ("list_windows", "list_apps"):
    match = re.search(rf"pub async fn {fn}\([\s\S]*?\n\}}", text)
    if not match or "running_inside()" not in match.group(0):
        raise SystemExit(1)
raise SystemExit(0)
PY
if ((recursion_guarded == 1)); then
  ok "the in-session leg never dispatches again" \
    "both routes guard on !isolated.running_inside()"
else
  ko "the in-session leg never dispatches again" \
    "a missing running_inside() guard makes the dispatched job dispatch a job"
fi

# --- 4. The CLI verb and the MCP tool are the *same* code path --------------
#
# The invariant `e2e_macos_isolated_session_cli_and_mcp_contract_match` measures
# for the tree, asserted here for these two. Two entry points that each read
# Launch Services or walk `AXUIElement` themselves would agree on the day they
# were written and drift silently afterwards; the live half below can only
# notice a drift that has already happened, and only on a guest. This notices
# the shape that permits it.

entry_points_share=1
python3 - "$windows_src" "$convenience_src" "$mcp_exec_src" <<'PY' || entry_points_share=0
import sys
windows_cli, list_apps_cli, mcp_exec = (open(p).read() for p in sys.argv[1:4])
required = (
    ("windows.rs", windows_cli, "provider::list_windows("),
    ("convenience.rs", list_apps_cli, "provider::list_apps("),
    ("mcp_exec.rs windows", mcp_exec, "provider::list_windows("),
    ("mcp_exec.rs list-apps", mcp_exec, "provider::list_apps("),
)
missing = [label for label, text, call in required if call not in text]
if missing:
    print(", ".join(missing))
    raise SystemExit(1)
raise SystemExit(0)
PY
if ((entry_points_share == 1)); then
  ok "the CLI verb and the MCP tool go through the same provider call" \
    "windows.rs, convenience.rs and mcp_exec.rs all call provider::list_windows/list_apps"
else
  ko "the CLI verb and the MCP tool go through the same provider call" \
    "an entry point with its own implementation agrees only until one of them changes"
fi

# --- 5. Both verbs are reachable through the MCP server ---------------------
#
# M3.c's MCP deliverable was scoped to the tree read, and these two were left
# out: `desktop_list_apps` was declared but fell to `mcp_exec.rs`'s refusal arm,
# and there was no `desktop_windows` tool at all. Declared-but-unexecuted and
# executed-but-undeclared are both invisible to a client, so both halves are
# checked.

# The exit status is kept alongside the output, the same way checks 3 and 4
# above keep theirs. This check's *pass* condition is empty output, so a python3
# that dies before it prints — a source file that has been moved away, an
# IndexError introduced by a later edit — would otherwise be indistinguishable
# from "found no problems" and reported as a pass. `mcp_read` separates "the
# check ran and found nothing" from "the check could not run".
mcp_read=1
mcp_problems="$(
  python3 - "$mcp_tools_src" "$mcp_exec_src" <<'PY'
import re, sys
tools, exec_src = (open(p).read() for p in sys.argv[1:3])
problems = []

# Declared in tools/list.
if '"desktop_windows".into()' not in tools:
    problems.append("desktop_windows is not declared")
if '"desktop_list_apps".into()' not in tools:
    problems.append("desktop_list_apps is not declared")

# Mapped to a request, with every filter the CLI verb takes.
mapping = re.search(r'if tool_name == "desktop_windows"[\s\S]*?\n    \}', tools)
if not mapping:
    problems.append("desktop_windows has no request mapping")
else:
    for field in ("app", "focused", "workspace"):
        if f'input["{field}"]' not in mapping.group(0):
            problems.append(f"desktop_windows drops --{field}")

# Executed rather than named. `ListApps` must have an arm of its own: without
# one it falls to the refusal arm, which answers honestly and runs nothing.
if not re.search(r"DesktopRequest::ListApps =>", exec_src):
    problems.append("desktop_list_apps is not executed")
if not re.search(r"DesktopToolRequest::Windows\(\w+\) =>", exec_src):
    problems.append("desktop_windows is not executed")

print("; ".join(problems))
PY
)" || mcp_read=0
if ((mcp_read == 0)); then
  ko "both listings are reachable through the MCP server, with their filters" \
    "the check could not run: python3 exited non-zero reading ${mcp_tools_src#"$repo_root"/} and ${mcp_exec_src#"$repo_root"/} — a check that never ran has not found the wiring intact"
elif [[ -z "$mcp_problems" ]]; then
  ok "both listings are reachable through the MCP server, with their filters" \
    "desktop_list_apps and desktop_windows are declared, mapped and executed"
else
  ko "both listings are reachable through the MCP server, with their filters" \
    "$mcp_problems — a tool that is declared but not executed answers with a description of itself"
fi

# --- 6. The refusal arm still fails closed ----------------------------------
#
# Wiring two verbs into `mcp_exec.rs` is exactly the edit that tempts somebody
# to make the catch-all that names the rest answer `Ok(json!({}))` instead. That
# would turn every still-unimplemented verb into a well-formed empty success —
# the M0.d failure shape again, and the reason the arm is written as it is.
#
# This reads the arm rather than the file. Two earlier spellings of the check
# were near-vacuous: a bare `grep -q 'anyhow::bail!'` is satisfied by any of the
# unrelated `bail!`s elsewhere in `mcp_exec.rs`, and a `grep` for the literal
# `other => Ok(` misses the semantically identical `other => { …; Ok(…) }`. So
# the arm's extent is found by bracket-matching from `other =>` to the comma or
# closing brace that ends it, string literals are blanked so a `bail!` message
# mentioning `Ok(` cannot trip it, and what is left must bail and must not
# construct an `Ok`. Note this is a *source shape* check; the behaviour itself
# is held by `mcp_exec.rs`'s `unimplemented_variants_still_fail_closed`, which
# asserts on the error an unexecuted verb actually returns.

refusal_read=1
refusal_problems="$(
  python3 - "$mcp_exec_src" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
problems = []

fn = re.search(r"async fn execute_routed\(", text)
if not fn:
    print("execute_routed is gone")
    raise SystemExit(0)

arm = re.compile(r"\n\s*other\s*=>").search(text, fn.end())
if not arm:
    problems.append("the match has no catch-all arm left to fail closed")
else:
    # Walk forward from `=>` until the arm ends: a top-level comma, or the
    # closing brace of the match itself.
    depth, i, body = 0, arm.end(), []
    while i < len(text):
        c = text[i]
        if c in "([{":
            depth += 1
        elif c in ")]}":
            if depth == 0:
                break
            depth -= 1
        elif c == "," and depth == 0:
            break
        body.append(c)
        i += 1
    # `re.S`: the bail message is a Rust line-continued literal, so the escape
    # this has to step over is a backslash followed by a newline.
    body = re.sub(r'"(?:[^"\\]|\\.)*"', '""', "".join(body), flags=re.S)
    if "bail!" not in body:
        problems.append("the catch-all arm no longer bails")
    if re.search(r"\bOk\s*\(", body):
        problems.append("the catch-all arm can answer Ok(...)")

print("; ".join(problems))
PY
)" || refusal_read=0
if ((refusal_read == 0)); then
  ko "the unimplemented-verb arm still refuses rather than answering emptily" \
    "the check could not run: python3 exited non-zero reading ${mcp_exec_src#"$repo_root"/} — the bracket walk found no arm to judge, which is not the same as judging it sound"
elif [[ -z "$refusal_problems" ]]; then
  ok "the unimplemented-verb arm still refuses rather than answering emptily" \
    "the catch-all in ${mcp_exec_src#"$repo_root"/}'s execute_routed bails and constructs no Ok"
else
  ko "the unimplemented-verb arm still refuses rather than answering emptily" \
    "$refusal_problems — an Ok() there makes every unimplemented verb a silently successful no-op"
fi

# --- 7. Both dispatched argvs spell out --json ------------------------------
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

# --- 8. The filters travel with the dispatch --------------------------------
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

# --- 9. The boundary re-parses through a type, not opaque JSON --------------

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

# --- 10. Being macOS-local, these types are strict in both directions --------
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

# --- 11. No cross-platform listing schema was invented -----------------------
#
# The honest finding is that there is none to reuse: `windows` has no Linux
# implementation, and the two `list-apps` implementations describe different
# things. Naming the macOS shape is not the same as promoting it to a shared
# contract, and the difference is only visible if it is checked — a
# `WindowInfo` or `MacAppSummary` that appeared in `ah-domain-types` would be
# claiming a cross-platform contract that nothing on Linux produces. The same
# goes for a `DesktopRequest::Windows` variant: `desktop_windows` reaches the
# MCP server through a macOS-local request in `mcp_tools.rs`, precisely so the
# shared vocabulary does not grow a platform-specific arm.

listing_types="$(grep -rln 'struct WindowInfo\|struct MacAppSummary' "$repo_root/crates/ah-cli/src" "$domain_types_dir" 2>/dev/null || true)"
domain_leak="$(grep -rln 'struct WindowInfo\|struct MacAppSummary\|struct AppInfo' "$domain_types_dir" 2>/dev/null || true)"
request_leak="$(grep -rn 'Windows *[{,]' "$domain_types_dir/desktop_requests.rs" 2>/dev/null || true)"
if [[ "$listing_types" == "$substrate_src" && -z "$domain_leak" && -z "$request_leak" ]]; then
  ok "no cross-platform listing schema was invented for these two verbs" \
    "the macOS shapes live only in ${substrate_src#"$repo_root"/}; ah-domain-types has neither a listing type nor a Windows request"
else
  ko "no cross-platform listing schema was invented for these two verbs" \
    "definitions: ${listing_types:-none}; in ah-domain-types: ${domain_leak:-none}; request variant: ${request_leak:-none}"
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
  "the MCP server runs \`desktop_list_apps\` instead of describing it"
  "the CLI and MCP application listings are identical"
  "the MCP server runs \`desktop_windows\` instead of describing it"
  "the CLI and MCP window listings are identical"
  "the MCP comparison detects a one-entry difference"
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

# --- the same two listings, through the MCP server -------------------------
#
# `e2e_macos_isolated_session_cli_and_mcp_contract_match` measures this for the
# tree; these are the other two verbs the MCP server now executes. The source
# half above asserts that both entry points call the same `provider` function,
# which is what makes agreement structural rather than lucky; this measures the
# payloads a client actually receives.
#
# Each MCP read is *bracketed* by two CLI reads — CLI, then MCP, then CLI —
# and the comparison is believed only when the bracketing pair is byte-identical.
# Applications launch and windows move in a live session, so this equality is
# only ever true of a moment, and the measurement has to show that the moment
# held. Settling a pair of CLI reads *before* the MCP read does not show it: the
# MCP read lands in a later interval that nothing re-checked, so a single
# application launched in that interval is reported as a disagreement between
# the entry points when it is nothing of the kind. A bracket closes exactly that
# interval.
#
# The bracket is only ever allowed to make this stricter: it compares CLI reads
# against each other and never against the MCP payload, so a genuinely divergent
# payload still fails. A bracket that disagrees is retried as a whole triple,
# the retries are bounded, and exhausting them is a *failure* with the two
# disagreeing reads left on disk — never a pass.

mcp_call() { # tool arguments-json outfile
  local tool="$1" arguments="$2" out="$3"
  local request="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$tool\",\"arguments\":$arguments}}"
  vm "printf '%s\n' '$request' | sudo env $isolated_env $bundle_exec desktop mcp-server --stdio" \
    >"$out.envelope.json" 2>"$out.err"
  python3 - "$out.envelope.json" "$out" <<'PY'
import json, sys
envelope = json.load(open(sys.argv[1]))
if "error" in envelope:
    raise SystemExit(f"JSON-RPC error: {envelope['error']}")
payload = json.loads(envelope["result"]["content"][0]["text"])
json.dump(payload, open(sys.argv[2], "w"), indent=2, sort_keys=True)
PY
}

# A describe-only server answers `tools/call` by echoing the parsed request,
# which is JSON and survives the parse above. So the shape is asserted by name:
# a listing is an array, an echo is an object with a `command`.
is_listing() { # file
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
raise SystemExit(0 if isinstance(doc, list) else 1)
' "$1" 2>/dev/null
}

# One CLI read, canonicalized. An unparseable read is not written, so the
# caller's retry absorbs it rather than the run failing on a transient.
cli_read() { # outfile command...
  local out="$1"
  shift
  "$@" >"$out.raw.json" 2>"$out.err"
  python3 -c '
import json, sys
json.dump(json.load(open(sys.argv[1])), open(sys.argv[2], "w"), indent=2, sort_keys=True)
' "$out.raw.json" "$out" 2>/dev/null
}

# CLI → MCP → CLI, retried until the bracketing CLI reads agree.
#
#   0  bracketed: <prefix>-cli.json and <prefix>-mcp.json describe one moment
#   1  the listing never held still across an MCP read
#   2  the MCP server did not answer with a listing at all
#
# Exit 2 is returned immediately rather than retried: it is a failure of the
# server, not a moving desktop, and retrying it would only bury the evidence.
bracket_cli_mcp() { # prefix tool arguments-json cli-command...
  local prefix="$1" tool="$2" arguments="$3"
  shift 3
  local before="$prefix-cli-before.json" after="$prefix-cli-after.json"
  for _ in $(seq 1 12); do
    if ! cli_read "$before" "$@"; then
      sleep 3
      continue
    fi
    if ! mcp_call "$tool" "$arguments" "$prefix-mcp.json" 2>"$prefix-mcp.parse.err" ||
      ! is_listing "$prefix-mcp.json"; then
      return 2
    fi
    if ! cli_read "$after" "$@"; then
      sleep 3
      continue
    fi
    if cmp -s "$before" "$after"; then
      cp "$before" "$prefix-cli.json"
      return 0
    fi
    # The desktop moved while the MCP read was being taken; this triple
    # measured two different desktops, not two entry points.
    sleep 3
  done
  return 1
}

# --- `list-apps` through both entry points ---------------------------------

cli_apps_json() { vm "sudo env $isolated_env $bundle_exec desktop list-apps --json"; }
bracket_cli_mcp "$work_dir/apps" desktop_list_apps '{}' cli_apps_json
apps_bracket=$?

case "$apps_bracket" in
0)
  ok "the MCP server runs \`desktop_list_apps\` instead of describing it" \
    "tools/call returned a listing, not an echo of the request"
  if cmp -s "$work_dir/apps-cli.json" "$work_dir/apps-mcp.json"; then
    ok "the CLI and MCP application listings are identical" \
      "$(wc -c <"$work_dir/apps-mcp.json" | tr -d ' ') bytes, byte for byte, bracketed by two agreeing CLI reads"
  else
    ko "the CLI and MCP application listings are identical" \
      "$(diff "$work_dir/apps-cli.json" "$work_dir/apps-mcp.json" | head -6 | tr '\n' ' ')"
  fi
  ;;
2)
  ko "the MCP server runs \`desktop_list_apps\` instead of describing it" \
    "$(head -c 200 "$work_dir/apps-mcp.json" 2>/dev/null); $(tr '\n' ' ' <"$work_dir/apps-mcp.parse.err" 2>/dev/null | cut -c1-160)"
  skipped "the CLI and MCP application listings are identical" "no comparable pair"
  ;;
*)
  ko "the MCP server runs \`desktop_list_apps\` instead of describing it" \
    "the application list changed across the MCP read on every attempt; see ${work_dir#"$repo_root"/}/apps-cli-before.json and apps-cli-after.json"
  skipped "the CLI and MCP application listings are identical" "no comparable pair"
  ;;
esac

# --- `windows` through both entry points -----------------------------------
#
# Filtered to the fixture on *both* sides. Unfiltered would work too, but the
# filter is the point for this verb: `desktop_windows` is the tool that had to
# carry `--app`, `--focused` and `--workspace` across the MCP boundary, and a
# comparison of two unfiltered listings would pass just as well with the filter
# quietly dropped on one side.

cli_windows_json() {
  vm "sudo env $isolated_env $bundle_exec desktop windows --app $fixture_name --json"
}
bracket_cli_mcp "$work_dir/windows" desktop_windows "{\"app\":\"$fixture_name\"}" cli_windows_json
windows_bracket=$?

case "$windows_bracket" in
0)
  ok "the MCP server runs \`desktop_windows\` instead of describing it" \
    "tools/call returned a listing, not an echo of the request"
  if cmp -s "$work_dir/windows-cli.json" "$work_dir/windows-mcp.json"; then
    ok "the CLI and MCP window listings are identical" \
      "$(wc -c <"$work_dir/windows-mcp.json" | tr -d ' ') bytes, byte for byte, both filtered to $fixture_name, bracketed by two agreeing CLI reads"
  else
    ko "the CLI and MCP window listings are identical" \
      "$(diff "$work_dir/windows-cli.json" "$work_dir/windows-mcp.json" | head -6 | tr '\n' ' ')"
  fi
  ;;
2)
  ko "the MCP server runs \`desktop_windows\` instead of describing it" \
    "$(head -c 200 "$work_dir/windows-mcp.json" 2>/dev/null); $(tr '\n' ' ' <"$work_dir/windows-mcp.parse.err" 2>/dev/null | cut -c1-160)"
  skipped "the CLI and MCP window listings are identical" "no comparable pair"
  ;;
*)
  ko "the MCP server runs \`desktop_windows\` instead of describing it" \
    "the window list changed across the MCP read on every attempt; see ${work_dir#"$repo_root"/}/windows-cli-before.json and windows-cli-after.json"
  skipped "the CLI and MCP window listings are identical" "no comparable pair"
  ;;
esac

# The control for both comparisons. Two identical listings prove nothing unless
# the comparison can report a difference — and for a *listing* the cheap
# mistake is a comparison that only looks at length. Perturb one entry's name
# and require the same `cmp` to notice.

#
# The perturbation's own exit status is checked before its output is compared:
# `cmp` against a file that was never written reports a difference, which is the
# verdict this check reads as a pass, so a perturbation that failed to run would
# certify the comparison it never exercised.
perturbed=1
if [[ -s "$work_dir/apps-mcp.json" && -s "$work_dir/apps-cli.json" ]] &&
  is_listing "$work_dir/apps-mcp.json"; then
  python3 - "$work_dir/apps-cli.json" "$work_dir/apps-perturbed.json" <<'PY' || perturbed=0
import json, sys
doc = json.load(open(sys.argv[1]))
if not doc:
    raise SystemExit("the bracketed listing is empty, so there is no entry to perturb")
doc[0]["name"] = str(doc[0].get("name", "")) + "-perturbed"
json.dump(doc, open(sys.argv[2], "w"), indent=2, sort_keys=True)
PY
  if ((perturbed == 0)); then
    ko "the MCP comparison detects a one-entry difference" \
      "the perturbation itself could not be written, so the comparison was never exercised"
  elif cmp -s "$work_dir/apps-perturbed.json" "$work_dir/apps-mcp.json"; then
    ko "the MCP comparison detects a one-entry difference" \
      "a perturbed listing still compared equal, so the comparison proves nothing"
  else
    ok "the MCP comparison detects a one-entry difference" \
      "one renamed application is enough to make the comparison fail"
  fi
else
  skipped "the MCP comparison detects a one-entry difference" "no MCP listing to perturb"
fi

# --- why the `list-apps` control is the unprivileged one --------------------
#
# The measurement that would otherwise be an unexplained asymmetry between the
# two verbs, and the one that keeps this file honest: as *root* over SSH,
# `lsappinfo` reads the same Launch Services database the console session uses,
# so the unrouted verb returns exactly what the routed one does. That is why
# the `list-apps` control is the unprivileged leg — and pinning it here means a
# future image on which root's view stops coinciding fails this check rather
# than quietly turning that control into a weaker claim than it reads as.
#
# Bracketed, for the same reason the MCP comparisons above are. The isolated
# count this used to be compared against was taken much earlier in the run, and
# a live desktop launches and quits applications in between: the check flaked
# once at root 26 against an isolated 22 read minutes before, and passed at
# 26/26 on the retry. So the triple is isolated → root → isolated, and the
# comparison is believed only when the two isolated reads agree; they close
# exactly the interval the root read lands in. Settling a pair *before* the root
# read would not close it. Retries are bounded and exhausting them is a `ko`
# with both disagreeing reads left on disk, never a pass.

# `count_named`'s own exit status is kept, not just its output: it is a python3
# heredoc, and a python3 that dies before printing leaves an empty substitution
# whose fields read as 0 — which would compare equal to another 0 and certify a
# comparison that never ran.
counted() { # file key -> "<kind> <total> <matching>"
  local out
  if out="$(count_named "$1" "$2")" && [[ -n "$out" ]]; then
    printf '%s\n' "$out"
  else
    printf 'unreadable 0 0\n'
  fi
}

root_bracket=1
app_root_kind=unreadable app_root_total=0 app_root_match=0
iso_before_total=0 iso_before_match=0 iso_after_total=0 iso_after_match=0
for _ in $(seq 1 12); do
  vm "sudo env $isolated_env $bundle_exec desktop list-apps --json" \
    >"$work_dir/list-apps-bracket-before.json" 2>"$work_dir/list-apps-bracket-before.err"
  read -r iso_before_kind iso_before_total iso_before_match \
    <<<"$(counted "$work_dir/list-apps-bracket-before.json" name)"

  vm "sudo $bundle_exec desktop list-apps --json" \
    >"$work_dir/list-apps-ssh-root.json" 2>"$work_dir/list-apps-ssh-root.err"
  read -r app_root_kind app_root_total app_root_match \
    <<<"$(counted "$work_dir/list-apps-ssh-root.json" name)"

  vm "sudo env $isolated_env $bundle_exec desktop list-apps --json" \
    >"$work_dir/list-apps-bracket-after.json" 2>"$work_dir/list-apps-bracket-after.err"
  read -r iso_after_kind iso_after_total iso_after_match \
    <<<"$(counted "$work_dir/list-apps-bracket-after.json" name)"

  if [[ "$iso_before_kind" == "json" && "$iso_after_kind" == "json" ]] &&
    ((iso_before_total == iso_after_total && iso_before_match == iso_after_match)); then
    root_bracket=0
    break
  fi
  sleep 3
done

if ((root_bracket != 0)); then
  ko "lsappinfo answers for privilege, not for the route" \
    "the isolated application list never held still across a root read; last bracket ${iso_before_kind} $iso_before_total/$iso_before_match then ${iso_after_kind} $iso_after_total/$iso_after_match — see ${work_dir#"$repo_root"/}/list-apps-bracket-before.json and list-apps-bracket-after.json"
elif [[ "$app_root_kind" == "json" ]] &&
  ((app_root_total == iso_before_total && app_root_match == iso_before_match)); then
  ok "lsappinfo answers for privilege, not for the route" \
    "root over SSH sees the same $app_root_total application(s) the isolated route does, bracketed by two agreeing isolated reads, so root-vs-root cannot be the control here"
else
  ko "lsappinfo answers for privilege, not for the route" \
    "root: $app_root_kind $app_root_total/$app_root_match; isolated (bracketed): $iso_before_total/$iso_before_match — the coincidence this file documents no longer holds"
fi

results
