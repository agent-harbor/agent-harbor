#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3.b1 — the macOS custom speech synthesis provider.
#
# What this measures
# ------------------
# The Linux speech tap (M2.g1) is a speech-dispatcher output module: it sits
# where the speech would be synthesised and streams normalized NDJSON. The
# macOS analogue is a *speech synthesis provider*, and the milestone's premise
# was that this is an `SFSpeechSynthesisProvider`. It is not: `Speech.framework`
# ships only the recognition API. The synthesis-provider API is
# `AVSpeechSynthesisProviderAudioUnit` in AVFAudio, packaged as an app
# extension under the `com.apple.AudioUnit-Speech` extension point.
#
# The open question this test exists to answer was whether such an extension
# can be built and registered on the managed executor image, which ships
# Command Line Tools only and no Xcode -- the same gap that confines Appium
# Mac2 there. The answer is yes, and the live half proves it end to end: the
# extension is compiled with `clang`, ad-hoc signed with `codesign`,
# registered with `pluginkit`, published as a system voice, and then *driven
# by a real synthesis request* whose text comes back out as NDJSON in the
# schema Linux already uses.
#
# The source half runs everywhere, including Linux CI, and pins down the
# things a future edit could silently break: the extension point identifier,
# the audio component type, the sandbox entitlement pkd insists on, and the
# byte-for-byte agreement between the two platforms' kind classifiers.
#
# Non-vacuity
# -----------
# Three controls, because "an extension registered and some JSON appeared" is
# trivially true of a test that measures nothing:
#
#   * the same extension re-signed WITHOUT the sandbox entitlement must be
#     *refused* by pkd, which is what makes "it registered" a fact about this
#     bundle rather than about pluginkit accepting anything;
#   * a phrase that was never synthesised must NOT be found by
#     `ah desktop sr-assert-speech`; and
#   * the three phrases are chosen to classify as three *different* kinds, so
#     a tap that hardcoded one kind would fail.
#
# Live-half configuration: AH_MACOS_EXECUTOR_VM=<tart vm>, exactly as the M3.c
# suite (see e2e_macos_isolated_session_cli_and_mcp_contract_match.sh). The
# live half installs an app bundle into the guest's /Applications and
# registers a system voice, so point it only at a disposable image.
#
# Run inside the Nix dev shell (just computer-use-macos-speech-provider).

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
linux_tap="$repo_root/fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py"
speech_rs="$repo_root/crates/ah-cli/src/use_cmd/desktop/speech.rs"
events_rs="$repo_root/crates/ah-domain-types/src/speech_events.rs"

echo "=== M3.b1: macOS custom speech synthesis provider ==="
echo ""
echo "--- the provider, asserted at the source ---"

# --- 1. The pieces exist -----------------------------------------------------

missing=""
for f in ah_speech_provider.m ah_speech_provider_host.m Extension-Info.plist \
  Extension.entitlements Host-Info.plist build-speech-provider.sh; do
  [[ -f "$provider_dir/$f" ]] || missing+=" $f"
done
if [[ -z "$missing" ]]; then
  ok "the speech provider sources are present" "fixtures/computer-use/speech-provider"
else
  ko "the speech provider sources are present" "missing:$missing"
fi

# --- 2. It is the extension point the system actually indexes ----------------
#
# `com.apple.AudioUnit-Speech` appears in no SDK header. It was read off
# Apple's own MacinTalkAUSP.appex, so it is exactly the kind of value that
# would rot unnoticed.

ext_plist="$provider_dir/Extension-Info.plist"
ext_point="$(tr -d '\n' <"$ext_plist" 2>/dev/null |
  sed -n 's/.*<key>NSExtensionPointIdentifier<\/key>[[:space:]]*<string>\([^<]*\)<\/string>.*/\1/p')"
if [[ "$ext_point" == "com.apple.AudioUnit-Speech" ]]; then
  ok "the extension declares the AudioUnit-Speech extension point" "$ext_point"
else
  ko "the extension declares the AudioUnit-Speech extension point" \
    "got '${ext_point:-<none>}'"
fi

if grep -q '<string>ausp</string>' "$ext_plist" 2>/dev/null &&
  grep -q '<string>Synthesizer</string>' "$ext_plist" 2>/dev/null; then
  ok "the audio component is type ausp tagged Synthesizer" "audiocomponentd indexes on both"
else
  ko "the audio component is type ausp tagged Synthesizer" "not declared in Extension-Info.plist"
fi

# --- 3. The sandbox entitlement is present -----------------------------------
#
# pkd refuses an unsandboxed plug-in outright ("plug-ins must be sandboxed").
# Dropping this key does not degrade the provider, it un-registers it, so the
# key is asserted here as well as exercised by the live control below.

#
# No temporary exception either: the capture lives in the sandbox's own
# temporary directory, which needs none, and an exception would open
# everything else of the user's under its path to the extension (SEC-518).

ent="$provider_dir/Extension.entitlements"
if grep -q 'com.apple.security.app-sandbox' "$ent" 2>/dev/null &&
  ! grep -q 'com.apple.security.temporary-exception' "$ent" 2>/dev/null; then
  ok "the extension is signed sandboxed with no file exception" \
    "app-sandbox; the capture is in the sandbox's own temporary directory"
else
  ko "the extension is signed sandboxed with no file exception" \
    "missing app-sandbox, or a temporary exception in Extension.entitlements"
fi

# --- 4. No Xcode is involved in the build ------------------------------------
#
# The whole point of writing the provider in Objective-C rather than Swift and
# assembling the bundle by hand is that the managed image has no Xcode. A
# stray `xcodebuild` would make the build silently undeployable there.

builder="$provider_dir/build-speech-provider.sh"
# Only executable lines: the header explains *why* there is no xcodebuild.
builder_code="$(grep -v '^[[:space:]]*#' "$builder" 2>/dev/null)"
if grep -q 'clang ' <<<"$builder_code" && grep -q 'codesign ' <<<"$builder_code" &&
  ! grep -q 'xcodebuild' <<<"$builder_code" && ! grep -q 'xcodeproj' <<<"$builder_code"; then
  ok "the provider builds with clang and codesign alone" "no xcodebuild, no .xcodeproj"
else
  ko "the provider builds with clang and codesign alone" \
    "build-speech-provider.sh now reaches for an Xcode toolchain"
fi

# --- 5. One schema across both platforms -------------------------------------
#
# M3.b3 asserts a single normalized event schema. That only holds if the two
# taps classify identically, so the word lists are compared rather than
# assumed. This is the check that fails the day somebody "improves" one side.

parity="$(
  python3 - "$linux_tap" "$provider_dir/ah_speech_provider.m" <<'PY'
import re, sys

py_src = open(sys.argv[1]).read()
m_src = open(sys.argv[2]).read()

# Linux: `if any(w in lower for w in [...]): return "kind"`
py_rules = re.findall(
    r'if any\(w in lower for w in \[([^\]]*)\]\):\s*\n\s*return "([a-z_]+)"', py_src)
py = [(kind, sorted(re.findall(r'"([^"]*)"', words))) for words, kind in py_rules]

# macOS: `if (has(@[ @"a", @"b" ])) { return @"kind"; }`
m_rules = re.findall(
    r'if \(has\(@\[([^\]]*)\]\)\) \{\s*\n\s*return @"([a-z_]+)";', m_src)
m = [(kind, sorted(re.findall(r'@"([^"]*)"', words))) for words, kind in m_rules]

if not py or not m:
    print("unreadable")
elif py == m:
    print("identical:%d" % len(py))
else:
    print("divergent:%r vs %r" % (py, m))
PY
)"
case "$parity" in
identical:*)
  ok "both taps classify kinds with the same rules, in the same order" \
    "${parity#identical:} rules, word for word"
  ;;
unreadable)
  ko "both taps classify kinds with the same rules, in the same order" \
    "could not read the classifier out of one of the taps"
  ;;
*)
  ko "both taps classify kinds with the same rules, in the same order" "$parity"
  ;;
esac

# Every kind either tap can emit must be a variant of the shared Rust enum.
kinds_ok=1
for kind in $(grep -o 'return @"[a-z_]*"' "$provider_dir/ah_speech_provider.m" |
  sed 's/return @"//; s/"//'); do
  grep -q "\"$kind\"" "$events_rs" 2>/dev/null ||
    grep -qi "$(python3 -c "print('$kind'.replace('_',''))")" "$events_rs" 2>/dev/null ||
    kinds_ok=0
done
if ((kinds_ok == 1)); then
  ok "every kind the macOS tap emits is a SpeechEventKind variant" \
    "$(basename "$events_rs")"
else
  ko "every kind the macOS tap emits is a SpeechEventKind variant" \
    "the macOS tap emits a kind the shared enum cannot parse"
fi

# --- 6. The two halves agree on where the capture goes -----------------------
#
# The extension inherits no environment, so the paths are compiled into both
# sides. They have to be spelled the same or the CLI reads an empty capture
# and reports "no speech events" instead of failing. Since SEC-518 the
# capture lives in the user's private directory inside the extension's own
# sandbox temporary directory, `<DARWIN_USER_TEMP_DIR>/<container id>/ah-speech/`,
# never in the shared /tmp: the provider builds its paths from the names in
# ah_speech_tap_files.h, and the CLI must spell the same names, the same
# container id, and no shared-/tmp path for them.

tap_header="$provider_dir/ah_speech_tap_files.h"
tap_name() { sed -n "s/^#define $1 \"\([^\"]*\)\"$/\1/p" "$tap_header"; }
tap_dir_name="$(tap_name AH_TAP_PRIVATE_DIR_NAME)"
tap_socket_name="$(tap_name AH_TAP_SOCKET_FILE_NAME)"
tap_config_name="$(tap_name AH_TAP_CONFIG_FILE_NAME)"
tap_container="$(tap_name AH_TAP_EXTENSION_CONTAINER_ID)"
tap_side="missing names in $(basename "$tap_header")"
if [[ -n "$tap_dir_name" && -n "$tap_socket_name" && -n "$tap_config_name" && -n "$tap_container" ]]; then
  tap_side="ok"
  for needle in _CS_DARWIN_USER_TEMP_DIR AH_TAP_PRIVATE_DIR_NAME AH_TAP_SOCKET_FILE_NAME \
    AH_TAP_CONFIG_FILE_NAME; do
    grep -q "$needle" "$provider_dir/ah_speech_provider.m" || tap_side="the provider does not use $needle"
  done
fi
# The CLI's capture paths live in speech.rs and, once the CLI half of SEC-518
# lands, its speech_runtime.rs. The latter may name the old shared paths only
# in its LEGACY_SHARED_PATHS block, which lists what sr-start removes.
speech_runtime_rs="$(dirname "$speech_rs")/speech_runtime.rs"
cli_sources() {
  cat "$speech_rs"
  [[ -f "$speech_runtime_rs" ]] && cat "$speech_runtime_rs"
}
cli_paths_in_use() {
  cat "$speech_rs"
  [[ -f "$speech_runtime_rs" ]] &&
    awk '/LEGACY_SHARED_PATHS/ { legacy = 1 } legacy && /^[[:space:]]*\];/ { legacy = 0; next } !legacy' \
      "$speech_runtime_rs"
}
cli_side="ok"
for name in "$tap_dir_name" "$tap_socket_name" "$tap_config_name" "$tap_container"; do
  cli_sources | grep -q "\"$name\"" || cli_side="the CLI does not spell \"$name\""
  if cli_paths_in_use | grep -q "\"/tmp/$name\"\|\"/private/tmp/$name\""; then
    cli_side="the CLI still names /tmp/$name in the shared /tmp"
  fi
done
if [[ "$tap_side" == ok && "$cli_side" == ok ]]; then
  ok "the tap and the CLI agree on the socket and config paths" \
    "<user temp>/$tap_container/$tap_dir_name/{$tap_socket_name,$tap_config_name}"
else
  ko "the tap and the CLI agree on the socket and config paths" \
    "tap: $tap_side; cli: $cli_side"
fi

# --- the live half -----------------------------------------------------------

echo ""
echo "--- the provider, inside the real image ---"

live_checks=(
  "the provisioned image is reachable"
  "the image has no Xcode"
  "the provider builds in the guest with Command Line Tools only"
  "an unsandboxed build of the same extension is refused"
  "the sandboxed extension registers under com.apple.AudioUnit-Speech"
  "the system publishes the provider's voice"
  "a real synthesis request reaches the provider"
  "the captured events carry the expected text, kind and source"
  "ah desktop sr-get-speech reads the capture through the shared schema"
  "a phrase that was never spoken is not found"
  "VoiceOver starts headlessly in the guest"
  "VoiceOver's primary voice is the Agent Harbor provider voice"
  "VoiceOver reading the accessibility fixture is captured"
)

live_skip() {
  for check in "${live_checks[@]}"; do skipped "$check" "$1"; done
  results
}

executor_connect || live_skip "$executor_skip_reason"

# Retried, for the same reason build-macos-executor-image.sh retries: OpenSSH
# has penalised a source that recently failed to authenticate ever since 9.8
# (`PerSourcePenalties`, on by default), and a guest that has just been probed
# by another run refuses the next connection for a while with "Permission
# denied" against a password that is demonstrably correct. Measured here as
# alternating pass/fail on consecutive runs against one reachable guest. The
# check still fails if the guest is genuinely unreachable — it just declines to
# call the first refusal proof of that.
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

# --- L1. No Xcode ------------------------------------------------------------
#
# Asserted *before* the build, so "built with Command Line Tools only" is a
# measurement rather than an assumption.

# `find` rather than a glob: the guest's login shell is zsh, which aborts the
# whole command with "no matches found" when `/Applications/Xcode*.app` matches
# nothing — which is precisely the state being asserted.
xcode_state="$(vm "find /Applications -maxdepth 1 -name 'Xcode*.app' 2>/dev/null | head -1; \
                   ls -d /Library/Developer/CommandLineTools/SDKs/MacOSX.sdk 2>/dev/null" |
  tr '\n' ' ')"
if [[ "$xcode_state" != *Xcode* && "$xcode_state" == *CommandLineTools* ]]; then
  ok "the image has no Xcode" "Command Line Tools SDK only"
else
  ko "the image has no Xcode" "got '$xcode_state'"
fi

# --- L2. Build in the guest --------------------------------------------------

tar -C "$repo_root/fixtures/computer-use" -cf - speech-provider |
  vm 'rm -rf /tmp/ah-speech-provider-src && mkdir -p /tmp/ah-speech-provider-src &&
      tar -C /tmp/ah-speech-provider-src -xf -' >/dev/null 2>&1

build_out="$(vm 'bash /tmp/ah-speech-provider-src/speech-provider/build-speech-provider.sh \
                   --out /tmp/ah-speech-provider-build' 2>&1)"
printf '%s\n' "$build_out" >"$work_dir/guest-build.log"
if grep -q 'AgentHarborSpeechProvider.app' <<<"$build_out"; then
  ok "the provider builds in the guest with Command Line Tools only" \
    "clang + codesign, no Xcode present"
else
  ko "the provider builds in the guest with Command Line Tools only" \
    "see $work_dir/guest-build.log"
  for check in "${live_checks[@]:3}"; do skipped "$check" "no provider bundle"; done
  results
fi

lsregister='/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister'

# --- L3. The anti-vacuity control: strip the sandbox, lose the registration ---
#
# The same bundle, re-signed with no entitlements at all, installed the same
# way. If pkd took this one too, "it registered" would be a statement about
# pluginkit rather than about the entitlement.

unsandboxed="$(
  vm "lsregister='$lsregister' bash -s" <<'GUEST' 2>&1
set -u
src=/tmp/ah-speech-provider-build/AgentHarborSpeechProvider.app
sudo rm -rf /Applications/AHUnsandboxedProbe.app
sudo cp -R "$src" /Applications/AHUnsandboxedProbe.app
appex=/Applications/AHUnsandboxedProbe.app/Contents/PlugIns/AHSpeechTap.appex
# A distinct identifier, so this probe cannot be mistaken for the real one.
sudo /usr/bin/plutil -replace CFBundleIdentifier -string \
  dev.agentharbor.computer-use.speech-provider.unsandboxed "$appex/Contents/Info.plist"
sudo /usr/bin/plutil -replace CFBundleIdentifier -string \
  dev.agentharbor.computer-use.speech-provider.unsandboxed.container \
  /Applications/AHUnsandboxedProbe.app/Contents/Info.plist
sudo codesign --force --sign - --timestamp=none "$appex" >/dev/null 2>&1
sudo codesign --force --sign - --timestamp=none /Applications/AHUnsandboxedProbe.app >/dev/null 2>&1
sudo chmod -R 755 /Applications/AHUnsandboxedProbe.app
sudo "$lsregister" -f -R /Applications/AHUnsandboxedProbe.app >/dev/null 2>&1
/usr/bin/pluginkit -a "$appex" >/dev/null 2>&1 || true
sleep 3
if /usr/bin/pluginkit -m -v -p com.apple.AudioUnit-Speech 2>/dev/null | grep -q unsandboxed; then
  echo AH-UNSANDBOXED-REGISTERED
else
  echo AH-UNSANDBOXED-REFUSED
fi
sudo rm -rf /Applications/AHUnsandboxedProbe.app
GUEST
)"
printf '%s\n' "$unsandboxed" >"$work_dir/unsandboxed-probe.log"
if grep -q AH-UNSANDBOXED-REFUSED <<<"$unsandboxed"; then
  ok "an unsandboxed build of the same extension is refused" \
    "pkd: 'plug-ins must be sandboxed'"
else
  ko "an unsandboxed build of the same extension is refused" \
    "it registered without the entitlement — the sandbox claim is vacuous"
fi

# --- L4. Install and register the real one -----------------------------------

register_out="$(
  vm "lsregister='$lsregister' uid='$account_uid' account='$account' bash -s" <<'GUEST' 2>&1
set -u
sudo rm -rf /Applications/AgentHarborSpeechProvider.app
sudo cp -R /tmp/ah-speech-provider-build/AgentHarborSpeechProvider.app /Applications/
sudo chmod -R 755 /Applications/AgentHarborSpeechProvider.app
appex=/Applications/AgentHarborSpeechProvider.app/Contents/PlugIns/AHSpeechTap.appex
sudo "$lsregister" -f -R /Applications/AgentHarborSpeechProvider.app >/dev/null 2>&1
/usr/bin/pluginkit -a "$appex" >/dev/null 2>&1 || true
sudo launchctl asuser "$uid" sudo -u "$account" /usr/bin/pluginkit -a "$appex" >/dev/null 2>&1 || true
sleep 3
echo "PLUGINS<<"
sudo launchctl asuser "$uid" sudo -u "$account" \
  /usr/bin/pluginkit -m -v -p com.apple.AudioUnit-Speech 2>/dev/null
echo ">>PLUGINS"
GUEST
)"
printf '%s\n' "$register_out" >"$work_dir/register.log"
if grep -q 'dev.agentharbor.computer-use.speech-provider.tap' <<<"$register_out"; then
  ok "the sandboxed extension registers under com.apple.AudioUnit-Speech" \
    "$(grep -o 'dev.agentharbor[^ 	]*' <<<"$register_out" | head -1)"
else
  ko "the sandboxed extension registers under com.apple.AudioUnit-Speech" \
    "see $work_dir/register.log"
  for check in "${live_checks[@]:5}"; do skipped "$check" "extension not registered"; done
  results
fi

# --- L5. The system publishes the voice --------------------------------------
#
# `pluginkit` listing a plug-in only says pkd accepted the bundle. What makes
# it a *voice* is the system speech stack picking it up, so both the
# AVFoundation view (the container's own diagnostic) and the oldest client
# there is (`say -v ?`) are read.
#
# Polled rather than read once: registration and publication are separate
# steps, and the gap between them is real. Measured on a freshly built image,
# `pluginkit` listed the extension while `speechVoices()` was still empty, and
# the voice appeared a short time later with no further action.

for _ in $(seq 1 12); do
  voices_out="$(
    vm "uid='$account_uid' account='$account' bash -s" <<'GUEST' 2>&1
host=/Applications/AgentHarborSpeechProvider.app/Contents/MacOS/ah-speech-provider
echo "AVF<<"
sudo launchctl asuser "$uid" sudo -u "$account" "$host" voices 2>&1
echo ">>AVF"
echo "SAY<<"
sudo launchctl asuser "$uid" sudo -u "$account" /usr/bin/say -v '?' 2>&1 | grep -i 'Agent Harbor Tap'
echo ">>SAY"
GUEST
  )"
  grep -q 'dev.agentharbor.speech.tap' <<<"$voices_out" && break
  sleep 10
done
printf '%s\n' "$voices_out" >"$work_dir/voices.log"
if grep -q 'dev.agentharbor.speech.tap' <<<"$voices_out" &&
  grep -q 'Agent Harbor Tap' <<<"$voices_out"; then
  ok "the system publishes the provider's voice" \
    "in AVSpeechSynthesisVoice.speechVoices and in say -v ?"
else
  ko "the system publishes the provider's voice" "see $work_dir/voices.log"
  for check in "${live_checks[@]:6}"; do skipped "$check" "voice not published"; done
  results
fi

# --- L6. Drive a real synthesis request --------------------------------------
#
# Three phrases, chosen to land in three different kinds. `say(1)` is the
# system's own speech client: the request travels the production path
# (AVSpeechSynthesizer -> audio component -> the extension's XPC service) and
# the text arrives at `-synthesizeSpeechRequest:` as SSML.

socket="$(vo_capture_socket || true)"
if [[ -z "$socket" ]]; then
  # Without the path every negative control below would read an empty
  # capture and pass without testing anything.
  ko "${live_checks[6]}" "the guest could not name the capture directory (getconf DARWIN_USER_TEMP_DIR as $account)"
  for check in "${live_checks[@]:7}"; do skipped "$check" "no capture path"; done
  results
fi
log_path="$socket.log"

capture_out="$(
  vm "uid='$account_uid' account='$account' log_path='$log_path' bash -s" <<'GUEST' 2>&1
set -u
sudo rm -f "$log_path"
for phrase in "Username text field" "Alert: changes were saved" "Agent Harbor speech tap online"; do
  sudo launchctl asuser "$uid" sudo -u "$account" \
    /usr/bin/say -v "Agent Harbor Tap" -o /tmp/ah-say-probe.aiff "$phrase" >/dev/null 2>&1
done
sleep 3
echo "LOG<<"
sudo cat "$log_path" 2>/dev/null
echo ">>LOG"
GUEST
)"
printf '%s\n' "$capture_out" >"$work_dir/capture.log"
ndjson="$(sed -n '/^LOG<</,/^>>LOG/p' <<<"$capture_out" | sed '1d;$d')"
printf '%s\n' "$ndjson" >"$work_dir/capture.ndjson"

if [[ -n "$ndjson" ]]; then
  ok "a real synthesis request reaches the provider" \
    "$(grep -c . <<<"$ndjson") NDJSON event(s) on the production path"
else
  ko "a real synthesis request reaches the provider" "nothing was captured"
  for check in "${live_checks[@]:7}"; do skipped "$check" "no capture"; done
  results
fi

# --- L7. The fields are the ones the milestone names -------------------------

fields="$(
  python3 - "$work_dir/capture.ndjson" <<'PY'
import json, sys
want = {
    "Username text field": "label",
    "Alert: changes were saved": "alert",
    "Agent Harbor speech tap online": "announcement",
}
events = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
problems = []
seen = {}
for e in events:
    for key in ("text", "kind", "source", "timestamp", "seq"):
        if key not in e:
            problems.append("event %r has no %s" % (e, key))
    if e.get("source") != "voiceover":
        problems.append("source is %r, expected 'voiceover'" % e.get("source"))
    seen[e.get("text")] = e.get("kind")
for text, kind in want.items():
    if text not in seen:
        problems.append("%r was never captured" % text)
    elif seen[text] != kind:
        problems.append("%r classified as %r, expected %r" % (text, seen[text], kind))
kinds = {seen.get(t) for t in want}
if len(kinds) != 3:
    problems.append("the three phrases produced %d distinct kinds, not 3" % len(kinds))
print("ok" if not problems else "; ".join(problems))
PY
)"
if [[ "$fields" == "ok" ]]; then
  ok "the captured events carry the expected text, kind and source" \
    "3 phrases, 3 distinct kinds, source=voiceover"
else
  ko "the captured events carry the expected text, kind and source" "$fields"
fi

# --- L8. The CLI reads it through the shared type ----------------------------
#
# `ah desktop sr-get-speech --json` deserializes every line into
# `ah_domain_types::speech_events::SpeechEvent` before re-emitting it, so a
# macOS-specific event shape would fail to parse rather than pass through.
# Reading it back through the CLI is what ties the tap to the public schema.

ah_bin="$(json_get bundle.path)/$(json_get bundle.executable)"
sr_out="$(vm "sudo '$ah_bin' desktop sr-get-speech --socket '$socket' --json" 2>&1)"
printf '%s\n' "$sr_out" >"$work_dir/sr-get-speech.json"
sr_check="$(
  python3 - "$work_dir/sr-get-speech.json" <<'PY'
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
texts = {e.get("text") for e in data}
if "Username text field" not in texts:
    print("the CLI payload does not contain the captured text"); raise SystemExit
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

# --- L9. The negative control ------------------------------------------------

absent="$(vm "sudo '$ah_bin' desktop sr-assert-speech 'this phrase was never spoken' --socket '$socket' --timeout 2 --json" 2>&1)"
printf '%s\n' "$absent" >"$work_dir/sr-assert-negative.json"
if grep -q 'ASSERT_TIMEOUT' <<<"$absent"; then
  ok "a phrase that was never spoken is not found" \
    "sr-assert-speech reports ASSERT_TIMEOUT"
else
  ko "a phrase that was never spoken is not found" \
    "the assertion passed on a phrase nobody said (see $work_dir/sr-assert-negative.json)"
fi

# --- L10. VoiceOver, end to end ----------------------------------------------
#
# Everything above proves the provider is a real system voice. This last leg
# proves it is the voice *VoiceOver* speaks through, which is what the
# milestone actually asks for. Neither step below has a non-GUI equivalent;
# see tests/computer-use/support/macos_voiceover_lib.sh for the measurements
# behind that claim.

if voiceover_start; then
  ok "VoiceOver starts headlessly in the guest" \
    "VoiceOverStarter, with the first-run splash accepted by its own button"
else
  ko "VoiceOver starts headlessly in the guest" "VoiceOver never came up"
  for check in "${live_checks[@]:11}"; do skipped "$check" "VoiceOver is not running"; done
  results
fi

if voiceover_select_voice "Agent Harbor Tap"; then
  ok "VoiceOver's primary voice is the Agent Harbor provider voice" \
    "selected in VoiceOver Utility and confirmed by reading the control back"
else
  ko "VoiceOver's primary voice is the Agent Harbor provider voice" \
    "the voice could not be selected — see the tree read in the failure above"
  skipped "VoiceOver reading the accessibility fixture is captured" "no provider voice"
  results
fi

# The fixture, read by VoiceOver. `Tab` moves keyboard focus between the
# fixture's controls and VoiceOver announces each one, so the capture is
# VoiceOver's own reading of the golden contract's widgets rather than a
# phrase this test handed it.
stage_fixture >/dev/null 2>&1
launch_fixture
vm "sudo rm -f '$log_path'" >/dev/null 2>&1
vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$fixture_app'" >/dev/null 2>&1
sleep 6
# Escape first: VoiceOver has modal states (keyboard help, "ignore next
# keypress") in which a Tab is consumed rather than acted on, and a capture
# that began in one of them would read as a navigation failure.
vo_ah "key escape" >/dev/null 2>&1
sleep 2
for _ in 1 2 3 4 5 6 7 8; do
  vo_ah "key tab" >/dev/null 2>&1
  sleep 2
done
sleep 3

vo_ndjson="$(vm "sudo cat '$log_path'" 2>/dev/null)"
printf '%s\n' "$vo_ndjson" >"$work_dir/voiceover.ndjson"
golden_control_names >"$work_dir/golden-names.txt"

vo_check="$(
  python3 - "$work_dir/voiceover.ndjson" "$work_dir/golden-names.txt" <<'PY'
import json, sys
events = []
for line in open(sys.argv[1]):
    line = line.strip()
    if line:
        try:
            events.append(json.loads(line))
        except ValueError:
            pass
if not events:
    print("VoiceOver produced no captured utterances"); raise SystemExit
bad = [e for e in events if e.get("source") != "voiceover"]
if bad:
    print("an utterance reports source %r" % bad[0].get("source")); raise SystemExit
for e in events:
    for key in ("text", "kind", "source", "timestamp", "seq"):
        if key not in e:
            print("a VoiceOver utterance has no %s" % key); raise SystemExit
blob = " ".join(e.get("text", "") for e in events).lower()
names = [n.strip() for n in open(sys.argv[2]) if n.strip()]
hit = sorted({n for n in names if n.lower() in blob})
if len(hit) < 2:
    print("VoiceOver named %d of the golden contract's controls (%r) in %r"
          % (len(hit), hit, blob[:300]))
    raise SystemExit
print("ok:%d:%s" % (len(events), ", ".join(hit)))
PY
)"
case "$vo_check" in
ok:*)
  ok "VoiceOver reading the accessibility fixture is captured" \
    "$(cut -d: -f2 <<<"$vo_check") utterance(s); named $(cut -d: -f3- <<<"$vo_check")"
  ;;
*)
  ko "VoiceOver reading the accessibility fixture is captured" \
    "$vo_check (see $work_dir/voiceover.ndjson)"
  ;;
esac

voiceover_stop >/dev/null 2>&1 || true

results
