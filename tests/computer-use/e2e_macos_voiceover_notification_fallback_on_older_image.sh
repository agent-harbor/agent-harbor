#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.b2 — the macOS notification fallback path.
#
# What this measures, and what it deliberately does not
# -----------------------------------------------------
# M3.b1's production path taps synthesis: an
# `AVSpeechSynthesisProviderAudioUnit` app extension published as a voice and
# selected as VoiceOver's primary. Everything VoiceOver says passes through it,
# because that is where the audio is made.
#
# This milestone's fallback is `NSAccessibilityAnnouncementRequestedNotification`,
# and it is a categorically smaller thing. The SDK says so in as many words
# (AppKit/NSAccessibilityConstants.h): "This notification allows an application
# to request that an announcement be made to the user by an assistive
# application such as VoiceOver." It is a request an *application posts*. It is
# not a tap on what a screen reader says: VoiceOver's own composition of
# "Username edit text" out of an element's role, title and value never exists
# as a posted string, so no observer of this notification can ever see it.
#
# So the test is scoped exactly where the milestone scoped it: trigger an
# announcement in the fixture, and require the *normalized* utterance to come
# back through the same public event schema. Nothing here claims the fallback
# reproduces the provider path's coverage, because it cannot.
#
# The "older image" question, answered rather than assumed
# -------------------------------------------------------
# The milestone says "on older managed test images where needed". Two facts
# settle what that can mean here, and the test asserts both rather than
# asserting a story:
#
#   * `AVSpeechSynthesisProviderAudioUnit` is `API_AVAILABLE(…, macos(13.0), …)`
#     while `NSAccessibilityAnnouncementRequestedNotification` is
#     `API_AVAILABLE(macos(10.7))`. That gap is the entire technical content of
#     "where needed" — below 13.0 there is no provider API to register at any
#     price. Both floors are read out of the SDK headers, not restated from
#     memory. (`AXObserverCreateWithInfoCallback` carries no availability macro
#     in the pinned SDK at all, so the notification is what dates the path; the
#     shape the implementation depends on — a callback taking a
#     `CFDictionaryRef info` — is asserted against the header instead.)
#   * The only managed macOS image this repository pins is 26.5, which is far
#     above the floor. The live half therefore *records the guest's version and
#     says plainly that the fallback is not needed there*, and then forces it
#     anyway with `--backend notification`. That is the honest shape: the
#     fallback is exercised, the "older image" claim is not fabricated.
#
# Non-vacuity
# -----------
# Four controls, because "some JSON appeared" is trivially true of a test that
# measures nothing:
#
#   * a Cmd+S with NO observer attached must capture nothing — this is what
#     makes "the observer captured it" a fact about the observer;
#   * the asserted text is the *normalized* one. The fixture posts
#     "Alert:\001  changes  were saved"; a capture that passed the bytes
#     through unchanged fails;
#   * the announcements classify into two different kinds, so a tap that
#     hardcoded one kind fails; and
#   * a phrase nobody announced must not be found by `sr-assert-speech`.
#
# And two facts that distinguish this path from M3.b1 are measured, not
# asserted from the source: VoiceOver is never started, and the M3.b1 provider
# bundle is never installed. The fallback stands on its own.
#
# Live-half configuration: AH_MACOS_EXECUTOR_VM=<tart vm>, exactly as the M3.b1
# and M3.c suites. It stages a fixture app into the guest and dispatches work
# into its GUI session, so point it only at a disposable image.
#
# Run inside the Nix dev shell (just computer-use-macos-notification-fallback).

set -uo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
# shellcheck source=tests/computer-use/support/macos_executor_lib.sh
source "$repo_root/tests/computer-use/support/macos_executor_lib.sh"

announce_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_announcements.rs"
speech_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/speech.rs"
isolated_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/macos_isolated.rs"
linux_tap="$repo_root/fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py"
provider_m="$repo_root/fixtures/computer-use/speech-provider/ah_speech_provider.m"
fixture_m="$repo_root/fixtures/computer-use/appkit/fixture.m"

# The announcement the fixture posts, and the text the schema must carry after
# normalization. They differ on purpose: see "Non-vacuity" above.
expected_alert="Alert: changes were saved"
expected_announcement="Agent Harbor announcement fallback online"
never_announced="this announcement was never posted by anybody"

echo "=== M3.b2: macOS notification fallback path ==="
echo ""
echo "--- the fallback, asserted at the source ---"

# --- 1. The capture path exists, and is selectable ---------------------------
#
# A fallback that `auto` alone can reach is untestable on every image this
# repository pins, all of which are new enough for the provider path. The
# explicit `--backend notification` is therefore part of the deliverable, not a
# testing convenience.

if [[ -f "$announce_rs" ]] &&
  grep -q 'pub fn observe_announcements' "$announce_rs" &&
  grep -q 'pub backend: String' "$speech_rs" &&
  grep -q 'fn run_notification_capture' "$speech_rs"; then
  ok "the notification capture path exists and sr-start can select it" \
    "--backend notification"
else
  ko "the notification capture path exists and sr-start can select it" \
    "missing observe_announcements, --backend or run_notification_capture"
fi

# --- 2. It is the observer variant that can actually see the text ------------
#
# `AXObserverCreate` hands its callback the observer, the element and the
# notification name and nothing else. The announcement string lives in the
# notification's userInfo, which only `AXObserverCreateWithInfoCallback`
# delivers. Swapping to the plain variant would compile, register, fire — and
# capture empty strings forever.

# Code lines only: the module comment explains *why* the plain variant is
# useless, and naming it there must not read as using it.
announce_code="$(grep -v '^[[:space:]]*//' "$announce_rs")"
if grep -q 'AXObserverCreateWithInfoCallback' <<<"$announce_code" &&
  ! grep -qE 'AXObserverCreate[[:space:]]*\(' <<<"$announce_code" &&
  grep -q 'info: CFDictionaryRef' <<<"$announce_code"; then
  ok "the observer is created with the info callback" \
    "the plain AXObserverCreate hands over no userInfo, so it cannot see kAXAnnouncementKey"
else
  ko "the observer is created with the info callback" \
    "AXObserverCreateWithInfoCallback is not the entry point used, or the callback takes no info dictionary"
fi

# --- 3. The notification and key names are CFSTR literals, so they are the
#        binding -----------------------------------------------------------
#
# `kAXAnnouncementRequestedNotification` and `kAXAnnouncementKey` are #define'd
# CFSTR macros, not exported symbols. Nothing at link time would notice a typo;
# the capture would simply never fire. The literals are compared against the
# SDK header itself where one is available.

rs_notification="$(sed -n 's/^pub const AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION: &str = "\([^"]*\)";/\1/p' "$announce_rs")"
rs_key="$(sed -n 's/^pub const AX_ANNOUNCEMENT_KEY: &str = "\([^"]*\)";/\1/p' "$announce_rs")"
if [[ "$rs_notification" == "AXAnnouncementRequested" && "$rs_key" == "AXAnnouncementKey" ]]; then
  ok "the AX notification and info-key literals are the SDK's spelling" \
    "$rs_notification / $rs_key"
else
  ko "the AX notification and info-key literals are the SDK's spelling" \
    "got '$rs_notification' / '$rs_key'"
fi

# --- 4. One schema, now across three taps ------------------------------------
#
# M3.b1 compared the Linux module's classifier with the macOS provider's. This
# path adds a third implementation, in Rust, and the same utterance has to
# classify the same way through all three or the "same public event schema"
# claim the milestone makes is not true.

parity="$(
  python3 - "$linux_tap" "$provider_m" "$announce_rs" <<'PY'
import re, sys

py_src, m_src, rs_src = (open(p).read() for p in sys.argv[1:4])

py_rules = re.findall(
    r'if any\(w in lower for w in \[([^\]]*)\]\):\s*\n\s*return "([a-z_]+)"', py_src)
py = [(kind, sorted(re.findall(r'"([^"]*)"', words))) for words, kind in py_rules]

m_rules = re.findall(
    r'if \(has\(@\[([^\]]*)\]\)\) \{\s*\n\s*return @"([a-z_]+)";', m_src)
m = [(kind, sorted(re.findall(r'@"([^"]*)"', words))) for words, kind in m_rules]

# Rust: `if has(&["a", "b"]) {\n  return SpeechEventKind::Kind;\n}`
rs_rules = re.findall(
    r'if has\(&\[([^\]]*)\]\) \{\s*\n\s*return SpeechEventKind::(\w+);', rs_src)
rs = [(kind.lower(), sorted(re.findall(r'"([^"]*)"', words))) for words, kind in rs_rules]

if not py or not m or not rs:
    print("unreadable:py=%d m=%d rs=%d" % (len(py), len(m), len(rs)))
elif py == m == rs:
    print("identical:%d" % len(py))
else:
    print("divergent: linux=%r macos-provider=%r macos-notification=%r" % (py, m, rs))
PY
)"
case "$parity" in
identical:*)
  ok "all three taps classify kinds with the same rules, in the same order" \
    "${parity#identical:} rules, word for word, across Python, Objective-C and Rust"
  ;;
*)
  ko "all three taps classify kinds with the same rules, in the same order" "$parity"
  ;;
esac

# --- 5. The fixture posts a real announcement --------------------------------
#
# Both userInfo keys are checked because NSAccessibilityPriorityKey is
# *required* for this notification, not optional
# (NSAccessibilityConstants.h), and the element has to be the application
# element, which is what the observer registers on.

if grep -q 'NSAccessibilityPostNotificationWithUserInfo' "$fixture_m" &&
  grep -q 'NSAccessibilityAnnouncementRequestedNotification' "$fixture_m" &&
  grep -q 'NSAccessibilityAnnouncementKey' "$fixture_m" &&
  grep -q 'NSAccessibilityPriorityKey' "$fixture_m" &&
  grep -q 'NSApplication.sharedApplication,' "$fixture_m"; then
  ok "the fixture posts an announcement on the application element" \
    "announcement + priority keys, as the SDK requires"
else
  ko "the fixture posts an announcement on the application element" \
    "fixture.m does not post NSAccessibilityAnnouncementRequestedNotification correctly"
fi

# --- 6. The asserted text is a normalization, not an echo --------------------
#
# The whole phrase "the expected normalized utterance is still observed" is
# only meaningful if normalization has something to do. The fixture's alert
# announcement carries a C0 control character and doubled spaces; if somebody
# tidies the literal, this check fails and the live assertion silently becomes
# an identity.

posted_alert="$(sed -n 's/.*\[self announce:@"\(Alert:[^"]*\)"\];.*/\1/p' "$fixture_m")"
if [[ -n "$posted_alert" && "$posted_alert" != "$expected_alert" &&
  "$posted_alert" == *'\001'* ]]; then
  ok "the posted announcement needs normalizing to reach the asserted text" \
    "posted '$posted_alert' vs asserted '$expected_alert'"
else
  ko "the posted announcement needs normalizing to reach the asserted text" \
    "posted '${posted_alert:-<none>}' — the live assertion would be an identity"
fi

# --- 7. The dispatched leg is pinned to the fallback -------------------------
#
# The inner leg re-resolves the backend on the guest. On an image where the
# provider path is available, an `auto` in the dispatched argv would send it
# down the M3.b1 path and quietly turn this into a retest of M3.b1.

if grep -A6 'fn sr_start_notification_argv' "$isolated_rs" | grep -q '"notification"'; then
  ok "the dispatched capture spells out --backend notification" \
    "auto would re-resolve to the provider path inside the guest"
else
  ko "the dispatched capture spells out --backend notification" \
    "sr_start_notification_argv does not pin the backend"
fi

# --- 8. The version floor is the SDK's, not a number somebody liked ----------
#
# macOS-only: it reads the two availability annotations out of the installed
# SDK headers and requires the constant in speech.rs to agree with the provider
# one. This is the check that would fail the day Apple back-deploys the
# provider API, or the day somebody "rounds" the floor.

floor_check="the provider floor matches the SDK availability annotations"
callback_check="the SDK's info callback is the only one carrying a userInfo dictionary"
if [[ "$(uname -s)" != "Darwin" ]]; then
  skipped "$floor_check" "needs the macOS SDK headers"
  skipped "$callback_check" "needs the macOS SDK headers"
else
  sdk="$(xcrun --sdk macosx --show-sdk-path 2>/dev/null ||
    echo /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk)"
  provider_hdr="$sdk/System/Library/Frameworks/AVFAudio.framework/Headers/AVSpeechSynthesisProvider.h"
  appkit_hdr="$sdk/System/Library/Frameworks/AppKit.framework/Headers/NSAccessibilityConstants.h"
  ax_hdr="$sdk/System/Library/Frameworks/ApplicationServices.framework/Versions/A/Frameworks/HIServices.framework/Headers/AXUIElement.h"

  # The annotation sits on the line *above* the @interface.
  provider_floor="$(grep -B3 '@interface AVSpeechSynthesisProviderAudioUnit' "$provider_hdr" 2>/dev/null |
    sed -n 's/.*macos(\([0-9][0-9.]*\)).*/\1/p' | head -1)"
  announce_floor="$(grep -A1 'NSAccessibilityAnnouncementRequestedNotification' "$appkit_hdr" 2>/dev/null |
    sed -n 's/.*macos(\([0-9][0-9.]*\)).*/\1/p' | head -1)"
  rs_floor="$(sed -n 's/^pub const MACOS_PROVIDER_MIN_VERSION: (u32, u32) = (\([0-9]*\), \([0-9]*\));/\1.\2/p' "$speech_rs")"

  if [[ "$provider_floor" == "13.0" && "$rs_floor" == "13.0" &&
    "$announce_floor" == "10.7" ]]; then
    ok "$floor_check" \
      "provider macos($provider_floor) vs announcement macos($announce_floor) — the gap is the fallback's whole reason to exist"
  else
    ko "$floor_check" \
      "SDK ($sdk) says provider=${provider_floor:-?} announcement=${announce_floor:-?}; speech.rs says ${rs_floor:-?}"
  fi

  # The info-callback typedef is the SDK fact the implementation choice rests
  # on: it is the only observer callback shape that carries a userInfo
  # dictionary at all. Neither observer entry point is annotated with an
  # availability macro in this SDK, so the *notification's* macos(10.7) above
  # is what dates the path.
  if grep -q 'AXObserverCallbackWithInfo)(.*CFDictionaryRef info' "$ax_hdr" 2>/dev/null; then
    ok "$callback_check" \
      "AXObserverCallbackWithInfo takes CFDictionaryRef info; AXObserverCallback does not"
  else
    ko "$callback_check" \
      "AXObserverCallbackWithInfo no longer has the shape this path depends on"
  fi
fi

# --- the live half -----------------------------------------------------------

echo ""
echo "--- the fallback, inside the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the guest is recorded as needing the fallback, or not"
  "the M3.b1 provider path is absent from this guest"
  "the fixture builds and runs in the guest"
  "an announcement with no observer attached captures nothing"
  "the notification capture observes the fixture's announcements"
  "the expected normalized utterance is observed"
  "the announcements classify into more than one kind"
  "ah desktop sr-get-speech reads the capture through the shared schema"
  "a phrase that was never announced is not found"
  "an observer attached to another application captures nothing"
  "the fallback captured without VoiceOver ever running"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

# Retried for the reason build-macos-executor-image.sh retries: OpenSSH has
# penalised a source that recently failed to authenticate ever since 9.8
# (`PerSourcePenalties`, on by default).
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

# --- L1. Does this image need the fallback at all? ---------------------------
#
# The milestone's own question, answered with the guest's own `sw_vers` rather
# than with a claim. This check passes either way — what it must not do is stay
# silent, because "we ran the fallback" and "the fallback was necessary" are
# different statements and only one of them is true here.

guest_version="$(vm '/usr/bin/sw_vers -productVersion' 2>/dev/null | tr -d '\r')"
guest_build="$(vm '/usr/bin/sw_vers -buildVersion' 2>/dev/null | tr -d '\r')"
needed="$(python3 -c '
import sys
raw = sys.argv[1].split(".")
try:
    major, minor = int(raw[0]), int(raw[1]) if len(raw) > 1 else 0
except (ValueError, IndexError):
    print("unknown"); raise SystemExit
print("needed" if (major, minor) < (13, 0) else "not-needed")' "$guest_version")"
case "$needed" in
not-needed)
  ok "the guest is recorded as needing the fallback, or not" \
    "macOS $guest_version/$guest_build is above the macos(13.0) provider floor: the fallback is NOT needed here and is being forced"
  ;;
needed)
  ok "the guest is recorded as needing the fallback, or not" \
    "macOS $guest_version/$guest_build is below the macos(13.0) provider floor: the fallback is the only path here"
  ;;
*)
  ko "the guest is recorded as needing the fallback, or not" \
    "could not read the guest's productVersion (got '${guest_version:-<none>}')"
  ;;
esac

# --- L2. The provider path really is out of the picture ----------------------
#
# "Disable the custom speech provider path" is in the milestone's own test
# description. Here it is not disabled, it was never installed: this is a
# freshly built guest that M3.b1 has not touched. Asserted rather than assumed,
# because a capture on a guest that still had the provider voice registered
# would prove nothing about the fallback.

provider_state="$(
  vm "uid='$account_uid' account='$account' bash -s" <<'GUEST' 2>&1
ls -d /Applications/AgentHarborSpeechProvider.app 2>/dev/null && echo AH-PROVIDER-APP-PRESENT
sudo launchctl asuser "$uid" sudo -u "$account" /usr/bin/pluginkit -m -p com.apple.AudioUnit-Speech 2>/dev/null |
  grep -q dev.agentharbor && echo AH-PROVIDER-EXT-REGISTERED
sudo launchctl asuser "$uid" sudo -u "$account" /usr/bin/say -v '?' 2>/dev/null |
  grep -q 'Agent Harbor Tap' && echo AH-PROVIDER-VOICE-PUBLISHED
echo AH-PROVIDER-PROBE-DONE
GUEST
)"
printf '%s\n' "$provider_state" >"$work_dir/provider-absence.log"
if grep -q AH-PROVIDER-PROBE-DONE <<<"$provider_state" &&
  ! grep -q 'AH-PROVIDER-APP-PRESENT\|AH-PROVIDER-EXT-REGISTERED\|AH-PROVIDER-VOICE-PUBLISHED' <<<"$provider_state"; then
  ok "the M3.b1 provider path is absent from this guest" \
    "no provider bundle, no registered extension, no published voice"
else
  ko "the M3.b1 provider path is absent from this guest" \
    "see $work_dir/provider-absence.log — a capture here would not be the fallback's"
  for check in "${live_checks[@]:3}"; do skipped "$check" "the provider path is live on this guest"; done
  results
fi

# --- L3. The fixture, with its announcements ---------------------------------

if stage_fixture; then
  ok "the fixture builds and runs in the guest" "$fixture_app"
else
  ko "the fixture builds and runs in the guest" "see $work_dir/staging.log"
  for check in "${live_checks[@]:4}"; do skipped "$check" "no fixture"; done
  results
fi
launch_fixture

socket="/tmp/ah-speech-voiceover.sock"
log_path="$socket.log"

# Trigger both announcement sites: Cmd+S posts two (two different kinds, one
# needing normalization) and the Login button posts a third. Two independent
# triggers, so a single flaky keystroke cannot read as "the observer saw
# nothing".
trigger_announcements() {
  vm "sudo /usr/local/bin/ah-isolated desktop key cmd+s" >/dev/null 2>&1
  sleep 2
  local point
  point="$(
    vm "sudo /usr/local/bin/ah-isolated desktop tree --app '$fixture_name' --max-depth 8 --json" 2>/dev/null |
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
        return node.get("bounds")
    for child in node.get("children", []):
        found = walk(child)
        if found:
            return found
    return None
b = walk(root)
if not b:
    raise SystemExit(1)
print(int(b[0] + b[2] / 2), int(b[1] + b[3] / 2))
'
  )" || return 0
  # shellcheck disable=SC2086
  vm "sudo /usr/local/bin/ah-isolated desktop click $point" >/dev/null 2>&1
}

# --- L4. The negative control, first ------------------------------------------
#
# Fire every trigger with no observer attached. Whatever the capture log holds
# after this is the floor that the real capture has to rise above; if the
# announcements landed in it anyway, the observer would not be what captured
# them and every check below would be vacuous.

vm "sudo rm -f '$log_path'" >/dev/null 2>&1
trigger_announcements
sleep 4
control_lines="$(vm "wc -l < '$log_path' 2>/dev/null || echo 0" 2>/dev/null | tr -d ' \r')"
if [[ "${control_lines:-0}" == "0" ]]; then
  ok "an announcement with no observer attached captures nothing" \
    "the capture log is empty until the observer runs"
else
  ko "an announcement with no observer attached captures nothing" \
    "$control_lines line(s) appeared without an observer — the capture is not the observer's"
fi

# --- L5. The capture ----------------------------------------------------------
#
# The observer has to be running while the announcements are posted, so
# `sr-start` goes into the background over its own SSH channel and the triggers
# follow once it is up. It runs through `ah-isolated` because an AX observer
# needs the Accessibility grant, and on this image that grant belongs to the
# signed bundle identity — a process attributed to sshd gets
# kAXErrorAPIDisabled.

vm "sudo rm -f '$log_path'" >/dev/null 2>&1
vm "sudo /usr/local/bin/ah-isolated desktop sr-start --backend notification \
      --app '$fixture_name' --duration 45 --socket '$socket' --json" \
  >"$work_dir/sr-start.json" 2>"$work_dir/sr-start.err" &
capture_pid=$!

sleep 15
trigger_announcements
sleep 5
trigger_announcements

wait "$capture_pid"
capture_status=$?

ndjson="$(vm "cat '$log_path' 2>/dev/null")"
printf '%s\n' "$ndjson" >"$work_dir/fallback.ndjson"

if [[ -n "$(tr -d '[:space:]' <<<"$ndjson")" ]]; then
  ok "the notification capture observes the fixture's announcements" \
    "$(grep -c . <<<"$ndjson") event(s) via kAXAnnouncementRequestedNotification"
else
  ko "the notification capture observes the fixture's announcements" \
    "nothing captured (sr-start exit $capture_status); see $work_dir/sr-start.json and .err"
  for check in "${live_checks[@]:6}"; do skipped "$check" "no capture"; done
  results
fi

# --- L6/L7. The normalized utterance, and more than one kind -----------------

fields="$(
  python3 - "$work_dir/fallback.ndjson" "$expected_alert" "$expected_announcement" <<'PY'
import json, sys

want_alert, want_announcement = sys.argv[2], sys.argv[3]
events = []
for line in open(sys.argv[1]):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            pass

problems = []
for e in events:
    for key in ("text", "kind", "source", "timestamp", "seq"):
        if key not in e:
            problems.append("event %r has no %s" % (e, key))
    if e.get("source") != "voiceover":
        problems.append("source is %r, expected 'voiceover'" % e.get("source"))
    text = e.get("text") or ""
    if any(ord(c) < 0x20 for c in text):
        problems.append("a captured text still carries a control character: %r" % text)
    if "  " in text:
        problems.append("a captured text still carries a doubled space: %r" % text)

texts = {e.get("text") for e in events}
if want_alert not in texts:
    problems.append("the normalized alert %r was not observed; got %r"
                    % (want_alert, sorted(texts)))
if want_announcement not in texts:
    problems.append("the announcement %r was not observed; got %r"
                    % (want_announcement, sorted(texts)))

kinds = {e.get("kind") for e in events if e.get("text") in (want_alert, want_announcement)}
print("ok:%d:%s" % (len(kinds), ",".join(sorted(k for k in kinds if k)))
      if not problems else "; ".join(problems))
PY
)"
case "$fields" in
ok:*)
  ok "the expected normalized utterance is observed" \
    "'$expected_alert', normalized from the posted bytes, with source=voiceover"
  ;;
*)
  ko "the expected normalized utterance is observed" "$fields"
  ;;
esac

case "$fields" in
ok:1:*)
  ko "the announcements classify into more than one kind" \
    "everything landed in '${fields#ok:1:}' — a hardcoded kind would pass this capture"
  ;;
ok:*)
  ok "the announcements classify into more than one kind" \
    "${fields#ok:}"
  ;;
*)
  skipped "the announcements classify into more than one kind" "the field check failed first"
  ;;
esac

# --- L8. Through the shared type ---------------------------------------------
#
# `sr-get-speech --json` deserializes every line into
# `ah_domain_types::speech_events::SpeechEvent` before re-emitting it, so an
# event shape peculiar to this path would fail to parse rather than pass
# through. This is what ties the fallback to the *same* public schema rather
# than to a compatible-looking one.

sr_out="$(vm "sudo '$ah_bin' desktop sr-get-speech --socket '$socket' --json" 2>&1)"
printf '%s\n' "$sr_out" >"$work_dir/sr-get-speech.json"
sr_check="$(
  python3 - "$work_dir/sr-get-speech.json" "$expected_alert" <<'PY'
import json, sys
raw = open(sys.argv[1]).read()
start = raw.find("{")
try:
    doc = json.loads(raw[start:])
except Exception as exc:
    print("unparseable: %s" % exc); raise SystemExit
data = doc.get("data")
if not isinstance(data, list) or not data:
    print("no events in the DesktopResult payload"); raise SystemExit
if sys.argv[2] not in {e.get("text") for e in data}:
    print("the CLI payload does not contain the normalized announcement"); raise SystemExit
if {e.get("source") for e in data} != {"voiceover"}:
    print("the CLI payload reports a source other than voiceover"); raise SystemExit
print("ok:%d" % len(data))
PY
)"
case "$sr_check" in
ok:*)
  ok "ah desktop sr-get-speech reads the capture through the shared schema" \
    "${sr_check#ok:} event(s) round-tripped through SpeechEvent"
  ;;
*)
  ko "ah desktop sr-get-speech reads the capture through the shared schema" \
    "$sr_check (see $work_dir/sr-get-speech.json)"
  ;;
esac

# --- L9. The other negative control ------------------------------------------

absent="$(vm "sudo '$ah_bin' desktop sr-assert-speech '$never_announced' \
                --socket '$socket' --timeout 2 --json" 2>&1)"
printf '%s\n' "$absent" >"$work_dir/sr-assert-negative.json"
if grep -q 'ASSERT_TIMEOUT' <<<"$absent"; then
  ok "a phrase that was never announced is not found" \
    "sr-assert-speech reports ASSERT_TIMEOUT"
else
  ko "a phrase that was never announced is not found" \
    "the assertion passed on a phrase nobody announced (see $work_dir/sr-assert-negative.json)"
fi

# --- L10. The sharpest control: the same run, aimed elsewhere ----------------
#
# Everything above would still pass if the events had come from somewhere other
# than this observer — a stale log, an ambient system tap, the CLI inventing
# them. So the *identical* capture is run again with the observer attached to a
# different application while the fixture's announcements are triggered exactly
# as before. AX notification delivery is per-process, so the correct answer is
# zero; anything else means the capture is not the observer's.

vm "sudo rm -f '$log_path'" >/dev/null 2>&1
vm "sudo /usr/local/bin/ah-isolated desktop sr-start --backend notification \
      --app Finder --duration 25 --socket '$socket' --json" \
  >"$work_dir/sr-start-elsewhere.json" 2>"$work_dir/sr-start-elsewhere.err" &
elsewhere_pid=$!
sleep 12
trigger_announcements
wait "$elsewhere_pid"

elsewhere_lines="$(vm "wc -l < '$log_path' 2>/dev/null || echo 0" 2>/dev/null | tr -d ' \r')"
if [[ "${elsewhere_lines:-0}" == "0" ]]; then
  ok "an observer attached to another application captures nothing" \
    "the same triggers, an observer on Finder: 0 events — delivery is per-process"
else
  ko "an observer attached to another application captures nothing" \
    "$elsewhere_lines event(s) arrived at an observer that was not watching the fixture"
fi

# --- L11. And it needed no screen reader --------------------------------------
#
# The sharpest practical difference between the two macOS paths, and the reason
# the fallback is worth having beyond the version floor: the provider path only
# produces anything while VoiceOver is running and pointed at the provider
# voice, whereas an announcement notification is posted whether or not any
# assistive application is listening. Measured, because it is easy to assume
# and easy to be wrong about.

if vm 'pgrep -f "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver" >/dev/null' 2>/dev/null; then
  ko "the fallback captured without VoiceOver ever running" \
    "VoiceOver is running in the guest, so the capture's independence is unproven"
else
  ok "the fallback captured without VoiceOver ever running" \
    "no VoiceOver process: the announcement notification is posted regardless of listeners"
fi

results
