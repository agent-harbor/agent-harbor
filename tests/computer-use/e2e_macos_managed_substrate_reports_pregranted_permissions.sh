#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M0.d — the managed macOS executor image reports pre-granted permissions for
# the signed Agent Harbor bundle identity.
#
# The test has two halves, and they fail for different reasons.
#
#   1. *Definition integrity* — runs everywhere, including Linux CI. The image
#      is defined by nix/vm-recipes/macos-executor/image.json; the provisioner
#      and the builder are supposed to implement exactly that. This half asserts
#      they still do: the base is pinned by digest, the account is the dedicated
#      `agent-harbor` one, the session-creation method is M0.c's off-console
#      call and none of the console-taking entry points appear, the grants the
#      provisioner writes are exactly the ones the definition lists, and the
#      features the definition expects are features `ah desktop doctor` can
#      actually emit. Drift in any of those makes the image silently stop being
#      the thing the milestone describes.
#
#   2. *The real image* — runs when a provisioned image is reachable. It calls
#      the real `ah desktop doctor --json` inside the image, through the launchd
#      job, and asserts the permission set.
#
# The second half carries its own anti-vacuity guard, and it is the important
# assertion in this file. The tart base image ships a blanket Accessibility
# grant for /usr/libexec/sshd-keygen-wrapper with a NULL code requirement, so
# *every* process launched over SSH inherits Accessibility by
# responsible-process attribution. On an unprovisioned guest `ah desktop doctor`
# therefore prints `"state": "supported"` with no Agent Harbor grant anywhere —
# a result that looks exactly like success and means nothing. This test
# separates the two: it requires the blanket grant to be gone, requires the same
# binary run as an ordinary SSH child to be *denied*, and only then accepts the
# launchd-spawned run being granted. A pass is therefore only possible when the
# grant is genuinely bound to the signed bundle identity.
#
# Live-half configuration:
#   AH_MACOS_EXECUTOR_VM        tart VM name (IP resolved with `tart ip`)
#   AH_MACOS_EXECUTOR_SSH_HOST  host/IP, as an alternative to the VM name
#   AH_MACOS_EXECUTOR_SSH_USER  admin account (default: image.json base.adminUser)
#   AH_MACOS_EXECUTOR_SSH_PASSWORD  its password (default: same as the user name)
#
# Build an image to run the live half against with:
#   nix/vm-recipes/macos-executor/build-macos-executor-image.sh --ah-binary <ah>
#
# Run inside the Nix dev shell (just computer-use-macos-managed-executor-image).

set -euo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
recipe_dir="$repo_root/nix/vm-recipes/macos-executor"
image_json="$recipe_dir/image.json"
provisioner="$recipe_dir/provision-macos-executor-image.sh"
builder="$recipe_dir/build-macos-executor-image.sh"
doctor_source="$repo_root/crates/ah-cli/src/use_cmd/desktop/doctor.rs"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up, like the other computer-use tests: the FAIL
# messages point into here and have to outlive the run.
work_dir="$(mktemp -d "$log_dir/macos-executor-image-XXXXXX")"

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

json_get() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc if not isinstance(doc, (list, dict)) else json.dumps(doc))
' "$image_json" "$1"
}

# --- reading code, not prose -------------------------------------------------
#
# Many checks below assert that a file DOES something by looking for the string
# that does it, and a plain grep cannot tell that string apart from the
# paragraph of comment above it explaining it. Every file involved carries such
# a paragraph. Deleting `export AH_MACOS_EXECUTOR_VM=` from the driver while
# leaving the sentence "Every one of those suites is gated on
# AH_MACOS_EXECUTOR_VM" two hundred lines above it left this suite at a clean
# 19 passed / 0 failed / 10 skipped — which is precisely the regression check 17
# is named after. The same held for `kern.bootsessionuuid`, for `--from-published`,
# and for the delegation to publish-base-image.sh.
#
# So those checks read the file's CODE:
#
#   code_check <shell|yaml> <file> <needle>... ['!'<needle>]...
#
# strips comments in a language-aware way, then matches each needle on word
# boundaries, printing one line per needle that is missing — or, for a `!`
# needle, present. `!` needles are what make an assertion about something that
# must NOT exist (a second push path) survive the same way.
#
# Word boundaries are not decoration: `grep -q AH_MACOS_EXECUTOR_VM` also
# matches AH_MACOS_EXECUTOR_VM_GONE_X, the same family of defect as the
# `tart `/`start ` confusion check 16 documents and already self-caught.
#
# Stripping is a state machine rather than `grep -v '^[[:space:]]*#'`, which is
# wrong three ways for these files:
#
#   * a TRAILING comment after real code (`x=1  # export AH_MACOS_EXECUTOR_VM=`)
#     would still satisfy a needle;
#   * it would strip `#!/bin/sh` and the `#` lines inside the heredocs the
#     provisioner writes — those are code the script installs, not commentary
#     about it, and check 8's `launchctl kickstart` lives in one. Heredoc bodies
#     are therefore kept verbatim, and `${var#prefix}` is not a comment either;
#   * YAML is not shell. A `#` opens a comment there only when it is unquoted
#     and starts a word, so a legitimate `description: 'a # b'` must survive.
#
# The two directions of stripper error are not symmetric, and an earlier
# version of this comment claimed they were.
#
#   * OVER-stripping - dropping something that was code - can only remove a
#     needle, so it costs a FAIL on a file that was fine. Annoying, never
#     dangerous. Same for a file that cannot be read or cannot be parsed: that
#     exits non-zero and every caller turns it into a FAIL naming the file,
#     rather than into "nothing missing".
#   * UNDER-stripping - keeping something that was a comment - is the direction
#     that manufactures a pass, because the needle these checks look for is
#     exactly the text a commented-out line still contains. This is not
#     hypothetical: four separate under-strips were found in the shell machine
#     after it was written - each by somebody deliberately attacking it, none
#     by review - each of which let `export AH_MACOS_EXECUTOR_VM=` stay
#     "present" while disabled, and each of which is closed in the code below
#     with the reasoning inline:
#       - `\` + newline is a line splice, so the word-boundary state has to
#         carry across it (a `#` opening the continued line IS a comment);
#       - a `<<` whose "delimiter" is a shift distance (`$((1<<2))`) or whose
#         delimiter is never terminated is not a heredoc opener, and treating
#         it as one kept the whole remainder of the file verbatim;
#       - `<<<` is a here-string, and stepping over only its first character
#         let the machine re-read the remaining `<<` as a heredoc;
#       - `)` is a word-boundary metacharacter, so `(:)#export FOO=bar` really
#         does comment out the export. This one was found by differential
#         fuzzing against bash's own parser (`declare -f` reprints from the
#         parse tree, so comments are gone) over 828 snippets, after a 44-case
#         hand probe came back clean. Hand-enumerating metacharacters is how
#         it was missed in the first place.
#     The machine now has no path that keeps text verbatim past the line it
#     appears on except a heredoc body whose terminator it has already located;
#     an unclosed quote or an unterminated heredoc raises Unparsable and fails
#     closed instead of running to end of file.
#
# So the honest claim is narrower than "neither can manufacture a pass". Note
# what the count above should tell you: every one of the four was found by an
# attack, and the list below is what is known today, NOT a proof of exhaustion.
# Treat a fifth as likely and fuzz against bash before believing otherwise.
# The residuals currently known:
#
#   * SHELL: a heredoc BODY is kept verbatim on purpose - it is code the script
#     installs, and check 8's `launchctl kickstart` lives in one - so a needle
#     can be satisfied by heredoc content. That is the intended reading, but it
#     does mean "the needle is in the code" means "in this file's code or in a
#     file this script writes".
#   * YAML: the per-line quote machine is deliberately crude (see _strip_yaml).
#     An unbalanced quote earlier in a line, or a `run: echo '# just ...'`
#     whose quote it reads as a flow scalar rather than as shell inside a block
#     scalar, mis-reads that line - so a needle CAN be faked there by one
#     carefully written line. What bounds it is that quote state resets at
#     every newline, so the damage stops at that line; nothing in the YAML path
#     can swallow a file the way the shell heredoc bug did. The YAML checks are
#     15 and 16, and 16 does not rest on a needle at all: it reads `runs-on:`
#     values structurally and requires another workflow to corroborate the
#     label set.
py_lib="$(
  cat <<'PY'
import re, sys


class Unparsable(Exception):
    """The shell machine lost track of where it is.

    Raised instead of guessing, because every way of guessing here is a way of
    keeping the rest of the file verbatim - the one direction that can turn a
    commented-out line back into a needle. code_of turns this into the same
    fail-closed exit an unreadable file gets.
    """


def _terminator(delimiter):
    return re.compile(r"^[ \t]*%s[ \t]*$" % re.escape(delimiter), re.M)


def _heredoc_body(body):
    # A heredoc body is data the script writes, so `#` in it is not a shell
    # comment of the writing script - which is why bodies are kept whole.
    # But when the body IS a shell script (the provisioner writes two of them),
    # the same reasoning applies one level down: commenting out the
    # `launchctl kickstart` line inside it disables the doctor runner just as
    # thoroughly, and the check that looks for it must notice. The shebang
    # itself is kept: it is not a comment, it chooses the interpreter.
    lines = body.split("\n")
    for index, line in enumerate(lines):
        if not line.strip():
            continue
        if line.startswith("#!") and ("sh" in line):
            head = "\n".join(lines[:index + 1])
            return head + "\n" + _strip_shell("\n".join(lines[index + 1:]))
        break
    return body


def _strip_shell(src):
    out = []
    i, n = 0, len(src)
    state = "code"
    heredocs = []
    word_start = True
    while i < n:
        c = src[i]
        if state == "code":
            if c == "\\" and i + 1 < n:
                # `\` + newline is a SPLICE, not a word character: bash deletes
                # the pair and reads what follows as a continuation of the same
                # line, so a `#` there opens a comment exactly when the text
                # before the backslash had left a word boundary open. Carrying
                # word_start across is therefore what bash does; forcing it
                # False was the under-strip that let
                #     echo "..." \
                #     # export AH_MACOS_EXECUTOR_VM="$vm_name"
                # satisfy check 17 while the export was disabled.
                if src[i + 1] != "\n":
                    word_start = False
                out.append(src[i:i + 2])
                i += 2
                continue
            if c == "#" and word_start:
                nl = src.find("\n", i)
                i = n if nl < 0 else nl
                continue
            if src[i:i + 2] == "$'":
                # ANSI-C quoting. Its own state because, unlike a plain single
                # quote, `\'` inside it is an escaped quote rather than the end
                # of the literal - and reading `$'don\'t'` as a literal that
                # ends at the backslash desynchronises the machine for the rest
                # of the file.
                state = "cquote"
                out.append("$'")
                i += 2
                word_start = False
                continue
            if c in "'\"":
                state = "squote" if c == "'" else "dquote"
                out.append(c)
                i += 1
                word_start = False
                continue
            if src[i:i + 3] == "<<<":
                # A here-STRING. Consume all three characters: stepping over
                # only the first left the machine looking at `<<` again one byte
                # later, which read `<<<"bar"` as a heredoc delimited by `bar`.
                out.append("<<<")
                i += 3
                word_start = False
                continue
            if src[i:i + 2] == "<<":
                opener = re.match(
                    r"""<<-?[ \t]*(?:'([\w.-]+)'|"([\w.-]+)"|([A-Za-z_][\w.-]*))""",
                    src[i:],
                )
                # Two guards, against two different ways `<<` is not a heredoc.
                # An UNQUOTED delimiter has to look like a word a script could
                # plausibly be told to stop at - `$((1<<2))` reads as `<<2`, and
                # `2` is a shift distance, not a delimiter. (A quoted delimiter
                # needs no such test: arithmetic cannot contain one.) And
                # whichever form it takes, the delimiter has to be terminated
                # somewhere below. Registering an opener that nothing closes is
                # what made the machine keep the entire rest of the file
                # verbatim, comments and all - the same under-strip in a second
                # disguise. Failing either guard, `<<` is emitted as the
                # ordinary operator it is and scanning continues in code.
                if opener:
                    delimiter = (
                        opener.group(1) or opener.group(2) or opener.group(3)
                    )
                    if _terminator(delimiter).search(src, i + opener.end()):
                        heredocs.append(delimiter)
                        out.append(opener.group(0))
                        i += opener.end()
                        word_start = False
                        continue
            out.append(c)
            i += 1
            if c == "\n":
                word_start = True
                # A heredoc body starts on the line after its opener and ends at
                # its delimiter. It is what the script writes, so it is kept -
                # see _heredoc_body for the one case that is read further.
                while heredocs:
                    delimiter = heredocs.pop(0)
                    found = _terminator(delimiter).search(src, i)
                    if not found:
                        # Unreachable for anything `bash -n` accepts: the opener
                        # was only registered because a terminator existed below
                        # it, and bash consumes stacked bodies in opener order.
                        raise Unparsable(
                            "heredoc <<%s opens a body nothing closes" % delimiter
                        )
                    out.append(_heredoc_body(src[i:found.start()]))
                    out.append(src[found.start():found.end()])
                    i = found.end()
            else:
                # `)` is a bash metacharacter and opens a word boundary just as
                # `(` does, so `(:)#export FOO=bar` really is a comment -- which
                # is how this stripper was broken a fourth time. The trade is that
                # `x=$(cmd)#y` now over-strips; that is the safe direction (see
                # the asymmetry note above), and it changes no real file here.
                word_start = c in " \t;&|()"
        elif state == "squote":
            close = src.find("'", i)
            if close < 0:
                raise Unparsable("a single quote is never closed")
            out.append(src[i:close + 1])
            i = close + 1
            state = "code"
            word_start = False
        else:
            if c == "\\" and i + 1 < n:
                out.append(src[i:i + 2])
                i += 2
                continue
            out.append(c)
            i += 1
            if c == ('"' if state == "dquote" else "'"):
                state = "code"
                word_start = False
    if state != "code":
        raise Unparsable("a quoted string is never closed (%s)" % state)
    if heredocs:
        raise Unparsable("heredoc <<%s opens at end of file" % heredocs[0])
    return "".join(out)


def _strip_yaml(src):
    # Quote state is reset per line on purpose: YAML flow scalars do not span
    # lines, and a block scalar (`run: |`) holds shell, where a `#` starting a
    # word is a comment too. An unbalanced quote can therefore mis-read at most
    # its own line.
    lines = []
    for line in src.split("\n"):
        quote = None
        cut = None
        for i, c in enumerate(line):
            if quote is None:
                if c in "'\"":
                    quote = c
                elif c == "#" and (i == 0 or line[i - 1] in " \t"):
                    cut = i
                    break
            elif c == quote:
                quote = None
        lines.append(line if cut is None else line[:cut])
    return "\n".join(lines)


def code_of(path, language):
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            src = handle.read()
    except OSError as exc:
        raise SystemExit("cannot read %s: %s" % (path, exc))
    if language == "shell":
        try:
            return _strip_shell(src)
        except Unparsable as exc:
            raise SystemExit("cannot read %s as shell: %s" % (path, exc))
    if language == "yaml":
        return _strip_yaml(src)
    raise SystemExit("code_of: unknown language %r" % language)


def occurs(code, needle):
    pattern = re.escape(needle)
    if re.match(r"\w", needle):
        pattern = r"(?<![\w-])" + pattern
    if re.search(r"\w\Z", needle):
        pattern = pattern + r"(?![\w-])"
    return re.search(pattern, code) is not None
PY
)"

py() { # python-source argument...
  local program="$1"
  shift
  python3 -c "$py_lib
$program" "$@"
}

code_check() { # language file needle... ('!needle' must NOT appear)
  py '
code = code_of(sys.argv[2], sys.argv[1])
problems = []
for needle in sys.argv[3:]:
    if needle.startswith("!"):
        if occurs(code, needle[1:]):
            problems.append("present in the code but must not be: %s" % needle[1:])
    elif not occurs(code, needle):
        problems.append("absent from the code: %s" % needle)
print("\n".join(problems))
' "$@"
}

# The ok/ko dance around code_check, which is identical everywhere: an
# unreadable file is a FAIL naming the file, no problems is a PASS carrying the
# caller's context, and anything else is a FAIL listing what is missing.
assert_code() { # language file title ok-context needle...
  local language="$1" file="$2" title="$3" context="$4"
  shift 4
  local report rc=0
  report="$(code_check "$language" "$file" "$@")" || rc=1
  if ((rc != 0)); then
    ko "$title" "the check could not read ${file#"$repo_root"/}"
  elif [[ -z "$report" ]]; then
    ok "$title" "$context"
  else
    ko "$title" "$(tr '\n' ';' <<<"$report")"
  fi
}

echo "=== M0.d managed macOS executor image ==="
echo ""
echo "--- image definition ---"

# --- 1. The definition exists ----------------------------------------------

missing=""
for file in "$image_json" "$provisioner" "$builder"; do
  [[ -f "$file" ]] || missing+=" ${file#"$repo_root"/}"
done
if [[ -z "$missing" ]]; then
  ok "the recipe holds a definition, a provisioner and a builder" \
    "${recipe_dir#"$repo_root"/}"
else
  ko "the recipe holds a definition, a provisioner and a builder" "missing:$missing"
  results
fi

if ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$image_json" 2>"$work_dir/json.err"; then
  ko "the image definition parses" "$(cat "$work_dir/json.err")"
  results
fi

# --- 2. The base is pinned --------------------------------------------------
#
# An image whose base floats is not an image. The digest is what lets a later
# run say "the grants drifted" rather than "the base moved under us".

base_image="$(json_get base.image)"
base_digest="$(json_get base.digest)"
if [[ "$base_digest" == sha256:* && ${#base_digest} -eq 71 ]]; then
  ok "the base image is pinned by digest" "$base_image"
else
  ko "the base image is pinned by digest" "digest='$base_digest'"
fi

# --- 3. The dedicated account ----------------------------------------------

account_name="$(json_get account.name)"
if [[ "$account_name" == "agent-harbor" ]]; then
  ok "the image defines the dedicated agent-harbor account"
else
  ko "the image defines the dedicated agent-harbor account" "account.name='$account_name'"
fi

# --- 4. The session-creation method M0.c selected ---------------------------

create_call="$(json_get sessionCreation.create)"
visibility="$(json_get sessionCreation.visibility)"
release_call="$(json_get sessionCreation.release)"
if [[ "$create_call" == *SLSCreateLoginSessionWithDataAndVisibility* ]] &&
  [[ "$visibility" == "0" ]] &&
  [[ "$release_call" == *SLSReleaseSession* ]]; then
  ok "the image records M0.c's off-console session-creation method" \
    "visibility=$visibility"
else
  ko "the image records M0.c's off-console session-creation method" \
    "create='$create_call' visibility='$visibility' release='$release_call'"
fi

# --- 5. Nothing takes the console -------------------------------------------
#
# visibility bit 0 is `foreground`, and a session created with it takes the
# console and cannot be released again (M0.c Stage A part 3). The one-argument
# SLSCreateLoginSession hardcodes that bit, so its mere presence in the
# provisioner would be a defect.

forbidden="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(doc["sessionCreation"]["forbiddenEntryPoints"]))
' "$image_json")"
# Word boundaries are what keep this honest in BOTH directions. The method the
# image actually uses, SLSCreateLoginSessionWithDataAndVisibility, has the
# forbidden one-argument SLSCreateLoginSession as a strict prefix, so a
# substring search would report the sanctioned call as a leak the moment the
# provisioner mentioned it.
forbidden_needles=()
while IFS= read -r symbol; do
  [[ -n "$symbol" ]] || continue
  forbidden_needles+=("!$symbol")
done <<<"$forbidden"
assert_code shell "$provisioner" \
  "the provisioner calls no console-taking session entry point" \
  "$(wc -l <<<"$forbidden" | tr -d ' ') symbols checked" \
  "${forbidden_needles[@]}"

# --- 6. The grants the provisioner writes are the grants the image declares --
#
# Asserted structurally rather than by reading the script's prose: the
# provisioner derives its service list from image.json, so the property to hold
# is that it reads the list from there and writes it into the system database.

assert_code shell "$provisioner" \
  "the provisioner writes the definition's grant list into the TCC database" \
  "$(json_get tcc.systemDatabase)" \
  'grantedServices' 'INSERT OR REPLACE INTO access'

granted_services="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(row["service"] for row in doc["tcc"]["grantedServices"]))
' "$image_json")"
if grep -q '^kTCCServiceAccessibility$' <<<"$granted_services"; then
  ok "Accessibility is among the pre-granted services" \
    "$(wc -l <<<"$granted_services" | tr -d ' ') services"
else
  ko "Accessibility is among the pre-granted services" "$(tr '\n' ' ' <<<"$granted_services")"
fi

# --- 7. The blanket SSH grant is revoked ------------------------------------

# The image.json half stays a plain grep: JSON has no comment syntax, so there
# is no prose in that file for a needle to hide in.
revoke_ok=1
revoke_report="$(code_check shell "$provisioner" 'revokedBlanketGrants')" || revoke_ok=0
if ((revoke_ok == 0)); then
  ko "the image revokes the base image's blanket sshd Accessibility grant" \
    "the check could not read ${provisioner#"$repo_root"/}"
elif [[ -n "$revoke_report" ]]; then
  ko "the image revokes the base image's blanket sshd Accessibility grant" "$revoke_report"
elif ! grep -qF 'sshd-keygen-wrapper' "$image_json"; then
  ko "the image revokes the base image's blanket sshd Accessibility grant" \
    "image.json names no blanket grant to revoke; without this, every SSH child inherits Accessibility and a doctor pass proves nothing"
else
  ok "the image revokes the base image's blanket sshd Accessibility grant"
fi

# --- 8. Doctor runs through launchd, not through sshd -----------------------

kickstart_ok=1
kickstart_report="$(code_check shell "$provisioner" 'launchctl kickstart')" || kickstart_ok=0
if ((kickstart_ok == 0)); then
  ko "doctor is invoked through a launchd job owned by $account_name" \
    "the check could not read ${provisioner#"$repo_root"/}"
elif [[ -n "$kickstart_report" ]] || [[ "$(json_get doctorJob.runsAs)" != "$account_name" ]]; then
  ko "doctor is invoked through a launchd job owned by $account_name" \
    "${kickstart_report:-doctorJob.runsAs is not $account_name}; TCC attributes an SSH child to sshd, so the bundle identity would never be consulted"
else
  ok "doctor is invoked through a launchd job owned by $account_name" \
    "$(json_get doctorJob.label)"
fi

# --- 9. The builder refuses other fleets' VM names --------------------------
#
# Read from the builder's code: its own header comment says "it refuses names
# that belong to other fleets (see forbidden_prefixes)", so a grep over the raw
# file stayed green with the refusal deleted.

assert_code shell "$builder" \
  "the builder refuses reserved VM-name prefixes" \
  "a build cannot land on another fleet's running VM" \
  'forbidden_prefixes' 'repro-vm-'

# --- 10. The expected features are features doctor can actually emit --------
#
# The definition's expectation list is only useful if it is written in doctor's
# vocabulary. A renamed feature key would otherwise turn the live half into an
# assertion about a string nothing produces.
#
# KNOWN GAP, recorded rather than papered over: this is the one check in this
# file that still reads raw text rather than code, because its target is Rust
# and code_check speaks shell and YAML. A feature name that survived only in a
# comment - or only in a test fixture - would satisfy it.
#
# As of this writing all five DO occur in shipping code, at doctor.rs:226, 236,
# 795, 801, 818, 820, 823 and 824. Be precise about which is which, because the
# earlier version of this note was not: :795, :801, :818, :820, :823 and :824
# are build_macos_report() (opens :782), the macOS capability table and its
# gated() pushes; :226 and :236 are build_linux_report() (opens :191), gated
# behind #[cfg(target_os = "linux")] and not macOS code at all. The check is a
# plain grep -qF over the file, so the distinction does not change what it
# matches -- but a reader trusting this note to say where macOS gets its
# features would have been misled. Two milder instances
# of the same gap are present, and are named here rather than implied away:
#
#   * `tree.read` and `tree.write` also appear bare in `//` comments, at
#     doctor.rs:252 and :254. Those cannot satisfy this check - the needle is
#     the QUOTED form `"tree.read"` and the comments write the name unquoted -
#     so it is the quoting, not the absence of comments, that makes them
#     harmless. "None in a comment" was simply not true.
#   * `"tree.read"` and `"tree.write"` do appear quoted inside `mod tests`
#     (which opens at doctor.rs:485), at :573, :612, :666 and :740, as
#     build_entry fixtures. Those WOULD satisfy the check, so a feature deleted
#     from the capability table but left behind in a test would still pass
#     here. Milder than the comment case only because a fixture name is at
#     least still compiled.
#
# Closing this properly means teaching code_check Rust - line comments, block
# comments, raw strings, char literals and `#[cfg(test)]` - and a half-parsed
# third language in a verification test is its own defect, so it is left as a
# stated gap.

expected_features="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
print("\n".join(doc["expectedDoctor"]["supportedFeatures"]))
' "$image_json")"
if [[ -f "$doctor_source" ]]; then
  unknown=""
  while IFS= read -r feature; do
    [[ -n "$feature" ]] || continue
    grep -qF "\"$feature\"" "$doctor_source" || unknown+=" $feature"
  done <<<"$expected_features"
  if [[ -z "$unknown" ]]; then
    ok "every expected feature is one the macOS doctor emits" \
      "$(wc -l <<<"$expected_features" | tr -d ' ') features"
  else
    ko "every expected feature is one the macOS doctor emits" "unknown:$unknown"
  fi
else
  ko "every expected feature is one the macOS doctor emits" "missing $doctor_source"
fi

# --- 11. the built image is a versioned artifact, not a local accident ------
#
# base.digest pins what the image is built FROM. Without an `artifact` block
# there is nothing pinning what it is built INTO, and "select the image by ID"
# degrades into "rebuild it on whatever workstation is to hand" - which is the
# dependency M0.d set out to remove.
#
# Every one of these checks guards its own exit status explicitly. This file
# runs under `set -e`, so a crashing python3 inside `x="$(python3 ...)"` would
# abort the run rather than report; and inside `$(... || true)` it would come
# back empty, which several of the patterns below would otherwise read as
# "no problems found". Neither is acceptable for a check whose whole job is to
# notice a missing file.

artifact_ok=1
artifact_report="$(python3 -c '
import json, re, sys

doc = json.load(open(sys.argv[1]))
problems = []

art = doc.get("artifact")
if not isinstance(art, dict):
    print("image.json has no artifact block")
    raise SystemExit(0)

for key in ("localName", "repository", "version"):
    if not isinstance(art.get(key), str) or not art[key]:
        problems.append("artifact.%s is missing or not a non-empty string" % key)

repo = art.get("repository", "")
if isinstance(repo, str) and repo:
    if ":" in repo.split("/")[-1]:
        problems.append("artifact.repository carries a tag (%r); the tag belongs in artifact.version" % repo)
    if repo.count("/") < 2:
        problems.append("artifact.repository %r is not <registry>/<org>/<name>" % repo)

version = art.get("version", "")
if isinstance(version, str) and not re.fullmatch(r"v\d+\.\d+\.\d+", version):
    problems.append("artifact.version %r is not vMAJOR.MINOR.PATCH" % version)

if "published" not in art:
    problems.append(
        "artifact.published is absent; it must be present and explicitly null so a "
        "consumer can tell NOTHING-PUBLISHED-YET from SOMEBODY-DELETED-THE-RECORD"
    )

print("\n".join(problems))
' "$image_json")" || artifact_ok=0
if ((artifact_ok == 0)); then
  ko "the image definition carries a published-artifact block" \
    "the check could not read $image_json"
elif [[ -z "$artifact_report" ]]; then
  ok "the image definition carries a published-artifact block" \
    "$(json_get artifact.repository):$(json_get artifact.version)"
else
  ko "the image definition carries a published-artifact block" \
    "$(tr '\n' ';' <<<"$artifact_report")"
fi

# --- 12. an unpublished artifact says so ------------------------------------
#
# This is the assertion that keeps the field honest. A placeholder tag is worse
# than an absent one: a consumer that pulls it gets a 404 at best and somebody
# else's image at worst, and the recipe *looks* like it has a published
# artifact when nothing was ever pushed. So `published` is either JSON null -
# meaning nothing has been published - or a complete record, with no middle
# ground and no empty strings.
#
# The baseDigest clause is the one with teeth over time: a published artifact
# whose baseDigest is no longer base.digest was built from a base this recipe
# has since re-pinned, so selecting it would boot a guest the definition no
# longer describes. Re-pinning the base without re-publishing fails here.

published_ok=1
published_report="$(python3 -c '
import json, re, sys

doc = json.load(open(sys.argv[1]))
art = doc.get("artifact")
if not isinstance(art, dict):
    print("no artifact block to judge")
    raise SystemExit(0)

pub = art.get("published")
if pub is None:
    print("UNPUBLISHED")
    raise SystemExit(0)

problems = []
if not isinstance(pub, dict):
    print("artifact.published is %r; it must be null or an object" % (pub,))
    raise SystemExit(0)

required = ("tag", "digest", "publishedAt", "baseDigest", "sourceCommit")
for key in required:
    value = pub.get(key)
    if not isinstance(value, str) or not value.strip():
        problems.append("published.%s is missing or empty - a partial record is a lie about a published artifact" % key)

expected_tag = "%s:%s" % (art.get("repository"), art.get("version"))
if pub.get("tag") != expected_tag:
    problems.append("published.tag %r is not repository:version (%r)" % (pub.get("tag"), expected_tag))

digest = pub.get("digest", "")
if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest or ""):
    problems.append("published.digest %r is not sha256:<64 hex>" % digest)

base_digest = doc["base"]["digest"]
if pub.get("baseDigest") != base_digest:
    problems.append(
        "published.baseDigest %r is not base.digest %r: the base was re-pinned after "
        "the artifact was published, so the artifact is stale" % (pub.get("baseDigest"), base_digest)
    )

if not re.fullmatch(r"[0-9a-f]{40}", pub.get("sourceCommit", "") or ""):
    problems.append("published.sourceCommit %r is not a full git sha" % pub.get("sourceCommit"))

if not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", pub.get("publishedAt", "") or ""):
    problems.append("published.publishedAt %r is not RFC 3339 UTC" % pub.get("publishedAt"))

print("\n".join(problems))
' "$image_json")" || published_ok=0
if ((published_ok == 0)); then
  ko "an unpublished artifact says so, and a published one is recorded in full" \
    "the check could not read $image_json"
elif [[ "$published_report" == "UNPUBLISHED" ]]; then
  ok "an unpublished artifact says so, and a published one is recorded in full" \
    "artifact.published is null - nothing has been published from this recipe yet"
elif [[ -z "$published_report" ]]; then
  ok "an unpublished artifact says so, and a published one is recorded in full" \
    "$(json_get artifact.published)"
else
  ko "an unpublished artifact says so, and a published one is recorded in full" \
    "$(tr '\n' ';' <<<"$published_report")"
fi

# --- 13. selecting the artifact instead of rebuilding it --------------------
#
# The point of publishing is that a run can pick the image up. Three properties
# make that real rather than nominal: the builder has a selection mode, it
# selects by *digest* (tart's OCI cache is keyed by manifest digest, with the
# tag a symlink into it - the tag is a label a later push can move), and it
# refuses to guess a reference while nothing has been published.
#
# `from_published=1` is in the list because the other needles do not cover the
# obvious regression: gutting the `--from-published)` case body leaves the flag
# accepted and silently inert, and leaves every other needle in place - the
# builder would then provision from the base while reporting that it selected
# the artifact. The needle is the line that actually arms the mode.

assert_code shell "$builder" \
  "the builder can select the published artifact instead of rebuilding it" \
  "--from-published clones repository@digest" \
  '--from-published)' \
  'from_published=1' \
  'artifact.published is null' \
  'pub["digest"]' \
  'baseDigest'

# --- 14. publishing goes through the audited push path ----------------------
#
# publish-base-image.sh is where the token handling lives: piped on stdin so it
# never reaches argv or the environment, with `tart logout` on an EXIT trap so a
# failed push leaves no cached credentials. A second, independent push path
# would quietly lose all of that, so the macOS-executor publisher has to
# delegate rather than reimplement.

# Naming publish-base-image.sh is not the same as calling it: the path is also
# assigned to `publisher` for an existence test, and it appears twice in this
# file's own header. So the needles are the invocation itself, and - the
# assertion this check really exists to make - the ABSENCE of a second push
# path. `tart push`/`tart login` here would mean the token had been moved into
# argv and the `tart logout` EXIT trap lost, which is exactly the loss the
# delegation is supposed to prevent and which every "does it mention
# publish-base-image.sh" needle happily tolerates.

publisher="$repo_root/scripts/publish-macos-executor-image.sh"
if [[ ! -f "$publisher" ]]; then
  ko "publishing goes through the audited push path and records what it pushed" \
    "scripts/publish-macos-executor-image.sh does not exist"
else
  assert_code shell "$publisher" \
    "publishing goes through the audited push path and records what it pushed" \
    "scripts/publish-macos-executor-image.sh" \
    'publish-base-image.sh' \
    'bash "$publisher"' \
    '--token-stdin' \
    'sourceCommit' \
    'baseDigest' \
    '--dry-run)' \
    '!tart push' \
    '!tart login'
fi

# --- 15. the definition half runs unattended --------------------------------
#
# Before the Computer-Use macOS executor workflow, no workflow in this
# repository invoked any computer-use target at all, so *neither* half of this
# suite ran in CI. This asserts the cheap half is now wired somewhere that
# needs no guest.

workflow="$repo_root/.github/workflows/computer-use-macos-executor.yml"
if [[ ! -f "$workflow" ]]; then
  ko "the definition half runs unattended in CI" \
    "no .github/workflows/computer-use-macos-executor.yml"
else
  # Read as YAML, so a `# run: just ...` left behind by a deleted step does not
  # stand in for the step.
  assert_code yaml "$workflow" \
    "the definition half runs unattended in CI" \
    "${workflow#"$repo_root"/}" \
    'just computer-use-macos-managed-executor-image'
fi

# --- 16. the live half runs where a macOS guest can actually boot -----------
#
# A workflow that can never run is worse than an honest note that it needs a
# host nobody has registered yet. GitHub-hosted macOS runners are themselves
# Virtualization.framework guests and GitHub documents that nested
# virtualization is unsupported on them; Apple's nested-virtualization support
# (macOS 15, M3+) is on VZGenericPlatformConfiguration, i.e. Linux guests, and
# tart's FAQ says the same. So the live job must name a self-hosted Apple
# Silicon runner, and the label set has to be one this repository already uses
# to run tart somewhere else - otherwise it is a label nobody answers to.

runner_ok=1
runner_report="$(py '
import pathlib, re, sys

workflow = pathlib.Path(sys.argv[1])
workflows = pathlib.Path(sys.argv[2])
problems = []

# Comments stripped on both sides. `runs-on:` in a comment was already safe
# (the regex anchors on leading whitespace, and a `#` is not whitespace), but
# the corroboration search below reads whole files, so a workflow that merely
# MENTIONS tart in a paragraph would otherwise vouch for a label set it has
# never run tart on.
text = code_of(str(workflow), "yaml")
runs_on = re.findall(r"^\s*runs-on:\s*(.+?)\s*$", text, re.M)
mac = [r for r in runs_on if "darwin" in r.lower() or "macos" in r.lower()]

if not mac:
    problems.append("no job targets a macOS runner, so the live half still never runs")

for entry in mac:
    if re.search(r"\bmacos-(latest|\d+)", entry):
        problems.append(
            "%r is a GitHub-hosted macOS runner; those cannot boot a nested macOS guest "
            "(GitHub: nested virtualization unsupported; Apple: nesting is Linux-guest only)" % entry
        )
    if "self-hosted" not in entry:
        problems.append("%r is not self-hosted" % entry)

# The label set has to be one some other workflow already drives tart with.
for entry in mac:
    labels = {tok.strip().strip("[]\"\x27") for tok in entry.split(",")}
    labels.discard("")
    corroborated = []
    for other in sorted(workflows.glob("*.yml")):
        if other.name == workflow.name:
            continue
        other_text = code_of(str(other), "yaml")
        # (?<![\w-]) matters: a plain substring search for "tart" also matches
        # "start"/"startsWith". release.yml is not full of those - it holds
        # exactly three `tart` substrings: one `# restart agent with new
        # config`, which is a YAML comment the stripper above already removes,
        # and two `startsWith(github.ref, ...)` in `if:` expressions, which are
        # code and survive. Two is enough. A bare substring search reads
        # release.yml as a workflow that drives tart and therefore corroborates
        # the `[self-hosted, nix-darwin, aarch64-darwin]` its macOS job names -
        # a label set on which tart has never run. Note that is NOT the label
        # set this workflow targets, so the bogus corroboration would not even
        # have been for the right runner; the honest corroboration comes from
        # build-and-push-ah-base-images.yml, which really does run tart, on
        # `[self-hosted, macOS, aarch64-darwin]`.
        if not re.search(r"(?<![\w-])tart\b", other_text):
            continue
        for candidate in re.findall(r"^\s*runs-on:\s*(.+?)\s*$", other_text, re.M):
            other_labels = {tok.strip().strip("[]\"\x27") for tok in candidate.split(",")}
            other_labels.discard("")
            if other_labels == labels:
                corroborated.append(other.name)
    if not corroborated:
        problems.append(
            "no other workflow runs tart on %r, so nothing shows a runner with those labels "
            "can host a macOS guest" % entry
        )

print("\n".join(problems))
' "$workflow" "$repo_root/.github/workflows")" || runner_ok=0
if [[ ! -f "$workflow" ]]; then
  ko "the live half targets a runner that can host a macOS guest" "no workflow"
elif ((runner_ok == 0)); then
  ko "the live half targets a runner that can host a macOS guest" \
    "the check could not read the workflows"
elif [[ -z "$runner_report" ]]; then
  ok "the live half targets a runner that can host a macOS guest" \
    "self-hosted Apple Silicon, corroborated by another tart workflow"
else
  ko "the live half targets a runner that can host a macOS guest" \
    "$(tr '\n' ';' <<<"$runner_report")"
fi

# --- 17. the unattended driver keeps the guest honest -----------------------
#
# The campaign's two most expensive lessons, asserted at the source. Build
# fresh, never re-provision: redeploying onto a long-lived guest produced a
# clean 26/0/0 that later reproduced as 11/1/14. And reboot exactly once: the
# run has to happen inside the executor account's FIRST console login, with
# kern.bootsessionuuid as the discriminator because kern.boottime is not
# reliable here.
#
# Every needle is the EXECUTABLE form, not the topic. The driver's own header
# names all three properties in prose, so `AH_MACOS_EXECUTOR_VM`,
# `kern.bootsessionuuid` and `last reboot` were each satisfiable by the comment
# alone - the export could be deleted outright, and every suite would fall back
# to its definition half while this check stayed green. `!kern.boottime` is the
# other half of the discriminator assertion: swapping to the value the header
# calls unreliable has to be a failure, not a silent downgrade.

driver="$repo_root/nix/vm-recipes/macos-executor/ci-macos-executor-suites.sh"
if [[ ! -f "$driver" ]]; then
  ko "the unattended driver builds fresh, reboots once and always tears down" \
    "nix/vm-recipes/macos-executor/ci-macos-executor-suites.sh does not exist"
else
  assert_code shell "$driver" \
    "the unattended driver builds fresh, reboots once and always tears down" \
    "${driver#"$repo_root"/}" \
    'export AH_MACOS_EXECUTOR_VM=' \
    'sysctl -n kern.bootsessionuuid' \
    '!kern.boottime' \
    'last reboot | grep -c' \
    'trap teardown EXIT INT TERM' \
    'tart delete "$vm_name"' \
    '--keep-running'
fi

# --- 18. every suite the driver claims to run is a real target --------------
#
# And each carries a skip allowance, which is the anti-vacuity guard for the
# whole arrangement: every live half here is gated on AH_MACOS_EXECUTOR_VM and
# skips with a stated reason without it, so a suite that stops seeing the guest
# keeps exiting 0. Without a recorded allowance, CI would go green on a run
# that measured nothing at all.

suites_ok=1
suites_report="$(py '
import pathlib, re, sys

driver = pathlib.Path(sys.argv[1])
justfile = pathlib.Path(sys.argv[2])
if not driver.exists():
    print("no driver script")
    raise SystemExit(0)

# Comments stripped first: a commented-out example table would otherwise stand
# in for the real one, and the driver would run nothing while this check
# reported five suites.
text = code_of(str(driver), "shell")
block = re.search(r"default_suites=\(\n(.*?)\n\)", text, re.S)
if not block:
    print("the driver declares no suite table")
    raise SystemExit(0)

rows = re.findall(r"\"([\w-]+)\s+(\d+)\s+(\d+)\"", block.group(1))
if not rows:
    print("the suite table is empty, so the driver would run nothing and still exit 0")
    raise SystemExit(0)

recipes = set(re.findall(r"^([A-Za-z][\w-]*)(?:\s+[^:\n]*)?:", justfile.read_text(), re.M))
problems = []
for target, min_pass, max_skip in rows:
    if target not in recipes:
        problems.append("%s is not a Justfile target" % target)
    if int(min_pass) <= 0:
        problems.append("%s has no minimum pass count, so an empty run would pass" % target)
print("\n".join(problems) if problems else "OK %d suites" % len(rows))
' "$driver" "$repo_root/Justfile")" || suites_ok=0
if ((suites_ok == 0)); then
  ko "every suite the driver runs is a real target with a skip allowance" \
    "the check could not read the driver or the Justfile"
elif [[ "$suites_report" == OK\ * ]]; then
  ok "every suite the driver runs is a real target with a skip allowance" \
    "${suites_report#OK }"
else
  ko "every suite the driver runs is a real target with a skip allowance" \
    "$(tr '\n' ';' <<<"$suites_report")"
fi

# --- the live half ----------------------------------------------------------

echo ""
echo "--- the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the agent-harbor account exists in the image"
  "the bundle is signed with the pinned identity"
  "every declared service is granted to the bundle identity"
  "no blanket sshd grant survives in the image"
  "Automation Mode needs no interactive authentication"
  "an ordinary SSH child is denied Accessibility"
  "doctor returns JSON from inside the image"
  "the signed bundle identity is reported as granted"
  "every expected feature is supported"
)

live_skip() {
  for check in "${live_checks[@]}"; do
    skipped "$check" "$1"
  done
  results
}

if [[ "$(uname -s)" != "Darwin" ]]; then
  live_skip "not macOS"
fi

vm_name="${AH_MACOS_EXECUTOR_VM:-}"
ssh_host="${AH_MACOS_EXECUTOR_SSH_HOST:-}"
if [[ -z "$ssh_host" && -n "$vm_name" ]]; then
  command -v tart >/dev/null || live_skip "tart is not installed"
  ssh_host="$(tart ip "$vm_name" --wait 120 2>/dev/null || true)"
  [[ -n "$ssh_host" ]] || live_skip "tart VM '$vm_name' is not running"
fi
if [[ -z "$ssh_host" ]]; then
  live_skip "set AH_MACOS_EXECUTOR_VM or AH_MACOS_EXECUTOR_SSH_HOST to a provisioned image"
fi
command -v sshpass >/dev/null || live_skip "sshpass is not installed"

ssh_user="${AH_MACOS_EXECUTOR_SSH_USER:-$(json_get base.adminUser)}"
ssh_password="${AH_MACOS_EXECUTOR_SSH_PASSWORD:-$ssh_user}"

# A throwaway known-hosts file: a disposable guest's host key must never be
# written into the developer's ~/.ssh/known_hosts.
known_hosts="$work_dir/known_hosts"
: >"$known_hosts"

vm() {
  sshpass -p "$ssh_password" ssh \
    -o "UserKnownHostsFile=$known_hosts" \
    -o StrictHostKeyChecking=no \
    -o IdentityAgent=none \
    -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password \
    -o LogLevel=ERROR \
    -o ConnectTimeout=20 \
    "$ssh_user@$ssh_host" "$@"
}

if vm true 2>"$work_dir/ssh.err"; then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do
    skipped "$check" "image unreachable"
  done
  results
fi

# --- account ----------------------------------------------------------------

account_uid="$(vm "dscl . -read /Users/$account_name UniqueID 2>/dev/null | awk '{print \$2}'" || true)"
if [[ -n "$account_uid" ]]; then
  ok "the agent-harbor account exists in the image" "uid=$account_uid"
else
  ko "the agent-harbor account exists in the image" "dscl found no /Users/$account_name"
fi

# --- signature --------------------------------------------------------------

#
# Two properties, and the second is the one with teeth. The requirement has to
# have the shape the definition pins (right bundle identifier, pinned to a leaf
# certificate rather than to nothing), *and* it has to be the exact requirement
# this image was provisioned with — which the provisioner recorded in its
# manifest. Checking only the shape would accept a bundle re-signed by any other
# certificate under the same identifier, which is precisely the substitution the
# grant is supposed to reject.

bundle_path="$(json_get bundle.path)"
bundle_id="$(json_get bundle.identifier)"
dr_prefix="$(json_get bundle.designatedRequirementPrefix)"
manifest_path="$(json_get manifestPath)"
designated="$(vm "codesign -d -r- '$bundle_path' 2>/dev/null | sed -n 's/^designated => //p'" || true)"
provisioned_dr="$(vm "sudo /usr/bin/python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[\"bundle\"][\"designatedRequirement\"])' '$manifest_path' 2>/dev/null" || true)"
if [[ "$designated" != "$dr_prefix"* ]]; then
  ko "the bundle is signed with the pinned identity" "designated='$designated'"
elif [[ -z "$provisioned_dr" ]]; then
  ko "the bundle is signed with the pinned identity" \
    "$manifest_path records no designated requirement to compare against"
elif [[ "$designated" != "$provisioned_dr" ]]; then
  ko "the bundle is signed with the pinned identity" \
    "re-signed since provisioning: now '$designated', manifest says '$provisioned_dr'"
else
  ok "the bundle is signed with the pinned identity" "$designated"
fi

# --- grants -----------------------------------------------------------------

tcc_db="$(json_get tcc.systemDatabase)"
rows="$(vm "sudo sqlite3 '$tcc_db' \"select service || ':' || coalesce(auth_value,-1) || ':' || coalesce(length(csreq),0) from access where client = '$bundle_id';\"" || true)"
printf '%s\n' "$rows" >"$work_dir/tcc-rows.txt"
ungranted=""
while IFS= read -r service; do
  [[ -n "$service" ]] || continue
  row="$(grep "^$service:" "$work_dir/tcc-rows.txt" || true)"
  if [[ -z "$row" ]]; then
    ungranted+=" $service(absent)"
  elif [[ "${row#*:}" != 2:* ]]; then
    ungranted+=" $service(auth_value=${row#*:})"
  elif [[ "$row" == *:0 ]]; then
    # A NULL csreq is an allow row that any binary answering to the same name
    # satisfies. The grant has to be bound to the signature, not to a string.
    ungranted+=" $service(no-csreq)"
  fi
done <<<"$granted_services"
if [[ -z "$ungranted" ]]; then
  ok "every declared service is granted to the bundle identity" \
    "$(grep -c . "$work_dir/tcc-rows.txt" | tr -d ' ') rows, all with a code requirement"
else
  ko "every declared service is granted to the bundle identity" "$ungranted"
fi

# --- the blanket grant is gone ---------------------------------------------
#
# What must not survive is an *allow* row (auth_value = 2). tccd writes back
# deny rows (auth_value = 0) of its own accord once something is refused, and a
# deny for sshd is exactly the posture this image wants, so counting rows rather
# than grants would fail on a correctly configured image.

blanket="$(vm "sudo sqlite3 '$tcc_db' \"select count(*) from access where client like '%sshd-keygen-wrapper%' and auth_value = 2;\"" || echo "?")"
if [[ "$blanket" == "0" ]]; then
  ok "no blanket sshd grant survives in the image" "deny rows are fine; allow rows are not"
else
  ko "no blanket sshd grant survives in the image" \
    "$blanket allow row(s); every SSH child would inherit Accessibility and the result below would be meaningless"
fi

# --- automation mode --------------------------------------------------------

automation_status="$(vm "$(json_get automationMode.tool) </dev/null 2>&1" || true)"
if grep -q 'DOES NOT REQUIRE user authentication' <<<"$automation_status"; then
  ok "Automation Mode needs no interactive authentication"
else
  ko "Automation Mode needs no interactive authentication" \
    "$(tr '\n' ' ' <<<"$automation_status")"
fi

# --- the anti-vacuity control ----------------------------------------------
#
# Same binary, same signature, launched as an ordinary SSH child. TCC
# attributes it to sshd, which the image no longer grants, so it must be
# denied. If this is ever granted, the positive result below has stopped
# measuring the bundle identity and the test is worthless.

bundle_exec="$(json_get bundle.executable)"
ssh_child_json="$work_dir/doctor-ssh-child.json"
vm "'$bundle_path/$bundle_exec' desktop doctor --json" >"$ssh_child_json" 2>"$work_dir/doctor-ssh-child.err" || true
ssh_child_state="$(python3 -c '
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
except Exception as exc:
    print("unreadable: %s" % exc)
    raise SystemExit(0)
for entry in doc.get("capabilities", []):
    if entry["feature"] == "accessibility-permission":
        print(entry["state"])
        raise SystemExit(0)
print("absent")
' "$ssh_child_json")"
if [[ "$ssh_child_state" == "unavailable" ]]; then
  ok "an ordinary SSH child is denied Accessibility" "state=$ssh_child_state"
else
  ko "an ordinary SSH child is denied Accessibility" \
    "state=$ssh_child_state; ambient inheritance is masking the bundle identity ($ssh_child_json)"
fi

# --- the real doctor run ----------------------------------------------------

doctor_json="$work_dir/doctor.json"
if vm /usr/local/bin/ah-executor-doctor >"$doctor_json" 2>"$work_dir/doctor.err" &&
  python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$doctor_json" 2>/dev/null; then
  host="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["host"])' "$doctor_json")"
  if [[ "$host" == "$(json_get expectedDoctor.host)" ]]; then
    ok "doctor returns JSON from inside the image" "host=$host; $doctor_json"
  else
    ko "doctor returns JSON from inside the image" "host='$host'"
  fi
else
  ko "doctor returns JSON from inside the image" \
    "$(tr '\n' ' ' <"$work_dir/doctor.err" | tail -c 400)"
  for check in "${live_checks[@]:8}"; do
    skipped "$check" "doctor produced no JSON"
  done
  results
fi

accessibility="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for entry in doc["capabilities"]:
    if entry["feature"] == "accessibility-permission":
        print("%s|%s" % (entry["state"], entry.get("details", "")))
        raise SystemExit(0)
print("absent|")
' "$doctor_json")"
if [[ "${accessibility%%|*}" == "supported" &&
  "${accessibility#*|}" == "$(json_get expectedDoctor.accessibilityDetails)" ]]; then
  ok "the signed bundle identity is reported as granted" "$accessibility"
else
  ko "the signed bundle identity is reported as granted" "$accessibility"
fi

degraded="$(python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
want = set(sys.argv[2].split(","))
states = {entry["feature"]: entry["state"] for entry in doc["capabilities"]}
bad = ["%s=%s" % (f, states.get(f, "<absent>")) for f in sorted(want) if states.get(f) != "supported"]
print(" ".join(bad))
' "$doctor_json" "$(tr '\n' ',' <<<"$expected_features" | sed 's/,$//')")"
if [[ -z "$degraded" ]]; then
  ok "every expected feature is supported" \
    "$(wc -l <<<"$expected_features" | tr -d ' ') features"
else
  ko "every expected feature is supported" "$degraded"
fi

results
