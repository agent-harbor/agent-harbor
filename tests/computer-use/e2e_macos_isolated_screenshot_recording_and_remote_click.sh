#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.d — macOS isolated screenshot and recording, and the RustDesk intervention
# path that is still blocked.
#
# What this measures, and what it cannot
# --------------------------------------
# The milestone's test bundles two things that are not in the same state, so
# this file keeps them apart rather than letting one verdict stand for both.
#
#   * Screenshot and recording in the isolated executor session are
#     **implemented and measured here**, end to end: a capture is dispatched
#     into the managed image's long-lived `agent-harbor` Aqua session, the
#     artifacts come back described by the M1.c manifest, and the bytes are
#     re-decoded on the host to check that the manifest was telling the truth.
#
#   * The RustDesk half is **blocked**, not failing, and for reasons that are
#     asserted rather than asserted-to-have-been-asserted. M3.c established
#     three of them; this file re-asserts them and added a fourth that M3.c did
#     not name: there was no `ah desktop remote-view` command at all, so the
#     provider-neutral contract had no public entry point a web client could be
#     pointed at even if a Darwin RustDesk existed.
#
#     Two of those four have since been closed, and both are re-asserted below
#     in the *positive* direction so they cannot silently regress: the provider
#     now manages a real host process (clause 3), and a **session-scoped**
#     remote-view verb reaches it (clause 4) — `ah desktop session remote-view
#     start|stop|status`, keyed by the desktop `sessionId`. It is deliberately
#     not the retired global `ah desktop remote-view`, which
#     `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
#     #2/#3 removed and `crates/ah-cli/tests/login_request_m6.rs` forbids from
#     coming back. What still blocks the roundtrip is the packaging pair alone:
#     nixpkgs marks `rustdesk` bad on both Darwin arches, so no binary and no
#     app bundle exist to connect to.
#
# "Valid", not "present"
# ----------------------
# A recording is accepted only if it decodes. That is asserted twice, on two
# sides, because each side can fail in a way the other cannot see:
#
#   * inside the CLI, by parsing the movie container the capture wrote (the
#     `macos_capture` unit tests own the refusals — a zero-byte file, a file
#     with no `moov`, a container whose duration is zero);
#   * here, by probing the pulled artifact with `ffprobe` and by requiring that
#     two frames two seconds apart are *different*. A three-second video of a
#     frozen screen is a valid movie and a worthless recording, and only the
#     frame comparison tells them apart.
#
# The truncation control below is the anti-vacuity check for the whole
# validity claim: the same probe, run against a prefix of the same file, must
# reject it.
#
# Live-half configuration: see e2e_macos_isolated_session_cli_and_mcp_contract_match.sh.
#
# Run inside the Nix dev shell (just computer-use-macos-isolated-screenshot-recording).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

capture_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/capture.rs"
macos_capture_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_capture.rs"
isolated_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs"
manifest_src="$repo_root/crates/ah-domain-types/src/desktop_artifacts.rs"
provider_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/rustdesk_provider.rs"

echo "=== M3.d: macOS isolated screenshot/recording, and the RustDesk blocker ==="
echo ""
echo "--- the implementation, asserted at the source ---"

# --- 1/2. The verbs are implemented for macOS, not refused -------------------
#
# Before M3.d both `run`s were `#[cfg(not(target_os = "linux"))] bail!`. A
# regression back to that shape would make every live check below skip with
# "unsupported" and look like an environment problem.

for verb in screenshot record; do
  case "$verb" in
  screenshot) impl="ScreenshotArgs" ;;
  record) impl="RecordArgs" ;;
  esac
  if [[ -f "$capture_src" ]] &&
    python3 - "$capture_src" "$impl" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
block = text.split(f"impl {sys.argv[2]} {{", 1)
if len(block) < 2:
    raise SystemExit(1)
body = block[1]
# The macOS arm must dispatch to a real implementation rather than bail.
raise SystemExit(0 if re.search(r'target_os = "macos"[\s\S]{0,200}run_macos', body) else 1)
PY
    ok "\`ah desktop $verb\` has a macOS implementation" \
      "$impl::run_macos in ${capture_src#"$repo_root"/}"
  else
    ko "\`ah desktop $verb\` has a macOS implementation" \
      "no macOS arm in impl $impl — it still refuses on this platform"
  fi
done

# --- 3. The capture never trusts the exit status -----------------------------
#
# `screencapture` exits 0 having written nothing at all when it is stopped
# early, and its one error string ("could not create image from display") is
# printed for a TCC refusal just as readily as for a missing display — that
# misreading is what M0.d recorded and M0.c Stage B overturned. So the only
# acceptable evidence that a capture happened is the bytes.

if [[ -f "$macos_capture_src" ]] &&
  grep -q 'png_dimensions(&bytes)' "$macos_capture_src" &&
  grep -q 'quicktime_properties(&bytes)' "$macos_capture_src" &&
  grep -q 'exited 0 but wrote no file' "$macos_capture_src"; then
  ok "the capture re-reads and decodes what it wrote" \
    "a zero exit status is never taken as proof of a frame"
else
  ko "the capture re-reads and decodes what it wrote" \
    "${macos_capture_src#"$repo_root"/} accepts the exit status alone"
fi

# --- 4. A dispatched capture must name an absolute output --------------------
#
# The inner leg is a LaunchAgent whose working directory is /, so a relative
# path names a different file on each leg. Refusing beats guessing.

if [[ -f "$macos_capture_src" ]] &&
  grep -q 'fn dispatch_output_path' "$macos_capture_src" &&
  grep -q 'must be absolute for an isolated-session capture' "$macos_capture_src"; then
  ok "a capture dispatched into the session must name an absolute output" \
    "dispatch_output_path refuses a relative or generated path"
else
  ko "a capture dispatched into the session must name an absolute output" \
    "no absolute-path refusal in ${macos_capture_src#"$repo_root"/}"
fi

# --- 5. The dispatch boundary carries a manifest, not prose ------------------

if [[ -f "$isolated_src" ]] &&
  python3 - "$isolated_src" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
for fn in ("screenshot_argv", "record_argv"):
    match = re.search(rf"fn {fn}\([\s\S]*?\n\}}", text)
    if not match or '"--json"' not in match.group(0):
        raise SystemExit(1)
raise SystemExit(0)
PY
  ok "the dispatched capture always asks the inner leg for JSON" \
    "screenshot_argv and record_argv both spell out --json"
else
  ko "the dispatched capture always asks the inner leg for JSON" \
    "an argv without --json makes the outer leg scrape prose for a path"
fi

# --- 6. The M1.c manifest is reused unchanged --------------------------------
#
# The point of a shared schema is that it is shared. A macOS-only artifact type
# would be invisible here unless it is looked for, so this asserts both halves:
# that the macOS path deserializes through `ah_domain_types`, and that no
# second artifact schema has appeared anywhere in the CLI.

manifest_reused=1
grep -q 'ah_domain_types::desktop_artifacts::ArtifactManifest' "$isolated_src" || manifest_reused=0
grep -q 'use ah_domain_types::desktop_artifacts::' "$capture_src" || manifest_reused=0
rival="$(grep -rln 'struct ArtifactEntry\|struct ArtifactManifest' "$repo_root/crates" 2>/dev/null |
  grep -v "^$manifest_src$" || true)"
if ((manifest_reused == 1)) && [[ -z "$rival" ]]; then
  ok "macOS reuses the M1.c artifact manifest unchanged" \
    "one definition, in ${manifest_src#"$repo_root"/}"
else
  ko "macOS reuses the M1.c artifact manifest unchanged" \
    "reused=$manifest_reused; rival definitions:${rival:-none}"
fi

# --- 7. macOS does not fabricate a frame count -------------------------------
#
# The Linux path multiplies the requested duration by an assumed 30 fps.
# `screencapture` reports no frame count and records at the display's own rate,
# so copying that assumption would put an invented number in the manifest and
# a consumer could not tell it from a measured one.

if grep -q 'fn build_video_artifact_measured' "$capture_src" &&
  python3 - "$capture_src" <<'PY'; then
import re, sys
text = open(sys.argv[1]).read()
match = re.search(r"pub fn build_video_artifact_measured\([\s\S]*?\n\}", text)
raise SystemExit(0 if match and "frame_count: None" in match.group(0) else 1)
PY
  ok "the macOS recording does not fabricate a frame count" \
    "frame_count is left absent rather than assumed at 30 fps"
else
  ko "the macOS recording does not fabricate a frame count" \
    "${capture_src#"$repo_root"/} invents a frame count for macOS"
fi

# --- 8. The fixture's animation is opt-in ------------------------------------
#
# Four other suites compare this fixture against its golden contract. An
# animation that changed the exposed tree would break them, and an animation
# that is on by default would change what they are measuring even if it did
# not.

fixture_src="$fixture_dir/fixture.m"
if [[ -f "$fixture_src" ]] &&
  grep -q '"--animate"' "$fixture_src" &&
  grep -q 'if (self.animate)' "$fixture_src" &&
  grep -q 'isAccessibilityElement' "$fixture_src"; then
  ok "the fixture's animation is opt-in and outside the accessibility tree" \
    "--animate, and the view answers isAccessibilityElement NO"
else
  ko "the fixture's animation is opt-in and outside the accessibility tree" \
    "an unconditional or accessible animation would move the golden contract"
fi

echo ""
echo "--- the RustDesk blocker, asserted at the source ---"

# --- 9. The Darwin runtime set contains no rustdesk --------------------------
#
# Computed by blanking out every `optionals isLinux [...]` block and looking at
# what is left, which is precisely the set a Darwin evaluation produces. Same
# method as the M3.c suite, deliberately: these two must not be able to
# disagree about whether the blocker is still there.

if [[ -f "$package_set" ]]; then
  darwin_rustdesk="$(
    python3 - "$package_set" <<'PY'
import sys
text = open(sys.argv[1]).read()
out, i = [], 0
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
      "rustdesk now evaluates on Darwin — re-measure the roundtrip"
  fi
else
  ko "the Darwin computer-use runtime set contains no rustdesk" \
    "no ${package_set#"$repo_root"/}"
fi

# --- 10. The reason travels with the confinement -----------------------------

if grep -qi 'badPlatforms' "$package_set"; then
  ok "the confinement records nixpkgs' badPlatforms as its reason" \
    "$(grep -i -m1 'badPlatforms' "$package_set" | sed 's/^ *//' | cut -c1-90)"
else
  ko "the confinement records nixpkgs' badPlatforms as its reason" \
    "no badPlatforms note in ${package_set#"$repo_root"/}"
fi

# --- 11. The provider manages a real host process (clause closed) ------------
#
# This used to assert the provider was a stub. It is not one any more, so the
# assertion is inverted: the provider must spawn a real child, gate the start on
# that child surviving a settle window, and terminate *and reap* it on stop. The
# stub's placeholder (`host_pid = Some(0)` with nothing launched) is the exact
# shape that must not return — it made "start succeeded" indistinguishable from
# "a viewer can connect".

provider_real=0
provider_why=""
if [[ ! -f "$provider_src" ]]; then
  provider_why="missing ${provider_src#"$repo_root"/}"
elif grep -q 'host_pid = Some(0)' "$provider_src"; then
  provider_why="the placeholder PID is back — Connected without a host process"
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
    "$provider_why — re-measure the roundtrip"
fi

# --- 12. The remote-view entry point exists and is session-scoped ------------
#
# The clause M3.c did not name, and the one that matters most to *this*
# milestone's wording ("connect through the RustDesk web client"). It is closed:
# `ah desktop session remote-view start|stop|status` reaches the provider,
# keyed by the desktop `sessionId`. Both halves matter and both are asserted —
# the verb is wired under `ah desktop session`, *and* every verb it offers takes
# an owner key, which is what keeps this from being a back-door reintroduction
# of the shape `login_request_m6.rs` forbids.
#
# The second half is asserted as a **property, not a name**. What
# `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
# #2/#3 require is that no invocation can reach a surface without saying whose
# it is; banning the retired struct spellings here would only forbid one way of
# violating that, and `crates/ah-cli/tests/login_request_m6.rs` already forbids
# those identifiers tree-wide, so nothing is lost by not re-grepping them.

verb_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/session_remote_view.rs"
session_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/session.rs"
registry_src="$repo_root/crates/ah-cli/src/use_cmd/desktop/remote_view_registry.rs"
verb_ok=0
verb_why=""
# `grep -rl` exits non-zero with no match, so `|| true` keeps that from reading
# as an error; an empty result is the thing being tested.
provider_callers="$(grep -rl 'rustdesk_provider' "$repo_root/crates/ah-cli/src" 2>/dev/null |
  grep -v '/mod\.rs$' || true)"

# Read the args struct named by each `RemoteViewCommands` variant, then require
# each of those structs to declare the `--session` field. Finding no verbs at
# all is a failure rather than a vacuous pass, which is why the count is
# checked before the emptiness of `unowned_verbs` is.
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
elif ! grep -q 'RemoteView(super::session_remote_view::RemoteViewArgs)' "$session_src"; then
  verb_why="the verb is not wired under \`ah desktop session\`, so it is not session-scoped"
elif [[ ! -f "$registry_src" ]]; then
  verb_why="missing the sessionId-keyed surface registry"
elif ((verb_count < 3)); then
  verb_why="only $verb_count remote-view verb(s) could be read out of ${verb_src#"$repo_root"/} (expected start/stop/status) — the owner-key check would pass vacuously"
elif [[ -n "$unowned_verbs" ]]; then
  verb_why="remote-view verb(s) reachable without naming a session: $unowned_verbs — an unowned surface is the retired global shape"
elif [[ -z "$provider_callers" ]]; then
  verb_why="RustdeskProvider is still reachable from nothing but its module declaration"
elif ((mcp_status != 0)); then
  verb_why="the MCP half: $(printf '%s' "$mcp_report" | tr '\n' ';')"
else
  verb_ok=1
fi
if ((verb_ok)); then
  ok "a session-scoped remote-view entry point reaches the provider" \
    "$verb_count CLI verbs and the MCP tools, each requiring a session; keyed by sessionId"
else
  ko "a session-scoped remote-view entry point reaches the provider" "$verb_why"
fi

# ---------------------------------------------------------------------------
# The live half
# ---------------------------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the executor account holds a long-lived Aqua session"
  "the animated fixture runs in the isolated session"
  "a screenshot is captured through the isolated session"
  "the screenshot is a real PNG of the session's display"
  "the screenshot route fails without the isolated backend"
  "clicking through the automation path changes what the screenshot shows"
  "a three-second recording is captured through the isolated session"
  "the recording decodes, with the duration and dimensions the manifest claims"
  "the recording contains motion, not one frame held for three seconds"
  "a truncated recording is not accepted as valid"
  "the managed image ships no RustDesk"
  "the RustDesk click roundtrip itself"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

for tool in ffprobe ffmpeg python3; do
  command -v "$tool" >/dev/null || live_skip "$tool is not on PATH (run inside the dev shell)"
done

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

# --- the animated fixture ----------------------------------------------------

stage_fixture || {
  ko "the animated fixture runs in the isolated session" \
    "staging failed; see ${work_dir#"$repo_root"/}/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "fixture unavailable"; done
  results
}

launch_fixture --animate
fixture_pid="$(vm "pgrep -f '$fixture_app' | head -1" 2>/dev/null | tr -d '\r\n')"
if [[ -n "$fixture_pid" ]]; then
  ok "the animated fixture runs in the isolated session" \
    "pid $fixture_pid, launched with open --args --animate"
else
  ko "the animated fixture runs in the isolated session" "no fixture process"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no fixture"; done
  results
fi

# --- capture -----------------------------------------------------------------

isolated_env="AH_DESKTOP_SESSION_BACKEND=macos-isolated AH_MACOS_ISOLATED_MANIFEST=$manifest"
guest_dir="/var/tmp/agent-harbor/isolated"
guest_shot="$guest_dir/m3d-screenshot.png"
guest_shot_after="$guest_dir/m3d-screenshot-after-click.png"
guest_clip="$guest_dir/m3d-recording.mov"

# Pull a guest file back as base64 so no second connection and no scp is needed;
# the multiplexed control socket carries it.
#
# `sudo` is not belt-and-braces. The capture runs as the executor account, and
# `screencapture -v` creates its movie mode 0600 — so the admin account this
# test connects as cannot read a recording at all, though it can read a
# screenshot (0644). Pulling without sudo silently yields a zero-byte file and
# every check below then fails as if the capture had, which is exactly the
# confusion this suite exists to prevent.
# `sudo cat`, not `sudo base64 < file`: with the redirection the *login shell*
# opens the file and sudo never gets the chance, so a 0600 recording still
# comes back empty.
pull() {
  vm "sudo cat '$1' | base64" 2>/dev/null | base64 --decode >"$2"
}

# Probe a media file and print `codec width height duration`, order-independent.
#
# Deliberately not `-show_entries ... -of csv`: ffprobe emits those fields in
# the order it stores them, not the order they were asked for, and a comparison
# built on the asked-for order fails against a correct file.
probe_media() {
  ffprobe -v error -select_streams v:0 -show_streams -show_format -of json "$1" 2>"$2" |
    python3 -c '
import json, sys
doc = json.load(sys.stdin)
stream = (doc.get("streams") or [{}])[0]
duration = doc.get("format", {}).get("duration") or stream.get("duration") or "0"
print(stream.get("codec_name", "?"), stream.get("width", 0), stream.get("height", 0), duration)
' 2>/dev/null
}

shot_json="$(vm "sudo env $isolated_env $bundle_exec desktop screenshot --json --output '$guest_shot'" 2>"$work_dir/shot.err")"
printf '%s\n' "$shot_json" >"$work_dir/screenshot-manifest.json"
# Reading the manifest is itself an assertion that what came back is the shared
# M1.c schema — camelCase keys, `type: screenshot`, dimensions present — rather
# than something macOS-shaped that merely happens to be JSON.
if python3 - "$work_dir/screenshot-manifest.json" >"$work_dir/screenshot-facts" 2>/dev/null <<'PY'; then
import json, sys
doc = json.load(open(sys.argv[1]))
entry, = doc["artifacts"]
assert entry["type"] == "screenshot", entry["type"]
w, h = entry["dimensions"]
print(w, h, entry["sizeBytes"], entry["mimeType"])
PY
  read -r shot_w shot_h shot_bytes shot_mime <"$work_dir/screenshot-facts"
  ok "a screenshot is captured through the isolated session" \
    "${shot_w}x${shot_h}, $shot_bytes bytes, $shot_mime"
else
  ko "a screenshot is captured through the isolated session" \
    "$(tr '\n' ' ' <"$work_dir/shot.err" | cut -c1-220); see ${work_dir#"$repo_root"/}/screenshot-manifest.json"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no screenshot"; done
  results
fi

pull "$guest_shot" "$work_dir/screenshot.png"
read -r shot_codec probe_shot_w probe_shot_h _ <<<"$(probe_media "$work_dir/screenshot.png" "$work_dir/shot-probe.err")"
pulled_bytes="$(wc -c <"$work_dir/screenshot.png" | tr -d ' ')"
if [[ "$shot_codec" == "png" ]] &&
  [[ "$probe_shot_w" == "$shot_w" && "$probe_shot_h" == "$shot_h" ]] &&
  [[ "$pulled_bytes" == "$shot_bytes" ]] &&
  ((shot_w > 0 && shot_h > 0)); then
  ok "the screenshot is a real PNG of the session's display" \
    "ffprobe: $shot_codec ${probe_shot_w}x${probe_shot_h}, $pulled_bytes bytes, matching the manifest"
else
  ko "the screenshot is a real PNG of the session's display" \
    "ffprobe: ${shot_codec:-<none>} ${probe_shot_w:-?}x${probe_shot_h:-?} ${pulled_bytes} bytes; manifest: ${shot_w}x${shot_h} $shot_mime $shot_bytes bytes"
fi

# The discriminator. Without the isolated backend the capture runs in the SSH
# child's own context, which this image deliberately strips of the blanket
# sshd grants, so it must be refused. If it succeeds, the isolated session is
# not what produced the screenshot above and the result means nothing.
control_out="$(vm "sudo $bundle_exec desktop screenshot --json --output '$guest_dir/m3d-control.png' 2>&1" 2>&1)"
printf '%s\n' "$control_out" >"$work_dir/screenshot-no-backend.log"
control_size="$(vm "stat -f %z '$guest_dir/m3d-control.png' 2>/dev/null || echo missing" 2>/dev/null | tr -d '\r\n')"
if [[ "$control_size" == "missing" || "$control_size" == "0" ]]; then
  ok "the screenshot route fails without the isolated backend" \
    "$(tr '\n' ' ' <<<"$control_out" | cut -c1-110)"
else
  ko "the screenshot route fails without the isolated backend" \
    "the SSH-attributed path captured $control_size bytes, so the isolated route is not the discriminator"
fi

# --- the click, and what the screenshot shows afterwards ---------------------
#
# Not the RustDesk path — that is blocked, and is reported as such below. This
# is the provider-neutral automation path M3.c established, and what it proves
# here is narrower but real: the screenshot is of the *live* session, not a
# cached or synthetic frame. A capture that returned the same bytes before and
# after a state change would be indistinguishable from a stub.

click_err=""
if ! vm "sudo env $isolated_env $bundle_exec desktop tree --app $fixture_name --json" \
  >"$work_dir/tree-before.json" 2>"$work_dir/tree.err"; then
  click_err="tree read failed"
fi
button_path="$(
  python3 - "$work_dir/tree-before.json" 2>/dev/null <<'PY'
import json, sys
def walk(node, path):
    if node.get("name") == "Login" and "button" in (node.get("role") or ""):
        print(node.get("path") or path)
        raise SystemExit(0)
    for i, child in enumerate(node.get("children", [])):
        walk(child, f"{path}/{i}")
walk(json.load(open(sys.argv[1])), "")
raise SystemExit(1)
PY
)"
if [[ -z "$button_path" ]]; then
  click_err="${click_err:-no Login button in the tree}"
else
  vm "sudo env $isolated_env $bundle_exec desktop action '$button_path' click" \
    >"$work_dir/click.log" 2>&1 || click_err="the click was refused"
fi

sleep 2
vm "sudo env $isolated_env $bundle_exec desktop screenshot --json --output '$guest_shot_after'" \
  >"$work_dir/screenshot-after-manifest.json" 2>"$work_dir/shot-after.err"
pull "$guest_shot_after" "$work_dir/screenshot-after.png"
vm "sudo env $isolated_env $bundle_exec desktop tree --app $fixture_name --json" \
  >"$work_dir/tree-after.json" 2>>"$work_dir/tree.err"

status_changed=0
grep -q 'Status: Logged in' "$work_dir/tree-after.json" && status_changed=1
pixels_changed=0
if [[ -s "$work_dir/screenshot-after.png" ]] &&
  ! cmp -s "$work_dir/screenshot.png" "$work_dir/screenshot-after.png"; then
  pixels_changed=1
fi
if ((status_changed == 1 && pixels_changed == 1)); then
  ok "clicking through the automation path changes what the screenshot shows" \
    "the tree reports 'Status: Logged in' and the two captures differ"
else
  ko "clicking through the automation path changes what the screenshot shows" \
    "${click_err:-clicked}; status changed: $status_changed; pixels changed: $pixels_changed"
fi

# --- the recording -----------------------------------------------------------

clip_json="$(vm "sudo env $isolated_env $bundle_exec desktop record --json --duration 3 --output '$guest_clip'" 2>"$work_dir/clip.err")"
printf '%s\n' "$clip_json" >"$work_dir/recording-manifest.json"
if python3 - "$work_dir/recording-manifest.json" >"$work_dir/recording-facts" 2>/dev/null <<'PY'; then
import json, sys
doc = json.load(open(sys.argv[1]))
entry, = doc["artifacts"]
assert entry["type"] == "video", entry["type"]
assert "frameCount" not in entry, "macOS must not fabricate a frame count"
w, h = entry["dimensions"]
print(w, h, entry["durationSecs"], entry["sizeBytes"], entry["mimeType"])
PY
  read -r clip_w clip_h clip_duration clip_bytes clip_mime <"$work_dir/recording-facts"
  ok "a three-second recording is captured through the isolated session" \
    "${clip_w}x${clip_h}, ${clip_duration}s, $clip_bytes bytes, $clip_mime, no fabricated frameCount"
else
  ko "a three-second recording is captured through the isolated session" \
    "$(tr '\n' ' ' <"$work_dir/clip.err" | cut -c1-220); see ${work_dir#"$repo_root"/}/recording-manifest.json"
  # Exactly the three checks that read the recording — not the RustDesk ones
  # below, which do not depend on it and are still run.
  for check in "${live_checks[@]:8:3}"; do skipped "$check" "no recording"; done
  # The RustDesk checks below do not depend on the recording, so they are run
  # rather than skipped — but the capture chain stops here.
  clip_w=""
fi

if [[ -n "$clip_w" ]]; then
  pull "$guest_clip" "$work_dir/recording.mov"
  probe="$(probe_media "$work_dir/recording.mov" "$work_dir/clip-probe.err")"
  read -r probe_codec probe_w probe_h probe_duration <<<"$probe"
  agrees=1
  [[ "$probe_w" == "$clip_w" && "$probe_h" == "$clip_h" ]] || agrees=0
  python3 -c "
import sys
probed, claimed = float(sys.argv[1]), float(sys.argv[2])
# The container's own mvhd is what the CLI reported, so these must agree
# closely; the tolerance is for ffprobe preferring a stream duration.
raise SystemExit(0 if abs(probed - claimed) <= 0.25 and 2.0 <= probed <= 4.5 else 1)
" "${probe_duration:-0}" "$clip_duration" || agrees=0
  if ((agrees == 1)); then
    ok "the recording decodes, with the duration and dimensions the manifest claims" \
      "ffprobe: $probe_codec ${probe_w}x${probe_h} ${probe_duration}s vs manifest ${clip_w}x${clip_h} ${clip_duration}s"
  else
    ko "the recording decodes, with the duration and dimensions the manifest claims" \
      "ffprobe: ${probe:-<none>}; manifest: ${clip_w}x${clip_h} ${clip_duration}s"
  fi

  # Motion. A still screen recorded for three seconds is a perfectly valid
  # movie, and every check above would pass on one. Only this one fails.
  ffmpeg -v error -ss 0.5 -i "$work_dir/recording.mov" -frames:v 1 -y \
    "$work_dir/frame-early.png" 2>>"$work_dir/clip-probe.err"
  ffmpeg -v error -ss 2.5 -i "$work_dir/recording.mov" -frames:v 1 -y \
    "$work_dir/frame-late.png" 2>>"$work_dir/clip-probe.err"
  if [[ -s "$work_dir/frame-early.png" && -s "$work_dir/frame-late.png" ]] &&
    ! cmp -s "$work_dir/frame-early.png" "$work_dir/frame-late.png"; then
    ok "the recording contains motion, not one frame held for three seconds" \
      "frames at 0.5s and 2.5s differ ($(wc -c <"$work_dir/frame-early.png" | tr -d ' ') vs $(wc -c <"$work_dir/frame-late.png" | tr -d ' ') bytes)"
  else
    ko "the recording contains motion, not one frame held for three seconds" \
      "the two extracted frames are identical or missing — the animation was not recorded"
  fi

  # The anti-vacuity control for "valid". Cut the file before its moov box —
  # exactly what a capture killed mid-write leaves behind — and require the
  # same probe to reject it. A validator that accepts this proves nothing
  # about the file it did accept.
  python3 - "$work_dir/recording.mov" "$work_dir/recording-truncated.mov" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
cut = data.find(b"moov")
cut = (cut - 4) if cut > 4 else len(data) // 2
open(sys.argv[2], "wb").write(data[:cut])
PY
  : >"$work_dir/recording-empty.mov"
  rejected=0
  for candidate in recording-truncated.mov recording-empty.mov; do
    ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 \
      "$work_dir/$candidate" >/dev/null 2>&1 || rejected=$((rejected + 1))
  done
  if ((rejected == 2)); then
    ok "a truncated recording is not accepted as valid" \
      "a zero-byte file and a pre-moov prefix of the real capture are both rejected"
  else
    ko "a truncated recording is not accepted as valid" \
      "$((2 - rejected)) of 2 broken files passed the same probe the real one passed"
  fi
fi

# --- RustDesk, inside the real image -----------------------------------------

present="$(vm 'command -v rustdesk >/dev/null 2>&1 && echo bin || echo no-bin;
               ls -d /Applications/RustDesk.app >/dev/null 2>&1 && echo app || echo no-app;
               ls -d /opt/homebrew/Caskroom/rustdesk >/dev/null 2>&1 && echo cask || echo no-cask' 2>/dev/null | tr '\n' ' ')"
if [[ "$present" == "no-bin no-app no-cask "* ]]; then
  ok "the managed image ships no RustDesk" "no binary, no app bundle, no cask"
else
  ko "the managed image ships no RustDesk" \
    "something named rustdesk is present ($present) — re-measure the roundtrip"
fi

# Blocked, with the reason stated in full rather than as "unsupported".
# Everything this skip claims was asserted above, so the day any clause stops
# holding this suite fails rather than staying blocked by inertia.
skipped "the RustDesk click roundtrip itself" \
  "no Darwin rustdesk (nixpkgs badPlatforms, rustdesk 1.4.6) and no app bundle in the image; the provider and the session-scoped verb are no longer blockers"

results
