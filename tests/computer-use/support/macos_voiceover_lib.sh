# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Driving VoiceOver headlessly inside the managed macOS executor guest (M3.b1).
#
# Sourced, never executed. Expects `macos_executor_lib.sh` to have been sourced
# first (it provides `vm`, `work_dir`, `account_uid`, `account`).
#
# Why this file exists
# --------------------
# There is no supported non-GUI way to (a) turn VoiceOver on for the first time
# or (b) point it at a particular voice. Both were measured rather than assumed
# on macOS 26.5 / arm64:
#
#   * `VoiceOverStarter` is a *toggle*, and on a guest where VoiceOver has never
#     run it does not start VoiceOver at all -- it launches "VoiceOver
#     Quickstart", a modal splash. Escape *cancels* VoiceOver; only the "Use
#     VoiceOver" button starts it. Nothing in `com.apple.universalaccess`,
#     `com.apple.Accessibility` or the VoiceOver group container suppresses the
#     splash before the first run.
#   * VoiceOver's voice is not a `defaults` key that can be written ahead of
#     time. The VoiceOver preference domain lives in a group container
#     (`~/Library/Group Containers/group.com.apple.VoiceOver/Library/
#     Preferences/com.apple.VoiceOver4/default.plist`) and, on a fresh account,
#     contains no voice key at all -- VoiceOver writes one only once the voice
#     is changed through VoiceOver Utility.
#
# So both steps are real GUI interactions, and this library makes them
# deterministic rather than coordinate-guessing: every click target is located
# by *reading the accessibility tree* and clicking the centre of the element's
# own reported bounds. A layout change therefore makes a lookup fail loudly
# instead of clicking the wrong control.
#
# Note the ordering constraint the callers must respect: VoiceOver binds to the
# provider bundle when the voice is selected. Replacing the bundle afterwards
# leaves VoiceOver speaking into a stale binding -- it goes silent, and `say -v`
# still works, which is a confusing pair of symptoms. Install and register the
# provider *first*, then select the voice.

voiceover_starter='/System/Library/CoreServices/VoiceOver.app/Contents/MacOS/VoiceOverStarter'
voiceover_utility='/System/Applications/Utilities/VoiceOver Utility.app'

# Run an `ah desktop` verb inside the guest's isolated Aqua session.
vo_ah() {
  vm "sudo /usr/local/bin/ah-isolated desktop $*"
}

# Print "<x> <y>": the centre of the first element in <app>'s tree whose role
# and name match. `name` is matched as a substring so that a control whose
# label carries its current value ("Voice, Samantha") can be found by its
# stable prefix.
#
# Prints nothing and returns non-zero when there is no match, which every
# caller treats as a failure rather than clicking a default.
vo_locate() { # app role name-substring
  local app="$1" role="$2" needle="$3" json
  json="$(vo_ah "tree --app '$app' --max-depth 14 --json" 2>/dev/null)"
  printf '%s' "$json" | python3 -c '
import json, sys
app_role, needle = sys.argv[1], sys.argv[2]
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    raise SystemExit(1)
try:
    doc = json.loads(raw[start:])
except Exception:
    raise SystemExit(1)
root = doc.get("data") or doc
root = root.get("tree") or root

def walk(node):
    if node.get("role") == app_role and needle in (node.get("name") or ""):
        bounds = node.get("bounds")
        if bounds and bounds[2] and bounds[3]:
            return bounds
    for child in node.get("children", []):
        found = walk(child)
        if found:
            return found
    return None

b = walk(root)
if not b:
    raise SystemExit(1)
print(int(b[0] + b[2] / 2), int(b[1] + b[3] / 2))
' "$role" "$needle"
}

# Click the centre of a located element. Returns non-zero if it is not there.
vo_click() { # app role name-substring
  local point
  point="$(vo_locate "$@")" || return 1
  # shellcheck disable=SC2086
  vo_ah "click $point" >/dev/null 2>&1
}

vo_is_running() {
  vm 'pgrep -f "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver" >/dev/null' 2>/dev/null
}

# Turn VoiceOver on, dismissing the first-run splash by pressing its "Use
# VoiceOver" button. Idempotent: a VoiceOver that is already up is left alone,
# because the starter would otherwise turn it *off*.
voiceover_start() {
  vo_is_running && return 0

  vm "sudo launchctl asuser $account_uid sudo -u $account '$voiceover_starter' >/dev/null 2>&1 &" \
    >/dev/null 2>&1
  sleep 12

  # The splash only appears on the first run of the account.
  if vm 'pgrep -f "VoiceOver Quickstart" >/dev/null' 2>/dev/null; then
    vo_click "VoiceOver Quickstart" "push button" "Use VoiceOver" || return 1
    sleep 12
  fi
  vo_is_running
}

# Turn VoiceOver off, if it is on.
#
# Not through `VoiceOverStarter`: despite being described as a toggle, running
# it against a VoiceOver that is already up leaves the same pid running and
# only re-logs "Launching VoiceOver from starter application". Measured on
# macOS 26.5 across three consecutive invocations. Killing the process is what
# actually stops it, and launchd does not bring it back.
voiceover_stop() {
  vo_is_running || return 0
  vm 'sudo pkill -f "CoreServices/VoiceOver.app/Contents/MacOS/VoiceOver"' >/dev/null 2>&1
  sleep 8
  ! vo_is_running
}

# Point VoiceOver's primary voice at <voice-name>, through VoiceOver Utility.
#
# The click path is: Speech category in the sidebar table -> the primary-voice
# button (its label is "<current voice>, <language>") -> the voice button
# inside the sheet -> Done. Each step is located in the tree first, so a step
# that does not exist fails here rather than silently leaving the old voice in
# place.
voiceover_select_voice() { # voice-name
  local voice="$1"

  vm "sudo launchctl asuser $account_uid sudo -u $account open -a '$voiceover_utility'" \
    >/dev/null 2>&1
  sleep 12

  # The sidebar rows carry no names, so the Speech category is reached by the
  # row's position inside its table rather than by label. The table is
  # "Utility Categories" and Speech is its third row.
  local table_json speech_point
  table_json="$(vo_ah "tree --app 'VoiceOver Utility' --max-depth 14 --json" 2>/dev/null)"
  speech_point="$(printf '%s' "$table_json" | python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
doc = json.loads(raw[start:])
root = doc.get("data") or doc
root = root.get("tree") or root

def find_table(node):
    if node.get("role") == "table" and node.get("name") == "Utility Categories":
        return node
    for child in node.get("children", []):
        found = find_table(child)
        if found:
            return found
    return None

table = find_table(root)
if table is None:
    raise SystemExit(1)
rows = [c for c in table.get("children", []) if (c.get("bounds") or [0, 0, 0, 0])[3]]
if len(rows) < 3:
    raise SystemExit(1)
b = rows[2]["bounds"]
print(int(b[0] + b[2] / 2), int(b[1] + b[3] / 2))
')" || return 1
  # shellcheck disable=SC2086
  vo_ah "click $speech_point" >/dev/null 2>&1
  sleep 4

  # The primary-voice button is labelled with the *current* voice, so it is
  # found by its language suffix rather than by a name that keeps changing.
  vo_click "VoiceOver Utility" "push button" ", English" || return 1
  sleep 4

  # Inside the sheet, the voice selector is labelled "Voice, <current>".
  vo_click "VoiceOver Utility" "push button" "Voice, " || return 1
  sleep 4

  vo_click "VoiceOver Utility" "push button" "$voice" || return 1
  sleep 3

  vo_click "VoiceOver Utility" "push button" "Done" || return 1
  sleep 3

  # Confirm rather than assume: the primary-voice button must now name the
  # voice we asked for.
  vo_locate "VoiceOver Utility" "push button" "$voice, English" >/dev/null || return 1

  vm "sudo launchctl asuser $account_uid sudo -u $account osascript -e 'tell application \"VoiceOver Utility\" to quit'" \
    >/dev/null 2>&1
  vm 'sudo pkill -f "VoiceOver Utility" >/dev/null 2>&1; true' >/dev/null 2>&1

  # Force the screen-reader output daemon to re-bind.
  #
  # This is not belt and braces, it is the difference between capture and
  # silence. `scrod` resolves the selected voice to an audio component once
  # and holds it: after the provider bundle is (re)installed, or the voice is
  # changed, VoiceOver goes quiet while `say -v "<voice>"` keeps working --
  # two symptoms that look nothing like a stale cache. Measured on macOS 26.5:
  # killing scrod (launchd respawns it immediately) restores capture on the
  # very next keystroke.
  vm 'sudo pkill -f "ScreenReaderOutput.framework/Resources/scrod"' >/dev/null 2>&1
  sleep 8
  vm 'pgrep -f "ScreenReaderOutput.framework/Resources/scrod" >/dev/null' 2>/dev/null
}
