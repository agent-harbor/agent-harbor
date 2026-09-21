#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.c — the RustDesk click roundtrip against the managed macOS executor, and
# the packaging blocker that stops it.
#
# The state of this test
# ----------------------
# The roundtrip the milestone describes — connect through the RustDesk web
# client, click a known button, assert the state change is visible through the
# isolated-session automation endpoint while the control session is unchanged —
# cannot be run on macOS today, and the reason is exact rather than vague:
#
#   * `pkgs.rustdesk` in the pinned nixpkgs (rev 549bd84, rustdesk 1.4.6)
#     declares `meta.badPlatforms = [ "x86_64-darwin" "aarch64-darwin"
#     mips-n32 ]`. The attribute exists on `aarch64-darwin`, but nixpkgs
#     refuses to build it there without `allowUnsupportedSystem`.
#   * `nix/package-sets/computer-use.nix` therefore confines `rustdesk` and
#     `rustdesk-server` to `lib.optionals isLinux`, so the *Darwin* computer-use
#     runtime set contains neither, and the managed executor image — which is
#     built from the pinned base plus that set — ships no RustDesk binary and no
#     `/Applications/RustDesk.app`.
# That is the whole of the remaining blocker, and it is now *only* packaging.
# Two clauses that used to sit alongside it have been closed and are asserted
# here in the positive direction, so they cannot silently regress:
#
#   * `crates/ah-cli/src/use_cmd/desktop/rustdesk_provider.rs` is no longer a
#     state-tracking stub. It spawns a real host process, captures the real
#     child PID, fails the start when that child dies during its settle window,
#     and terminates *and reaps* the child on stop. The old stub transitioned
#     straight to `Connected` with a placeholder PID of `0`; nothing in the file
#     may do that again.
#   * there *is* a public remote-view verb. `ah desktop session remote-view
#     start|stop|status` exposes it, keyed by the desktop `sessionId` —
#     deliberately not the globally reachable `ah desktop remote-view` that
#     `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
#     #2/#3 retired, and that
#     `crates/ah-cli/tests/login_request_m6.rs::verify_no_global_remote_view_state_remains`
#     forbids from returning.
#
# So this is a **blocked** result, not a failing one, and what blocks it is now
# only the packaging pair. What it would take to unblock it, in order: a
# Darwin-buildable `rustdesk` (upstream's own macOS build is a signed .dmg with
# a system extension, which is why nixpkgs marks it bad rather than merely
# untested); adding it to the Darwin half of the package set; and installing it
# into the managed image as an `/Applications` bundle with
# `kTCCServiceScreenCapture` and `kTCCServiceAccessibility` granted to *its*
# identity too.
#
# Why it is still a test and not a comment
# ----------------------------------------
# Every clause above is asserted against the source, so the whole thing runs on
# Linux CI as well as macOS. The day RustDesk becomes buildable on Darwin, or
# the package set stops confining it, this test **fails** and the milestone gets
# re-measured — rather than staying "blocked" by inertia because nobody re-read
# a comment. The two closed clauses fail in the other direction: if the provider
# regresses to a stub, or the session-scoped verb disappears, that is a
# regression and this test says so. The live half then confirms the consequence
# inside a real image.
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

echo "=== M3.c: RustDesk click roundtrip (blocked, and here is exactly why) ==="
echo ""
echo "--- the blocker, asserted at the source ---"

# --- 1. The Darwin runtime set contains no rustdesk --------------------------
#
# Computed by blanking out every `optionals isLinux [...]` block and looking at
# what is left, which is precisely the set a Darwin evaluation produces.

if [[ -f "$package_set" ]]; then
  darwin_rustdesk="$(
    python3 - "$package_set" <<'PY'
import sys
text = open(sys.argv[1]).read()
depth, out, i = 0, [], 0
marker = "optionals isLinux ["
while True:
    j = text.find(marker, i)
    if j < 0:
        out.append(text[i:])
        break
    out.append(text[i:j])
    k = j + len(marker)
    depth = 1
    while k < len(text) and depth:
        if text[k] == '[':
            depth += 1
        elif text[k] == ']':
            depth -= 1
        k += 1
    i = k
outside = "".join(out)
print("absent" if "rustdesk" not in outside else "present")
PY
  )"
  if [[ "$darwin_rustdesk" == "absent" ]]; then
    ok "the Darwin computer-use runtime set contains no rustdesk" \
      "confined to optionals isLinux in ${package_set#"$repo_root"/}"
  else
    ko "the Darwin computer-use runtime set contains no rustdesk" \
      "rustdesk now evaluates on Darwin — re-measure this roundtrip"
  fi
else
  ko "the Darwin computer-use runtime set contains no rustdesk" \
    "no ${package_set#"$repo_root"/}"
fi

# --- 2. The reason is recorded next to the confinement -----------------------
#
# A bare `optionals isLinux` says nothing about *why*. The reason has to travel
# with the code, because that is what a future reader needs in order to know
# whether the situation has changed.

if grep -qi 'badPlatforms' "$package_set"; then
  ok "the confinement records nixpkgs' badPlatforms as its reason" \
    "$(grep -i -m1 'badPlatforms' "$package_set" | sed 's/^ *//' | cut -c1-90)"
else
  ko "the confinement records nixpkgs' badPlatforms as its reason" \
    "no badPlatforms note in ${package_set#"$repo_root"/}"
fi

# --- 3. The remote-view provider manages a real host process -----------------
#
# This clause used to be part of the blocker and has been closed. It is asserted
# in the positive direction now: the provider must spawn a real child, gate the
# start on that child surviving, and reap it on stop. The placeholder shape the
# old stub used (`host_pid = Some(0)` with nothing launched) must not reappear —
# a provider that reports `Connected` having launched nothing is exactly the
# defect this clause described.

provider_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/rustdesk_provider.rs"
provider_real=0
provider_why=""
if [[ ! -f "$provider_src" ]]; then
  provider_why="missing ${provider_src#"$repo_root"/}"
elif grep -q 'host_pid = Some(0)' "$provider_src"; then
  provider_why="the placeholder PID is back — the provider reports Connected without a host process"
elif ! grep -q 'cmd.spawn()' "$provider_src"; then
  provider_why="no process spawn — the provider is state-tracking again"
elif ! grep -q 'fn terminate_child' "$provider_src"; then
  provider_why="no terminate/reap path — a stopped host would linger"
else
  provider_real=1
fi
if ((provider_real)); then
  ok "the RustDesk remote-view provider manages a real host process" \
    "spawns a child, gates the start on it surviving, reaps it on stop"
else
  ko "the RustDesk remote-view provider manages a real host process" \
    "$provider_why"
fi

# --- 4. The remote-view verb exists, and is session-scoped -------------------
#
# Also formerly part of the blocker: the provider-neutral contract had two
# implementations and no public entry point, so even a working RustDesk had
# nothing to be pointed at. The verb exists now — and it must be the
# session-scoped shape, not the global one that Interactive-Login-Requests
# retired. Both halves are asserted: the verb is present, *and* every verb it
# offers takes an owner key.
#
# The second half is asserted as a **property, not a name**. The guarantee is
# that no invocation can reach a surface without saying whose it is; a grep for
# the retired struct spellings would forbid only one way of breaking that, and
# `crates/ah-cli/tests/login_request_m6.rs` already forbids those identifiers
# tree-wide, so nothing is lost by not re-grepping them here.

verb_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/session_remote_view.rs"
verb_ok=0
verb_why=""

# Read the args struct named by each `RemoteViewCommands` variant, then require
# each to declare the `--session` field. Finding no verbs at all is a failure,
# not a vacuous pass — hence the count check below.
verb_structs="$(awk '
  /enum RemoteViewCommands/ { inside = 1; next }
  inside && /^}/            { inside = 0 }
  inside && match($0, /\([A-Za-z_][A-Za-z0-9_]*\)/) {
    print substr($0, RSTART + 1, RLENGTH - 2)
  }
' "$verb_src" 2>/dev/null)"
verb_scan_status=$?
verb_count=0
unowned_verbs=""
if ((verb_scan_status == 0)) && [[ -n "$verb_structs" ]]; then
  while read -r verb_struct; do
    [[ -z "$verb_struct" ]] && continue
    verb_count=$((verb_count + 1))
    if ! awk -v want="$verb_struct" '
      index($0, "pub struct " want " {") == 1 { inside = 1; next }
      inside && index($0, "}") == 1 { inside = 0 }
      inside && $1 == "pub" && $2 == "session:" { found = 1 }
      END { if (found) exit 0; exit 1 }
    ' "$verb_src"; then
      unowned_verbs="${unowned_verbs:+$unowned_verbs, }$verb_struct"
    fi
  done <<<"$verb_structs"
fi

if [[ ! -f "$verb_src" ]]; then
  verb_why="missing ${verb_src#"$repo_root"/} — no public remote-view entry point"
elif ! grep -q 'RemoteViewCommands' "$verb_src"; then
  verb_why="no remote-view subcommand in ${verb_src#"$repo_root"/}"
elif ! grep -q 'RemoteView(super::session_remote_view::RemoteViewArgs)' \
  "$repo_root/crates/ah-cli/src/use_cmd/desktop/session.rs"; then
  verb_why="the verb is not wired under \`ah desktop session\`, so it is not session-scoped"
elif ((verb_count < 3)); then
  verb_why="only $verb_count remote-view verb(s) could be read out of ${verb_src#"$repo_root"/} (expected start/stop/status) — the owner-key check would pass vacuously"
elif [[ -n "$unowned_verbs" ]]; then
  verb_why="remote-view verb(s) reachable without naming a session: $unowned_verbs — an unowned surface is the retired global shape"
else
  verb_ok=1
fi
if ((verb_ok)); then
  ok "a session-scoped remote-view verb reaches the provider" \
    "$verb_count verbs, each taking --session; keyed by sessionId"
else
  ko "a session-scoped remote-view verb reaches the provider" "$verb_why"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the consequence, inside the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the managed image ships no RustDesk"
  "the roundtrip itself"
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

present="$(vm 'command -v rustdesk >/dev/null 2>&1 && echo bin || echo no-bin;
               ls -d /Applications/RustDesk.app >/dev/null 2>&1 && echo app || echo no-app;
               ls -d /opt/homebrew/Caskroom/rustdesk >/dev/null 2>&1 && echo cask || echo no-cask' 2>/dev/null | tr '\n' ' ')"
if [[ "$present" == "no-bin no-app no-cask "* ]]; then
  ok "the managed image ships no RustDesk" "no binary, no app bundle, no cask"
else
  ko "the managed image ships no RustDesk" \
    "something named rustdesk is present ($present) — re-measure this roundtrip"
fi

# The roundtrip is skipped, with the reason stated in full rather than as
# "unsupported". Everything the skip claims was asserted above.
skipped "the roundtrip itself" \
  "no Darwin rustdesk (nixpkgs badPlatforms on aarch64-darwin, rustdesk 1.4.6); the provider and the session-scoped verb are no longer blockers"

results
