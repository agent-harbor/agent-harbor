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

# The provider's capture socket for `$account`, as the guest names it: the
# private directory `ah-speech/` in the extension's own sandbox temporary
# directory, `<per-user temp dir>/<container id>/`. `getconf
# DARWIN_USER_TEMP_DIR` run as the account gives the per-user directory
# (/var/folders/.../T/); the container id (the extension's bundle identifier)
# and the names come from
# fixtures/computer-use/speech-provider/ah_speech_tap_files.h. The capture is
# never in the shared /tmp (SEC-518), so only the guest can say where it is.
# Prints nothing and fails when it cannot. The directory is the account's and
# 0700: read the log with `sudo`.
vo_capture_socket() {
  local header="$repo_root/fixtures/computer-use/speech-provider/ah_speech_tap_files.h"
  local container dir_name socket_name temp_dir
  container="$(sed -n 's/^#define AH_TAP_EXTENSION_CONTAINER_ID "\([^"]*\)"$/\1/p' "$header")"
  dir_name="$(sed -n 's/^#define AH_TAP_PRIVATE_DIR_NAME "\([^"]*\)"$/\1/p' "$header")"
  socket_name="$(sed -n 's/^#define AH_TAP_SOCKET_FILE_NAME "\([^"]*\)"$/\1/p' "$header")"
  temp_dir="$(vm "sudo -u '$account' getconf DARWIN_USER_TEMP_DIR" 2>/dev/null | tr -d '\r')"
  [[ -n "$container" && -n "$dir_name" && -n "$socket_name" && "$temp_dir" == /* ]] || return 1
  printf '%s/%s/%s/%s\n' "${temp_dir%/}" "$container" "$dir_name" "$socket_name"
}

# Run an `ah desktop` verb inside the guest's isolated Aqua session.
vo_ah() {
  vm "sudo /usr/local/bin/ah-isolated desktop $*"
}

# How long `vo_tree` waits for an application's accessibility tree to become
# readable, and how often it re-reads. 45s is far outside anything measured
# (a cold `open -a 'VoiceOver Utility'` settles in ~5s on an idle guest) and
# still bounded, so a genuinely unreachable application fails the suite rather
# than hanging it.
vo_tree_timeout="${VO_TREE_TIMEOUT:-45}"
vo_tree_interval="${VO_TREE_INTERVAL:-3}"

# Print the accessibility tree of <app>, waiting for it to become readable.
#
# Why this is a wait rather than a single read
# --------------------------------------------
# A process is answerable by `--app` the moment it is launched, but its
# `AXUIElement` vends nothing until it has built its UI. Measured on a freshly
# booted managed guest: for the first ~3s after `open -a 'VoiceOver Utility'`
# the read returns, with exit status 0, the 120-byte document
#
#     {"path":"/VoiceOver_Utility","role":"unknown","name":"","states":[],
#      "actions":[],"children":[]}
#
# and from ~5s on it returns the real 177 KB tree. The callers below used a
# fixed `sleep 12` and one read; when the guest was loaded enough for that
# window to stretch past 12s, every subsequent lookup failed at once. That is
# the flake that failed `voiceover_select_voice` on two independently built
# guests while a replay against a settled VoiceOver found every element.
#
# `ah desktop tree` now *reports* that state instead of returning it as a
# success, so this loop retries a loud, named condition rather than papering
# over silence. On exhaustion the last attempt's exit status and captured
# stderr are printed, so a real "VoiceOver Utility is not reachable" — which
# looks identical from the caller's side — cannot be mistaken for the race.
vo_tree() { # app [max-depth]
  local app="$1" depth="${2:-14}"
  local deadline=$((SECONDS + vo_tree_timeout))
  local json rc attempts=0
  local err_file="$work_dir/vo-tree.err"

  while :; do
    attempts=$((attempts + 1))
    json="$(vo_ah "tree --app '$app' --max-depth $depth --json" 2>"$err_file")"
    rc=$?
    if ((rc == 0)) && [[ -n "$json" ]]; then
      printf '%s' "$json"
      return 0
    fi
    ((SECONDS >= deadline)) && break
    sleep "$vo_tree_interval"
  done

  {
    echo "vo_tree: '$app' did not become readable within ${vo_tree_timeout}s" \
      "($attempts attempts, last exit $rc)"
    echo "vo_tree: last stderr:"
    sed 's/^/    /' "$err_file"
  } >&2
  return 1
}

# Print "<x> <y>" for the first element of <app> matching <role> and a
# <name-substring>, waiting for it to appear.
#
# Separate from `vo_tree`'s wait because a tree can be readable before the
# particular control exists — a sheet animates in, a category's pane is built
# when it is first selected. Both waits share one budget per call.
vo_wait_for() { # app role name-substring
  local app="$1" role="$2" needle="$3"
  local deadline=$((SECONDS + vo_tree_timeout))
  local json point attempts=0

  while :; do
    attempts=$((attempts + 1))
    if json="$(vo_tree "$app")"; then
      if point="$(printf '%s' "$json" | vo_find_point "$role" "$needle")"; then
        printf '%s' "$point"
        return 0
      fi
    fi
    ((SECONDS >= deadline)) && break
    sleep "$vo_tree_interval"
  done

  {
    echo "vo_wait_for: no '$role' whose name contains '$needle' appeared in" \
      "'$app' within ${vo_tree_timeout}s ($attempts attempts)"
    echo "vo_wait_for: the roles and names that *were* present:"
    printf '%s' "${json:-}" | vo_dump_elements | sed 's/^/    /'
  } >&2
  return 1
}

# Read a tree on stdin and print "<x> <y>": the centre of the first element
# whose role matches and whose name contains <name-substring>. The substring
# match lets a control whose label carries its current value ("Voice,
# Samantha") be found by its stable prefix.
#
# Prints nothing and returns non-zero when there is no match, which every
# caller treats as a failure rather than clicking a default.
vo_find_point() { # role name-substring  (tree on stdin)
  python3 -c '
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
' "$1" "$2"
}

# Read a tree on stdin and print every "<role>  <name>" in it, for the failure
# message of a lookup that found nothing. Without this a missing control and a
# renamed one produce the same report.
vo_dump_elements() {
  python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    print("(no tree was read)")
    raise SystemExit(0)
try:
    doc = json.loads(raw[start:])
except Exception as e:
    print("(unparseable tree: %s)" % e)
    raise SystemExit(0)
root = doc.get("data") or doc
root = root.get("tree") or root
seen = []
def walk(node):
    name = node.get("name") or ""
    if name:
        seen.append("%s  %s" % (node.get("role"), name))
    for child in node.get("children", []):
        walk(child)
walk(root)
print("\n".join(seen[:60]) if seen else "(no named elements)")
'
}

# Print "<x> <y>" for a control, waiting for it to appear. Thin wrapper kept
# for the callers that read as "locate this".
vo_locate() { # app role name-substring
  vo_wait_for "$@"
}

# Click the centre of a located element. Returns non-zero if it is not there.
vo_click() { # app role name-substring
  local point
  point="$(vo_wait_for "$@")" || return 1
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

  # No `sleep` here: the window is waited for, by name, with a deadline. A
  # fixed sleep is what made this step flaky — see `vo_tree`. The tree can also
  # be readable a moment before the sidebar table is built, so the table itself
  # is what is waited for, not merely a readable tree.
  local table_json speech_point
  vo_wait_for 'VoiceOver Utility' 'table' 'Utility Categories' >/dev/null || return 1
  table_json="$(vo_tree 'VoiceOver Utility')" || return 1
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
