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

# --- and the MCP half of the same property ----------------------------------
#
# M2.e's deliverable names "the public CLI *and MCP* surfaces", so the owner key
# has to hold on both. An MCP tool that let a client omit `session` would
# reinstate the ambient surface through the other door, and neither the awk scan
# above nor `crates/ah-cli/tests/login_request_m6.rs` would see it: one reads the
# clap args, the other forbids three identifiers.
#
# The scan below reads the MCP sources' CODE, not their prose. The `code_check`
# helper in
# tests/computer-use/e2e_macos_managed_substrate_reports_pregranted_permissions.sh
# documents at length why that distinction is load-bearing — under-stripping is
# the direction that manufactures a pass, because the text a needle looks for is
# exactly what a commented-out line still contains — and it lists four
# under-strips found by people deliberately attacking it, calling a fifth likely.
# It speaks shell and YAML, so Rust gets the same discipline here rather than the
# same code: comments go through a state machine that also tracks string and
# raw-string literals and nested block comments; anything it cannot parse fails
# closed; and everything from `#[cfg(test)]` on is discarded, so a fixture tool
# built inside a test module cannot satisfy the anti-vacuity guard for a tool no
# client can ever see.
#
# The anti-vacuity guard is the same shape as the one above it and is checked
# first, for the same reason: "every remote-view MCP tool requires a session" is
# trivially true of no remote-view tools at all.
#
# The scanner prints nothing and exits 0 when the property holds. Every other
# outcome — a violation, an unparsable file, a missing file, a crashing
# python3 — exits non-zero with its reason. The STATUS is what is checked here;
# testing the output for emptiness would read a crash as "no problems found".
mcp_tools_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_tools.rs"
mcp_exec_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/mcp_exec.rs"
mcp_report="$(
  python3 - "$mcp_tools_src" "$mcp_exec_src" 2>&1 <<'RUSTSCAN'
import re, sys


class Unparsable(Exception):
    """The Rust reader lost track of where it is — fail closed, never guess."""


def read_rust(path):
    """Return (code, masked): the file with comments blanked, and the same
    string with string-literal interiors blanked as well.

    Offsets are preserved in both, so `masked` can be brace-matched (a `{`
    inside a description cannot unbalance it) while `code` still carries the
    literals the needles are looking for.

    Under-stripping is the dangerous direction: every needle below is also the
    text a commented-out line still contains, so keeping a comment manufactures
    a pass. Over-stripping can only cost a FAIL on a file that was fine.
    """
    try:
        with open(path, encoding="utf-8") as handle:
            src = handle.read()
    except OSError as exc:
        raise Unparsable("cannot read %s: %s" % (path, exc))

    # Character literals are not tracked, because `'` is also a lifetime and
    # treating it as a quote would desync on `&'static str`. The only char
    # literal that could desync the string machine is one containing a quote,
    # so those are refused outright rather than mis-read.
    for hostile in ("'\"'", "'\\\\'"):
        if hostile in src:
            raise Unparsable("%s contains a char literal this reader cannot track" % path)

    code = []
    masked = []
    i, n = 0, len(src)
    depth = 0  # Rust block comments nest.
    while i < n:
        two = src[i:i + 2]
        if depth:
            if two == "/*":
                depth += 1
                code.append("  ")
                masked.append("  ")
                i += 2
                continue
            if two == "*/":
                depth -= 1
                code.append("  ")
                masked.append("  ")
                i += 2
                continue
            code.append(" " if src[i] != "\n" else "\n")
            masked.append(" " if src[i] != "\n" else "\n")
            i += 1
            continue
        if two == "//":
            nl = src.find("\n", i)
            end = n if nl < 0 else nl
            code.append(" " * (end - i))
            masked.append(" " * (end - i))
            i = end
            continue
        if two == "/*":
            depth = 1
            code.append("  ")
            masked.append("  ")
            i += 2
            continue
        raw = re.match(r'r(#*)"', src[i:])
        if raw:
            close = '"' + "#" * len(raw.group(1))
            end = src.find(close, i + raw.end())
            if end < 0:
                raise Unparsable("unterminated raw string in %s" % path)
            end += len(close)
            code.append(src[i:end])
            masked.append(re.sub(r"[^\n]", " ", src[i:end]))
            i = end
            continue
        if src[i] == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                raise Unparsable("unterminated string literal in %s" % path)
            end = j + 1
            code.append(src[i:end])
            masked.append(re.sub(r"[^\n]", " ", src[i:end]))
            i = end
            continue
        code.append(src[i])
        masked.append(src[i])
        i += 1
    if depth:
        raise Unparsable("unterminated block comment in %s" % path)
    return "".join(code), "".join(masked)


def blocks(code, masked, opener):
    """Every brace-matched `<opener> { ... }` literal, as substrings of `code`."""
    for match in re.finditer(r"(?<!struct )" + opener + r"\s*\{", masked):
        start = match.end() - 1
        depth = 0
        for j in range(start, len(masked)):
            if masked[j] == "{":
                depth += 1
            elif masked[j] == "}":
                depth -= 1
                if depth == 0:
                    yield code[start:j + 1]
                    break
        else:
            raise Unparsable("unbalanced %s block" % opener)


def main():
    tools_path, exec_path = sys.argv[1], sys.argv[2]
    problems = []

    code, masked = read_rust(tools_path)
    # Production declarations only. A `McpToolDef` built inside `#[cfg(test)]`
    # is a fixture, and counting one would let a test satisfy the anti-vacuity
    # guard for a tool no client can ever see.
    cut = masked.find("#[cfg(test)]")
    if cut >= 0:
        code, masked = code[:cut], masked[:cut]
    declared = {}
    for block in blocks(code, masked, "McpToolDef"):
        name = re.search(r'name:\s*"([A-Za-z0-9_]+)"', block)
        if not name:
            raise Unparsable("an McpToolDef block declares no literal name")
        if name.group(1).startswith("desktop_remote_view_"):
            declared[name.group(1)] = block

    # Anti-vacuity, checked before the property: "every remote-view tool
    # requires a session" is trivially true of no tools at all.
    if len(declared) < 3:
        problems.append(
            "only %d remote-view MCP tool(s) declared in %s (expected start/stop/status) "
            "— the owner-key check would pass vacuously" % (len(declared), tools_path)
        )
    for expected in ("start", "stop", "status"):
        if "desktop_remote_view_" + expected not in declared:
            problems.append("no desktop_remote_view_%s tool is declared" % expected)

    for name, block in sorted(declared.items()):
        required = re.search(r'"required"\s*:\s*\[([^\]]*)\]', block)
        if required is None or '"session"' not in required.group(1):
            problems.append(
                "%s does not require a session id in its schema — an MCP client could "
                "reach a surface without naming whose it is" % name
            )
        elif '"session"' not in block.split('"required"')[0]:
            problems.append("%s requires a session it never declares as a property" % name)

    # Declared is not executed. The tools have to run through the CLI verb's own
    # module, or `tools/list` advertises three verbs that describe themselves.
    #
    # These needles are *identifiers*, so they are searched in `masked` — where
    # string-literal interiors are blanked — and not in `code`. `code` retains
    # literals because the tools-side JSON needles above live inside them, but
    # reusing it here would let a file that executes nothing pass: gutting
    # mcp_exec.rs and re-adding all four names inside one ordinary production
    # `&str` constant exited 0 before this read `masked`.
    _, exec_masked = read_rust(exec_path)
    cut = exec_masked.find("#[cfg(test)]")
    if cut >= 0:
        exec_masked = exec_masked[:cut]
    for variant in ("RemoteViewStart", "RemoteViewStop", "RemoteViewStatus"):
        if not re.search(r"DesktopRequest::%s\b" % variant, exec_masked):
            problems.append("%s is declared but never executed in %s" % (variant, exec_path))
    if "session_remote_view" not in exec_masked:
        problems.append(
            "%s does not reach session_remote_view — the MCP tools would be a second "
            "implementation of the CLI verbs rather than the same one" % exec_path
        )

    for problem in problems:
        print(problem)
    raise SystemExit(1 if problems else 0)


try:
    main()
except Unparsable as exc:
    print("cannot read the MCP sources: %s" % exc)
    raise SystemExit(1)
RUSTSCAN
)"
mcp_status=$?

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
elif ((mcp_status != 0)); then
  verb_why="the MCP half: $(printf '%s' "$mcp_report" | tr '\n' ';')"
else
  verb_ok=1
fi
if ((verb_ok)); then
  ok "a session-scoped remote-view verb reaches the provider" \
    "$verb_count CLI verbs and the MCP tools, each requiring a session; keyed by sessionId"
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
