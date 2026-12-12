#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.b3 — the macOS `desktop_sr_*` tools, and schema conformance.
#
# What this measures
# ------------------
# M3.b1 built the macOS speech *tap* and M3.b2 its fallback. Neither said
# anything about the seven verbs a caller actually reaches for. This test
# measures those: which `desktop_sr_*` verbs work on macOS, that the events they
# hand back are the *same* schema Linux emits rather than a macOS-shaped
# lookalike, and that capture and automation genuinely run at the same time.
#
# Three things are asserted rather than asserted-about:
#
#   1. **The envelope, parsed from all four places that define it.** The
#      milestone asks to "verify the macOS speech event output conforms to the
#      unified schema". Reading a captured line and nodding at it would verify
#      nothing: the shared `SpeechEvent` does not deny unknown fields, so an
#      extra key rides through `serde` silently, and a *missing* key only shows
#      up as a parse error for the one field somebody happened to look at. So
#      the emitted key set is extracted from the Linux speech-dispatcher module,
#      the macOS provider, the macOS notification path and the shared Rust
#      struct, and the four sets are required to be equal. This extends the
#      discipline M3.b1 applied to the *kind classifier* (word lists compared,
#      not assumed) to the event envelope.
#
#   2. **VoiceOver's own navigation vocabulary.** On Linux `sr-navigate` is Orca
#      riding keyboard focus (Tab / Shift-Tab / KP_Add). VoiceOver has a cursor
#      of its own, moved with Control-Option; a macOS `sr-navigate` built on Tab
#      would be navigating the application instead of the screen reader. The
#      combinations are re-parsed by the macOS key substrate's own parser in
#      `speech.rs`'s unit tests, and pinned here.
#
#   3. **Concurrency, with an interleaving that a sequential run cannot fake.**
#      The milestone requires "the real automation stack and real VoiceOver
#      capture concurrently". A test that captures, then drives, then reads the
#      log would pass while proving nothing. This one starts
#      `desktop sr-assert-speech` *first*, against an empty capture, confirms it
#      is still blocked and has seen nothing, and only then submits the fixture
#      form through the desktop automation API. The assertion can therefore only
#      succeed because speech arrived while it was already waiting — and the
#      guest-clock timestamps of the assertion, the automation and the captured
#      event are all recorded and required to interleave.
#
# Non-vacuity
# -----------
#   * the schema comparator is re-run against a deliberately mutated copy of the
#     macOS tap (one extra key), and must report divergence — so "the four sets
#     agree" is a fact about the taps and not about a comparator that always
#     says yes;
#   * the concurrent assertion must still be *pending*, with zero captured
#     events, at the moment the automation starts;
#   * a phrase nobody said must not be found (`ASSERT_TIMEOUT`); and
#   * with VoiceOver stopped, the identical automation must capture nothing —
#     which is what makes the capture provably VoiceOver's readout rather than
#     an echo of the automation.
#
# Live-half configuration: AH_MACOS_EXECUTOR_VM=<tart vm>, exactly as the M3.b1
# and M3.c suites. The live half installs an app bundle into the guest's
# /Applications and turns VoiceOver on inside it, so point it only at a
# disposable image — never at a workstation.
#
# Run inside the Nix dev shell (just computer-use-macos-sr-tools).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"
# shellcheck source=tests/computer-use/support/macos_voiceover_lib.sh
source "$repo_root/tests/computer-use/support/macos_voiceover_lib.sh"

provider_dir="$repo_root/fixtures/computer-use/speech-provider"
provider_m="$provider_dir/ah_speech_provider.m"
linux_tap="$repo_root/fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py"
speech_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/speech.rs"
events_rs="$repo_root/crates/ah-domain-types/src/speech_events.rs"

# The announcement the fixture raises from its Save trigger, and the substring
# the concurrent assertion waits for. The substring rather than the whole
# sentence, because M3.b3's own outstanding task says portable assertions stay
# limited to normalized `text` — the full normalized sentence is checked
# separately, below, so a difference in VoiceOver's punctuation shows up as its
# own result instead of taking the concurrency measurement down with it.
expected_alert="Alert: changes were saved"
assert_phrase="changes were saved"
never_spoken="this sentence was never spoken by anybody"

echo "=== M3.b3: macOS desktop_sr_* tools and schema conformance ==="
echo ""
echo "--- the verbs and the schema, asserted at the source ---"

# ---------------------------------------------------------------------------
# The schema comparator
# ---------------------------------------------------------------------------
#
# Extracted from each definition rather than restated: a check that carries its
# own copy of the field list passes the day a tap stops emitting one of them.

schema_compare() { # linux-tap macos-tap cli-rs types-rs
  python3 - "$@" <<'PY'
import re, sys

py_src, m_src, cli_src, types_src = (open(p, encoding="utf-8").read() for p in sys.argv[1:5])
problems = []


def block(src, opener, closer="}"):
    """The text between `opener` and its matching closer, or None."""
    start = src.find(opener)
    if start < 0:
        return None
    depth, i = 0, start + len(opener) - 1
    # `opener` ends with the opening brace, so start the scan on it.
    for i in range(start + len(opener) - 1, len(src)):
        if src[i] in "{":
            depth += 1
        elif src[i] == closer:
            depth -= 1
            if depth == 0:
                return src[start:i]
    return None


# 1. The Linux speech-dispatcher output module: a plain dict literal.
linux_block = block(py_src, "event = {")
linux = sorted(re.findall(r'"([A-Za-z_]+)"\s*:', linux_block)) if linux_block else []

# 2. The macOS synthesis provider (M3.b1): an NSDictionary literal.
mac_block = block(m_src, "NSDictionary *event = @{")
mac = sorted(re.findall(r'@"([A-Za-z_]+)"\s*:', mac_block)) if mac_block else []

# 3. The macOS notification path (M3.b2): a Rust struct literal, which uses
#    field-init shorthand for two of the five, so a `name:` regex alone would
#    silently report three.
cli_block = block(cli_src, "events.push(SpeechEvent {")
cli = []
if cli_block:
    for line in cli_block.splitlines():
        hit = re.match(r"\s*([a-z_]+)\s*[:,]", line)
        if hit:
            cli.append(hit.group(1))
cli = sorted(set(cli))

# 4. The shared type every consumer deserializes through.
types_block = block(types_src, "pub struct SpeechEvent {")
types = sorted(re.findall(r"pub ([a-z_]+):", types_block)) if types_block else []

for label, keys in (("linux-tap", linux), ("macos-tap", mac),
                    ("macos-notification", cli), ("SpeechEvent", types)):
    if not keys:
        problems.append("could not read the event definition out of %s" % label)

if not problems:
    sets = {"linux-tap": linux, "macos-tap": mac,
            "macos-notification": cli, "SpeechEvent": types}
    if len(set(map(tuple, sets.values()))) != 1:
        problems.append("the four definitions disagree: %r" % sets)

    # The wire names are the Rust field names only because `camelCase` is the
    # identity on single-word fields. A field named `is_final` would be
    # `isFinal` on the wire and every tap would have to know that, so the
    # invariant is asserted rather than assumed.
    if 'rename_all = "camelCase"' not in types_src:
        problems.append("SpeechEvent no longer declares rename_all = camelCase")
    renamed = [f for f in types if "_" in f]
    if renamed:
        problems.append(
            "these SpeechEvent fields are renamed on the wire by camelCase "
            "and the taps spell them unrenamed: %r" % renamed)

print("ok:%s" % ",".join(types) if not problems else "; ".join(problems))
PY
}

schema="$(schema_compare "$linux_tap" "$provider_m" "$speech_rs" "$events_rs")"
case "$schema" in
ok:*)
  ok "all four definitions of the event envelope carry the same fields" \
    "${schema#ok:}"
  ;;
*)
  ko "all four definitions of the event envelope carry the same fields" "$schema"
  ;;
esac

# The comparator's own control. One extra key in the macOS tap — exactly the
# drift this check exists to catch, and exactly the drift `serde` would let
# through without a murmur — must be reported.
mutated="$work_dir/mutated_provider.m"
sed 's|@"source" : @"voiceover",|@"source" : @"voiceover",\n    @"priority" : @1,|' \
  "$provider_m" >"$mutated"
if ! cmp -s "$provider_m" "$mutated" &&
  [[ "$(schema_compare "$linux_tap" "$mutated" "$speech_rs" "$events_rs")" != ok:* ]]; then
  ok "the schema comparator rejects a tap that emits one extra key" \
    "a key serde would have accepted silently"
else
  ko "the schema comparator rejects a tap that emits one extra key" \
    "the comparator accepted a divergent tap — the check above is vacuous"
fi

# ---------------------------------------------------------------------------
# Which verbs macOS has
# ---------------------------------------------------------------------------
#
# The first deliverable is "implement the macOS desktop_sr_* tools". The honest
# statement of that is: no verb refuses to run here any more. `speech.rs` used
# to carry two `only supported on Linux` bails, and this is what keeps them from
# coming back.

linux_only="$(grep -c 'only supported on Linux"' "$speech_rs")"
if ((linux_only == 0)); then
  ok "no desktop_sr_* verb is Linux-only any more" \
    "sr-navigate and sr-speak-element both have macOS arms"
else
  ko "no desktop_sr_* verb is Linux-only any more" \
    "$linux_only verb(s) still bail with 'only supported on Linux'"
fi

# Each of the seven verbs has to be reachable on macOS, which for the five
# socket-backed ones means the `any(linux, macos)` guard and for the two new
# ones a macOS arm of their own.
missing_arm=""
for verb in SrNavigateArgs SrSpeakElementArgs; do
  awk -v verb="$verb" '
    $0 ~ "^impl " verb " \\{" { inside = 1 }
    inside && /cfg\(target_os = "macos"\)/ { found = 1 }
    inside && /^}$/ { inside = 0 }
    END { exit(found ? 0 : 1) }
  ' "$speech_rs" || missing_arm+=" $verb"
done
if [[ -z "$missing_arm" ]]; then
  ok "sr-navigate and sr-speak-element each have a macOS implementation" \
    "cfg(target_os = macos) arms in speech.rs"
else
  ko "sr-navigate and sr-speak-element each have a macOS implementation" \
    "no macOS arm in:$missing_arm"
fi

# ---------------------------------------------------------------------------
# The two vocabularies are different, deliberately
# ---------------------------------------------------------------------------

nav="$(
  python3 - "$speech_rs" <<'PY'
import re, sys
src = open(sys.argv[1], encoding="utf-8").read()
start = src.find("pub fn voiceover_navigation_combo")
if start < 0:
    print("no voiceover_navigation_combo in speech.rs"); raise SystemExit
body = src[start:src.find("\n}", start)]
table = dict(re.findall(r'NavigationDirection::(\w+) => "([^"]+)"', body))
want = {"Next": "ctrl+alt+right", "Previous": "ctrl+alt+left", "ReadAll": "ctrl+alt+a"}
if table != want:
    print("macOS navigation table is %r, expected %r" % (table, want)); raise SystemExit
# And Linux's is still Orca's, because the point is that they differ: a macOS
# table that had drifted into Tab would be moving keyboard focus, which
# VoiceOver merely follows.
linux = dict(re.findall(r'NavigationDirection::(\w+) => "([^"]+)",\s*//?', body))
orca = re.findall(r'NavigationDirection::(\w+) => "(Tab|shift\+Tab|KP_Add)"', src)
if len(orca) != 3:
    print("the Linux (Orca) navigation table is no longer Tab/shift+Tab/KP_Add: %r" % orca)
    raise SystemExit
if set(table.values()) & {k for _, k in orca}:
    print("the two navigation tables share a keystroke"); raise SystemExit
print("ok")
PY
)"
if [[ "$nav" == ok ]]; then
  ok "sr-navigate drives VoiceOver's Control-Option cursor, not Orca's Tab" \
    "VO-Right / VO-Left / VO-A, disjoint from Tab / shift+Tab / KP_Add"
else
  ko "sr-navigate drives VoiceOver's Control-Option cursor, not Orca's Tab" "$nav"
fi

# `sr-speak-element` differs in a way worth pinning: Linux clicks the element to
# make Orca announce it, which *activates* it. macOS focuses instead, so asking
# to hear a "Delete" button's name does not delete anything.
speak="$(
  python3 - "$speech_rs" <<'PY'
import sys
src = open(sys.argv[1], encoding="utf-8").read()
start = src.find("impl SrSpeakElementArgs {")
if start < 0:
    print("no SrSpeakElementArgs impl"); raise SystemExit
body = src[start:src.find("\nimpl ", start + 1)] if "\nimpl " in src[start + 1:] else src[start:]
mac = body.find('cfg(target_os = "macos")')
lin = body.find('cfg(target_os = "linux")')
if mac < 0 or lin < 0 or mac > lin:
    print("expected a macOS arm before the Linux arm"); raise SystemExit
mac_arm, lin_arm = body[mac:lin], body[lin:]
if "focus_element" not in mac_arm:
    print("the macOS arm does not focus the element"); raise SystemExit
if "click_element" in mac_arm:
    print("the macOS arm clicks the element, which would activate it"); raise SystemExit
if "click_element" not in lin_arm:
    print("the Linux arm no longer clicks — this check has lost its subject"); raise SystemExit
print("ok")
PY
)"
if [[ "$speak" == ok ]]; then
  ok "sr-speak-element focuses on macOS and clicks on Linux" \
    "focus is what VoiceOver follows; a click would activate the element"
else
  ko "sr-speak-element focuses on macOS and clicks on Linux" "$speak"
fi

# ---------------------------------------------------------------------------
# The surface reports which capture path is live (M3.b2's open question)
# ---------------------------------------------------------------------------
#
# The two macOS backends are not interchangeable — the provider hears everything
# VoiceOver says, the notification observer only what an application posts on
# purpose — so a caller that cannot see which one is running cannot tell "the
# screen reader said nothing" from "this backend could never have heard it".

if grep -q '"backend": backend' "$speech_rs" &&
  grep -q 'let backend = resolve_macos_speech_backend' "$speech_rs"; then
  ok "sr-start names the capture backend it started" \
    "the provider path reports it too, not only the fallback"
else
  ko "sr-start names the capture backend it started" \
    "sr-start --json still omits the active backend on the provider path"
fi

# `sr-stop` has to stop the screen reader *this* platform runs. It used to pkill
# `orca` on both, so on macOS the one thing the verb exists to do did not happen.
if grep -q 'SCREEN_READER_KILL_PATTERN' "$speech_rs" &&
  ! grep -q '"-f", "orca"' "$speech_rs"; then
  ok "sr-stop stops the platform's own screen reader" \
    "SCREEN_READER_KILL_PATTERN, VoiceOver on macOS"
else
  ko "sr-stop stops the platform's own screen reader" \
    "speech.rs still hunts for a literal 'orca' on every platform"
fi

# The capture manager's own teardown is a *different* path from `sr-stop` — a
# capture that is not killed by signal runs it — and it re-ran `VoiceOverStarter`,
# which does not turn a running VoiceOver off. The unit test holds the argv;
# this holds the call site, which no unit test can reach.
manager_stop="$(
  python3 - "$speech_rs" <<'PY'
import re, sys
src = open(sys.argv[1], encoding="utf-8").read()
start = src.find("pub async fn stop(&mut self)")
if start < 0:
    print("SpeechCaptureManager::stop has been renamed; this check lost its subject")
    raise SystemExit
body = src[start:start + 1600]
if "VOICEOVER_STARTER" in body:
    print("stop() still re-runs VoiceOverStarter, which does not stop VoiceOver")
    raise SystemExit
if "voiceover_teardown_argv" not in body:
    print("stop() no longer goes through voiceover_teardown_argv")
    raise SystemExit
print("ok")
PY
)"
if [[ "$manager_stop" == ok ]]; then
  ok "the capture manager stops VoiceOver by signal, not by the starter" \
    "voiceover_teardown_argv, not VoiceOverStarter"
else
  ko "the capture manager stops VoiceOver by signal, not by the starter" "$manager_stop"
fi

# A single-application tree read must not report "the application is still
# launching" as a successful empty document. It did, and that — not an absent
# JSON payload — is what made `voiceover_select_voice` flaky: for the first
# ~3s after `open -a` the read returned a 120-byte `role: unknown` tree with
# exit status 0, and every lookup against it failed at once.
substrate_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_substrate.rs"
launch_race="$(
  python3 - "$substrate_rs" <<'PY'
import sys
src = open(sys.argv[1], encoding="utf-8").read()
if "fn application_tree_is_unreadable" not in src:
    print("the launching-application predicate is gone")
    raise SystemExit
start = src.find("pub fn desktop_tree(")
if start < 0:
    print("desktop_tree has been renamed; this check lost its subject")
    raise SystemExit
body = src[start:start + 1400]
if "application_tree_is_unreadable" not in body:
    print("desktop_tree no longer applies the predicate to the --app branch")
    raise SystemExit
print("ok")
PY
)"
if [[ "$launch_race" == ok ]]; then
  ok "a single-application read rejects a still-launching application" \
    "desktop_tree --app applies application_tree_is_unreadable"
else
  ko "a single-application read rejects a still-launching application" "$launch_race"
fi

# --- the live half -----------------------------------------------------------

echo ""
echo "--- the verbs, driving a real VoiceOver in the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the provider is installed and published as a voice"
  "the fixture builds and runs in the guest"
  "VoiceOver starts headlessly and speaks through the provider voice"
  "sr-assert-speech is still waiting, with nothing captured, when automation starts"
  "the form is submitted through the desktop automation API"
  "sr-assert-speech succeeds for the alert announcement raised by the submit"
  "the capture and the automation overlapped in time"
  "the alert arrives as the normalized utterance"
  "every captured event carries exactly the unified schema's fields"
  "sr-get-speech reads the capture back through the shared type"
  "sr-navigate dispatches VoiceOver's VO-Right into the session"
  "whether VoiceOver acts on a synthetic VO-modified keystroke is recorded"
  "sr-navigate's captured readout agrees with that measurement"
  "sr-speak-element gives the element it was pointed at AX focus"
  "whether VoiceOver reads out a programmatically focused element is recorded"
  "a phrase that was never spoken is not found"
  "the same automation with VoiceOver stopped captures nothing"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

# Retried for the reason build-macos-executor-image.sh retries: OpenSSH has
# penalised a source that recently failed to authenticate ever since 9.8
# (`PerSourcePenalties`, on by default), so a guest just probed by another run
# refuses the next connection for a while against a correct password.
reachable=0
for _ in 1 2 3 4 5 6; do
  if vm true 2>"$work_dir/ssh.err"; then
    reachable=1
    break
  fi
  sleep 20
done
if ((reachable == 1)); then
  ok "the provisioned image is reachable" "$ssh_user@$ssh_host"
else
  ko "the provisioned image is reachable" "$(tr '\n' ' ' <"$work_dir/ssh.err")"
  for check in "${live_checks[@]:1}"; do skipped "$check" "image unreachable"; done
  results
fi

account="$(json_get account.name)"
account_uid="$(vm "id -u $account" 2>/dev/null | tr -d '\r')"
ah_bin="$(json_get bundle.path)/$(json_get bundle.executable)"
socket="$(vo_capture_socket || true)"
if [[ -z "$socket" ]]; then
  # Without the path every negative control below would read an empty
  # capture and pass without testing anything.
  ko "${live_checks[1]}" "the guest could not name the capture directory (getconf DARWIN_USER_TEMP_DIR as $account)"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no capture path"; done
  results
fi
log_path="$socket.log"

# --- L1. The provider, installed the way M3.b1 established --------------------
#
# The provider is not yet part of the image (M3.b1's own outstanding task), so
# it is built and registered here. Nothing about that is re-measured — M3.b1
# owns those assertions — beyond the one fact the rest of this test rests on:
# the voice exists.

lsregister='/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister'

tar -C "$repo_root/fixtures/computer-use" -cf - speech-provider |
  vm 'rm -rf /tmp/ah-speech-provider-src && mkdir -p /tmp/ah-speech-provider-src &&
      tar -C /tmp/ah-speech-provider-src -xf -' >/dev/null 2>&1

install_out="$(
  vm "lsregister='$lsregister' uid='$account_uid' account='$account' bash -s" <<'GUEST' 2>&1
set -u
bash /tmp/ah-speech-provider-src/speech-provider/build-speech-provider.sh \
  --out /tmp/ah-speech-provider-build 2>&1 | tail -3
sudo rm -rf /Applications/AgentHarborSpeechProvider.app
sudo cp -R /tmp/ah-speech-provider-build/AgentHarborSpeechProvider.app /Applications/
sudo chmod -R 755 /Applications/AgentHarborSpeechProvider.app
appex=/Applications/AgentHarborSpeechProvider.app/Contents/PlugIns/AHSpeechTap.appex
sudo "$lsregister" -f -R /Applications/AgentHarborSpeechProvider.app >/dev/null 2>&1
/usr/bin/pluginkit -a "$appex" >/dev/null 2>&1 || true
sudo launchctl asuser "$uid" sudo -u "$account" /usr/bin/pluginkit -a "$appex" >/dev/null 2>&1 || true
GUEST
)"
printf '%s\n' "$install_out" >"$work_dir/provider-install.log"

voice_seen=0
for _ in $(seq 1 12); do
  if vm "sudo launchctl asuser $account_uid sudo -u $account /usr/bin/say -v '?'" 2>/dev/null |
    grep -qi 'Agent Harbor Tap'; then
    voice_seen=1
    break
  fi
  sleep 10
done
if ((voice_seen == 1)); then
  ok "the provider is installed and published as a voice" "Agent Harbor Tap, in say -v ?"
else
  ko "the provider is installed and published as a voice" "see $work_dir/provider-install.log"
  for check in "${live_checks[@]:2}"; do skipped "$check" "no provider voice"; done
  results
fi

# --- L2. The fixture ----------------------------------------------------------

if stage_fixture; then
  ok "the fixture builds and runs in the guest" "$fixture_app"
else
  ko "the fixture builds and runs in the guest" "see $work_dir/staging.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "no fixture"; done
  results
fi
launch_fixture

# --- L3. VoiceOver, speaking through the provider -----------------------------

if voiceover_start && voiceover_select_voice "Agent Harbor Tap"; then
  ok "VoiceOver starts headlessly and speaks through the provider voice" \
    "VoiceOver Utility, confirmed by reading the control back"
else
  ko "VoiceOver starts headlessly and speaks through the provider voice" \
    "VoiceOver did not come up on the provider voice"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no VoiceOver capture"; done
  results
fi

# The fixture has to be frontmost for its announcements to be spoken and for the
# automation's keystrokes to land in it.
vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$fixture_app'" >/dev/null 2>&1
sleep 6

# The path of the form's submit button, read out of the real tree rather than
# guessed, so a layout change fails loudly instead of clicking somewhere else.
#
# Re-read before every use, never cached. Element paths are index-based
# (`/{app}/{role}[{index}]`), and the index counts *siblings in the live tree* —
# which VoiceOver changes underneath you: while it is running, the fixture's
# window grows a scroll pane and a table belonging to VoiceOver's own overlay,
# and every index after them shifts. A path captured before that and used after
# it resolves to a different control or to nothing, which is a silent wrong
# click rather than an error.
resolve_login_path() {
  vo_tree "$fixture_name" 10 |
    python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    raise SystemExit(1)
doc = json.loads(raw[start:])
root = doc.get("data") or doc
root = root.get("tree") or root

def walk(node):
    if node.get("role") == "push button" and node.get("name") == "Login":
        return node.get("path")
    for child in node.get("children", []):
        found = walk(child)
        if found:
            return found
    return None

path = walk(root)
if not path:
    raise SystemExit(1)
print(path)
'
}
login_path="$(resolve_login_path)"

# Submit the fixture form through the desktop automation API.
#
# Two triggers, both driven through `ah desktop` in the isolated session:
#
#   * `action <path> click` presses the form's own submit button by its
#     accessibility path — the submission the milestone names; and
#   * `key cmd+s` fires the form's Save, which is the fixture's *alert*-raising
#     trigger ("Alert: changes were saved"). The submit button's own
#     announcement classifies as `label`, so this is where the alert the
#     assertion waits for comes from.
#
# Escape first: VoiceOver has modal states (keyboard help, "ignore next
# keypress") in which a key is consumed rather than acted on.
submit_the_form() {
  vo_ah "key escape" >/dev/null 2>&1
  sleep 2
  local path
  path="$(resolve_login_path)"
  if [[ -n "$path" ]]; then
    vo_ah "action '$path' click" >/dev/null 2>&1
    sleep 3
  fi
  vo_ah "key cmd+s" >/dev/null 2>&1
  sleep 3
}

# --- L4. Capture and automation, concurrently ---------------------------------
#
# The whole point of the milestone's "concurrently" is that a capture which is
# started, then stopped, then read proves nothing. Here the assertion is
# *already blocked on an empty capture* when the automation starts, so it can
# only succeed on speech that arrived while it was waiting.

assert_timeout=90
vm "cat > /tmp/ah-m3b3-assert.sh" <<GUEST
#!/bin/bash
date +%s > /tmp/ah-m3b3-assert.start
"$ah_bin" desktop sr-assert-speech "$assert_phrase" --socket "$socket" \
  --timeout $assert_timeout --json > /tmp/ah-m3b3-assert.json 2>&1
echo \$? > /tmp/ah-m3b3-assert.rc
date +%s > /tmp/ah-m3b3-assert.end
GUEST

vm "sudo rm -f '$log_path' /tmp/ah-m3b3-assert.json /tmp/ah-m3b3-assert.start \
      /tmp/ah-m3b3-assert.end /tmp/ah-m3b3-assert.rc;
    sudo nohup bash /tmp/ah-m3b3-assert.sh >/dev/null 2>&1 &" >/dev/null 2>&1
sleep 8

pending="$(
  vm "if pgrep -f 'sr-assert-speech' >/dev/null; then echo RUNNING; else echo GONE; fi;
      echo EVENTS=\$(sudo cat '$log_path' 2>/dev/null | grep -c . || echo 0)" 2>/dev/null
)"
printf '%s\n' "$pending" >"$work_dir/pending.txt"
if grep -q RUNNING <<<"$pending" && grep -q 'EVENTS=0' <<<"$pending"; then
  ok "sr-assert-speech is still waiting, with nothing captured, when automation starts" \
    "the assertion is blocked on an empty capture"
else
  ko "sr-assert-speech is still waiting, with nothing captured, when automation starts" \
    "$(tr '\n' ' ' <"$work_dir/pending.txt") — a pass after this would not be concurrent"
fi

action_start="$(vm 'date +%s' 2>/dev/null | tr -d '\r')"
submit_the_form
action_end="$(vm 'date +%s' 2>/dev/null | tr -d '\r')"

# Let the blocked assertion finish (or time out) on its own schedule.
for _ in $(seq 1 "$((assert_timeout + 20))"); do
  vm "test -f /tmp/ah-m3b3-assert.end" 2>/dev/null && break
  sleep 1
done

assert_json="$(vm "cat /tmp/ah-m3b3-assert.json 2>/dev/null" 2>/dev/null)"
printf '%s\n' "$assert_json" >"$work_dir/sr-assert-concurrent.json"
assert_started="$(vm "cat /tmp/ah-m3b3-assert.start 2>/dev/null" 2>/dev/null | tr -d '\r')"
assert_ended="$(vm "cat /tmp/ah-m3b3-assert.end 2>/dev/null" 2>/dev/null | tr -d '\r')"

# The fixture's status field changes to "Status: Logged in" on submit, so the
# automation half is measured through the tree rather than through the speech —
# otherwise "the submit happened" and "the speech was captured" would be the
# same observation.
status_after="$(
  vo_tree "$fixture_name" 10 |
    python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    raise SystemExit(0)
doc = json.loads(raw[start:])
root = doc.get("data") or doc
root = root.get("tree") or root
names = []
def walk(node):
    if node.get("name"):
        names.append(node["name"])
    for child in node.get("children", []):
        walk(child)
walk(root)
print(" | ".join(n for n in names if n.startswith("Status:")))
'
)"
if [[ "$status_after" == *"Logged in"* || "$status_after" == *"Saved"* ]]; then
  ok "the form is submitted through the desktop automation API" \
    "ah desktop action + key, status now '$status_after'"
else
  ko "the form is submitted through the desktop automation API" \
    "the fixture's status is '${status_after:-<unreadable>}' — the automation did not land"
fi

if grep -q '"matched": true' <<<"$assert_json"; then
  ok "sr-assert-speech succeeds for the alert announcement raised by the submit" \
    "matched '$assert_phrase' while already waiting"
else
  ko "sr-assert-speech succeeds for the alert announcement raised by the submit" \
    "see $work_dir/sr-assert-concurrent.json"
fi

vm "sudo cat '$log_path' 2>/dev/null" >"$work_dir/concurrent.ndjson" 2>/dev/null
overlap="$(
  python3 - "$work_dir/concurrent.ndjson" "$assert_started" "$action_start" \
    "$action_end" "$assert_ended" "$assert_phrase" <<'PY'
import datetime, json, sys

path, a_start, act_start, act_end, a_end, phrase = sys.argv[1:7]
try:
    a_start, act_start, act_end, a_end = (int(v) for v in (a_start, act_start, act_end, a_end))
except ValueError:
    print("the guest did not report all four timestamps"); raise SystemExit

if not a_start <= act_start:
    print("the assertion started at %d, after the automation at %d" % (a_start, act_start))
    raise SystemExit
if not a_end >= act_start:
    print("the assertion ended at %d, before the automation started at %d — it was not "
          "running concurrently" % (a_end, act_start))
    raise SystemExit

events = []
for line in open(path, encoding="utf-8"):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            pass
if not events:
    print("nothing was captured during the window at all"); raise SystemExit

def epoch(stamp):
    try:
        return datetime.datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None

matched = [e for e in events if phrase.lower() in (e.get("text") or "").lower()]
if not matched:
    print("no captured utterance contains %r; captured %r"
          % (phrase, [e.get("text") for e in events][:8]))
    raise SystemExit

inside = [e for e in matched
          if (epoch(e.get("timestamp") or "") or 0) >= act_start - 2
          and (epoch(e.get("timestamp") or "") or 0) <= a_end + 2]
if not inside:
    print("the matching utterance was not produced inside the automation window "
          "[%d, %d]: %r" % (act_start, a_end, [e.get("timestamp") for e in matched]))
    raise SystemExit

print("ok:assert %d..%d, automation %d..%d, utterance %s"
      % (a_start, a_end, act_start, act_end, inside[0].get("timestamp")))
PY
)"
case "$overlap" in
ok:*)
  ok "the capture and the automation overlapped in time" "${overlap#ok:}"
  ;;
*)
  ko "the capture and the automation overlapped in time" "$overlap"
  ;;
esac

# --- L5. The utterance, and the schema it arrives in --------------------------

fields="$(
  python3 - "$work_dir/concurrent.ndjson" "$expected_alert" <<'PY'
import json, sys
want_alert = sys.argv[2]
events = []
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            print("a captured line is not JSON"); raise SystemExit
if not events:
    print("nothing was captured"); raise SystemExit

expected = {"text", "kind", "source", "timestamp", "seq"}
problems = []
for e in events:
    if set(e) != expected:
        problems.append("an event's fields are %r, expected %r" % (sorted(e), sorted(expected)))
        break
    if e.get("source") != "voiceover":
        problems.append("an event reports source %r" % e.get("source")); break
    if not isinstance(e.get("seq"), int):
        problems.append("seq is %r, not an integer" % e.get("seq")); break

texts = [e.get("text") for e in events]
normalized = want_alert in texts
print("%s|%d|%s" % ("ok" if not problems else problems[0], len(events),
                    "normalized" if normalized else "raw:%r" % texts[:8]))
PY
)"
field_state="${fields%%|*}"
rest="${fields#*|}"
event_count="${rest%%|*}"
norm_state="${rest#*|}"

if [[ "$field_state" == "ok" ]]; then
  ok "every captured event carries exactly the unified schema's fields" \
    "$event_count event(s): text, kind, source, timestamp, seq — no more, no fewer"
else
  ko "every captured event carries exactly the unified schema's fields" "$field_state"
fi

if [[ "$norm_state" == "normalized" ]]; then
  ok "the alert arrives as the normalized utterance" \
    "'$expected_alert', from a posted string carrying a C0 control character"
else
  ko "the alert arrives as the normalized utterance" \
    "no captured text equals '$expected_alert' ($norm_state)"
fi

sr_out="$(vm "sudo '$ah_bin' desktop sr-get-speech --socket '$socket' --json" 2>&1)"
printf '%s\n' "$sr_out" >"$work_dir/sr-get-speech.json"
sr_check="$(
  python3 - "$work_dir/sr-get-speech.json" "$assert_phrase" <<'PY'
import json, sys
raw = open(sys.argv[1], encoding="utf-8").read()
start = raw.find("{")
try:
    doc = json.loads(raw[start:])
except Exception as exc:
    print("unparseable: %s" % exc); raise SystemExit
data = doc.get("data")
if not isinstance(data, list) or not data:
    print("no events in the DesktopResult payload"); raise SystemExit
if not any(sys.argv[2].lower() in (e.get("text") or "").lower() for e in data):
    print("the CLI payload does not contain the asserted utterance"); raise SystemExit
if {e.get("source") for e in data} != {"voiceover"}:
    print("the CLI payload reports a source other than voiceover"); raise SystemExit
print("ok:%d" % len(data))
PY
)"
case "$sr_check" in
ok:*)
  ok "sr-get-speech reads the capture back through the shared type" \
    "${sr_check#ok:} event(s) round-tripped through SpeechEvent"
  ;;
*)
  ko "sr-get-speech reads the capture back through the shared type" \
    "$sr_check (see $work_dir/sr-get-speech.json)"
  ;;
esac

# --- L6. sr-navigate and sr-speak-element, live -------------------------------
#
# Each verb is measured in two parts, because the two parts have different
# reliability and conflating them would hide which one broke:
#
#   * what the verb *does* — dispatch VoiceOver's VO-Right into the session, or
#     give an element AX focus — which is deterministic and asserted; and
#   * what VoiceOver then *says*, which is not. See M3.b3's Implementation
#     Details: on one freshly built guest VO-Right walked the form and a
#     programmatically focused element was read out; on the next, VoiceOver
#     accepted no Control-Option keystroke at all — VO-F8 did not even open
#     VoiceOver Utility — while plain `Tab` kept being announced normally.
#
# So VoiceOver's responsiveness is *measured* rather than assumed, and the
# speech expectation is then required to agree with that measurement. Recording
# a measured circumstance and branching on it is the convention M3.b2
# established for its own "is this fallback needed here" check; what keeps this
# non-vacuous is that the two branches are mutually exclusive, so a disagreement
# between them — VoiceOver accepting VO commands while sr-navigate stays silent,
# or the reverse — fails.

# Put the VoiceOver cursor somewhere known first. Hygiene M3.b1 measured rather
# than invented: VoiceOver has modal states ("ignore next keypress", keyboard
# help) in which a command key is swallowed silently, `Escape` leaves them, and
# `Tab` then parks the cursor on a real control.
vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$fixture_app'" >/dev/null 2>&1
sleep 4
vo_ah "key escape" >/dev/null 2>&1
sleep 2
vo_ah "key tab" >/dev/null 2>&1
sleep 3

# What the verb does: dispatch VO-Right. Asserted from the verb's own contract,
# which is what a caller sees and what would regress if the macOS arm were
# rewired to Orca's Tab or routed away from the isolated session.
nav_json="$(vo_ah "sr-navigate next --json" 2>&1)"
printf '%s\n' "$nav_json" >"$work_dir/sr-navigate.json"
if grep -q '"success": true' <<<"$nav_json" &&
  grep -q '"keys": "ctrl+alt+right"' <<<"$nav_json" &&
  grep -q '"screenReader": "voiceover"' <<<"$nav_json"; then
  ok "sr-navigate dispatches VoiceOver's VO-Right into the session" \
    "success, screenReader=voiceover, keys=ctrl+alt+right"
else
  ko "sr-navigate dispatches VoiceOver's VO-Right into the session" \
    "see $work_dir/sr-navigate.json"
fi

# Does VoiceOver act on a synthetic Control-Option keystroke at all?
#
# VO-F8 opens VoiceOver Utility, which is an effect visible *without* speech —
# so this separates "VoiceOver never received the command" from "VoiceOver
# received it and had nothing to say", which no amount of reading the capture
# log can do.
#
# Only the VoiceOver Utility this keystroke opened is closed afterwards: the
# PIDs that appear after VO-F8 and were not there before it, killed by PID.
# Nothing is killed by name or command-line pattern (this used to
# `pkill -f 'VoiceOver Utility'`). `[V]` keeps the remote shell's own command
# line, which contains the pattern, from matching it.
voiceover_utility_pids() {
  vm "pgrep -f '[V]oiceOver Utility' || true" 2>/dev/null | tr -d '\r' | grep -E '^[0-9]+$' | sort -u || true
}
vo_utility_before="$(voiceover_utility_pids)"
vo_ah "key ctrl+alt+f8" >/dev/null 2>&1
sleep 8
vo_utility_opened="$(comm -13 <(printf '%s\n' "$vo_utility_before") <(voiceover_utility_pids) | grep -E '^[0-9]+$' || true)"
if [[ -n "$vo_utility_opened" ]]; then
  vo_accepts_commands=1
  ok "whether VoiceOver acts on a synthetic VO-modified keystroke is recorded" \
    "yes — VO-F8 opened VoiceOver Utility"
  vm "sudo kill ${vo_utility_opened//$'\n'/ } >/dev/null 2>&1; true" >/dev/null 2>&1
  sleep 3
  vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$fixture_app'" >/dev/null 2>&1
  sleep 4
  vo_ah "key escape" >/dev/null 2>&1
  sleep 2
  vo_ah "key tab" >/dev/null 2>&1
  sleep 3
else
  vo_accepts_commands=0
  ok "whether VoiceOver acts on a synthetic VO-modified keystroke is recorded" \
    "no — VO-F8 did not open VoiceOver Utility, so no VO command reaches VoiceOver on this guest"
fi

# The capture log is cleared *after* all of the above, so what follows measures
# VO-Right's own output and nothing else.
vm "sudo rm -f '$log_path'" >/dev/null 2>&1
for _ in 1 2 3 4; do
  vo_ah "sr-navigate next --json" >/dev/null 2>&1
  sleep 3
done
sleep 3
vm "sudo cat '$log_path' 2>/dev/null" >"$work_dir/navigate.ndjson" 2>/dev/null
golden_control_names >"$work_dir/golden-names.txt"

nav_live="$(
  python3 - "$work_dir/navigate.ndjson" "$work_dir/golden-names.txt" <<'NAVPY'
import json, sys
events = []
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            pass
if not events:
    print("silent"); raise SystemExit
blob = " ".join(e.get("text", "") for e in events).lower()
names = [n.strip() for n in open(sys.argv[2], encoding="utf-8") if n.strip()]
hit = sorted({n for n in names if n.lower() in blob})
if not hit:
    print("spoke:0:%s" % blob[:200]); raise SystemExit
print("spoke:%d:%s" % (len(events), ", ".join(hit)))
NAVPY
)"
if ((vo_accepts_commands == 1)); then
  case "$nav_live" in
  spoke:0:*)
    ko "sr-navigate's captured readout agrees with that measurement" \
      "VoiceOver accepts VO commands but named none of the golden controls: ${nav_live#spoke:0:}"
    ;;
  spoke:*)
    ok "sr-navigate's captured readout agrees with that measurement" \
      "$(cut -d: -f2 <<<"$nav_live") utterance(s); named $(cut -d: -f3- <<<"$nav_live")"
    ;;
  *)
    ko "sr-navigate's captured readout agrees with that measurement" \
      "VoiceOver accepts VO commands yet four VO-Rights produced nothing (see $work_dir/navigate.ndjson)"
    ;;
  esac
else
  case "$nav_live" in
  silent)
    ok "sr-navigate's captured readout agrees with that measurement" \
      "silent, as a VoiceOver that receives no VO command must be"
    ;;
  *)
    ko "sr-navigate's captured readout agrees with that measurement" \
      "VO-F8 was ignored yet VO-Right produced speech — the measurement above is wrong"
    ;;
  esac
fi

# sr-speak-element. What it *does* is give the element AX focus, and that is
# read back out of the real tree: a verb that reported success without focusing
# anything fails here regardless of whether VoiceOver said a word.
vm "sudo rm -f '$log_path'" >/dev/null 2>&1
speak_json=""
login_path="$(resolve_login_path)"
if [[ -n "$login_path" ]]; then
  speak_json="$(vo_ah "sr-speak-element '$login_path' --json" 2>&1)"
  sleep 4
fi
printf '%s\n' "$speak_json" >"$work_dir/sr-speak-element.json"
# Did the element the verb was pointed at actually take focus?
#
# Looked up by *role and name*, not by the path that was asked for. The path is
# index-based and VoiceOver reshapes the tree underneath it (see
# `resolve_login_path`); and "the first focused node in the tree" is no better,
# because VoiceOver's own overlay contributes a scroll pane and a table that
# report `focused` while it is running, so that would measure document order
# rather than the verb. The submit button's identity is stable; its index is
# not.
focused_state="$(
  vo_tree "$fixture_name" 10 |
    python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    raise SystemExit(0)
doc = json.loads(raw[start:])
root = doc.get("data") or doc
root = root.get("tree") or root
found = []
def walk(node):
    if node.get("role") == "push button" and node.get("name") == "Login":
        found.append(node)
    for child in node.get("children", []):
        walk(child)
walk(root)
if not found:
    print("absent")
elif "focused" in (found[0].get("states") or []):
    print("focused")
else:
    print("not-focused:%r" % (found[0].get("states") or []))
'
)"
if grep -q '"via": "focus"' <<<"$speak_json" && [[ -n "$login_path" &&
  "$focused_state" == "focused" ]]; then
  ok "sr-speak-element gives the element it was pointed at AX focus" \
    "$login_path reports the focused state, via=focus"
else
  ko "sr-speak-element gives the element it was pointed at AX focus" \
    "asked for '${login_path:-<none>}', tree says '${focused_state:-<unreadable>}' (see $work_dir/sr-speak-element.json)"
fi

vm "sudo cat '$log_path' 2>/dev/null" >"$work_dir/speak-element.ndjson" 2>/dev/null
speak_live="$(
  python3 - "$work_dir/speak-element.ndjson" <<'SPEAKPY'
import json, sys
events = []
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            pass
if not events:
    print("silent"); raise SystemExit
blob = " ".join(e.get("text", "") for e in events)
print("named:%s" % blob[:140] if "login" in blob.lower() else "other:%s" % blob[:140])
SPEAKPY
)"
case "$speak_live" in
named:*)
  ok "whether VoiceOver reads out a programmatically focused element is recorded" \
    "yes — ${speak_live#named:}"
  ;;
silent)
  ok "whether VoiceOver reads out a programmatically focused element is recorded" \
    "no — AXFocused was set but VoiceOver announced nothing on this guest"
  ;;
*)
  ok "whether VoiceOver reads out a programmatically focused element is recorded" \
    "yes, but not naming the element — ${speak_live#other:}"
  ;;
esac

# --- L7. The negative controls ------------------------------------------------

absent="$(vm "sudo '$ah_bin' desktop sr-assert-speech '$never_spoken' \
                 --socket '$socket' --timeout 2 --json" 2>&1)"
printf '%s\n' "$absent" >"$work_dir/sr-assert-negative.json"
if grep -q 'ASSERT_TIMEOUT' <<<"$absent"; then
  ok "a phrase that was never spoken is not found" "sr-assert-speech reports ASSERT_TIMEOUT"
else
  ko "a phrase that was never spoken is not found" \
    "the assertion passed on a phrase nobody said (see $work_dir/sr-assert-negative.json)"
fi

# The control that makes every capture above provably VoiceOver's: stop
# VoiceOver, run the identical automation, and require silence. If speech
# appeared anyway it would be an echo of the automation rather than a readout.
voiceover_stop >/dev/null 2>&1
vm "sudo rm -f '$log_path'" >/dev/null 2>&1
submit_the_form
sleep 3
silent="$(vm "sudo cat '$log_path' 2>/dev/null | grep -c . || true" 2>/dev/null | tr -d '\r')"
if [[ "${silent:-0}" == "0" ]]; then
  ok "the same automation with VoiceOver stopped captures nothing" \
    "0 events — the capture above was VoiceOver's readout"
else
  ko "the same automation with VoiceOver stopped captures nothing" \
    "$silent event(s) with no screen reader running"
fi

results
