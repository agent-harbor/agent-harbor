# tmux — Integration Guide

<!-- cspell:ignore icanon -->

This document describes how agents‑workflow integrates with tmux to create/focus multi‑pane layouts and drive interactive sessions non‑interactively.

## Overview

- Product: tmux (terminal multiplexer)
- Platforms: Linux, macOS, BSD; Windows via WSL
- Installation: system package manager (`apt install tmux`, `brew install tmux`)
- Primary interfaces: `tmux` CLI; server auto‑starts on first command

## Capabilities Summary

- Tabs/windows: `new-window`, `list-windows`, `select-window`.
- Splits/panes: `split-window -h|-v`, `select-pane`, `swap-pane`, `resize-pane`.
- Addressability: window and pane IDs, names, and titles (`rename-window`, `display -p`).
- Start commands per pane: `new-window -c <cwd> 'cmd'`, `split-window -c <cwd> 'cmd'`, or `send-keys` + Enter.
- Focus/activate: `select-window`, `select-pane`.
- Send keys / scripted answers: `send-keys` supports key names and strings.
- Startup layout: one `new-window` running the session TUI; workspace tools via `new-window` or `split-window` beside it, per TUI PRD.

References: tmux(1) manual: windows/panes, `split-window`, `send-keys`, `-c` for working directory. See man7.org and OpenBSD man pages. [1][2]

## Creating a Task Window

Per the TUI PRD ([Task Window and Workspace Tools](../TUI-PRD.md#task-window-and-workspace-tools)),
a task window holds one pane, running the session TUI in the task's workspace:

```
SESSION=${SESSION:-ah}
TASK_ID=$1
WORKSPACE=$2

(tmux has-session -t "$SESSION" 2>/dev/null) || tmux new-session -d -s "$SESSION" -c "$WORKSPACE"
PANE=$(tmux new-window -P -F '#{pane_id}' -t "$SESSION" -n "ah-task-${TASK_ID}" -c "$WORKSPACE" \
  "ah session attach ${TASK_ID}")
tmux set-option -p -t "$PANE" @ah_attach_session "${TASK_ID}"
tmux set-option -p -t "$PANE" remain-on-exit on
```

## Opening a Workspace Tool

The session TUI opens a terminal, the changes viewer or the editor beside its own pane.
`new-window` placement (the default):

```
TOOL=changes                      # terminal | changes | editor
TOOL_NAME="Changes viewer"        # Terminal | Changes viewer | Editor
TOOL_CMD="lazygit"                # workspace-tools.<tool>, expanded
SESSION_ID=$TASK_ID               # the Agent Harbor session, not the tmux one
MARK="${SESSION_ID}:${TOOL}"

quote() { printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"; }

# What the pane runs: the tool, then the hold message when it failed
TOOL_SCRIPT=$(cat <<EOF
tmux set-option -p remain-on-exit off 2>/dev/null
ah session run $(quote "$SESSION_ID") --tty -- $(quote "$TOOL_CMD")
status=\$?
if [ "\$status" -ne 0 ]; then
  printf '\r\n[%s exited with status %s] press any key to close' $(quote "$TOOL_NAME") "\$status"
  stty -icanon -echo min 1 time 0 2>/dev/null
  dd bs=1 count=1 >/dev/null 2>&1
fi
exit 0
EOF
)

# Focus an already-open tool for this session, if there is one
EXISTING=$(tmux list-panes -a -F '#{pane_dead} #{pane_id} #{@ah_workspace_tool}' |
  awk -v m="$MARK" '$1==0 && $3==m{print $2; exit}')
if [ -n "$EXISTING" ]; then
  tmux select-window -t "$EXISTING" && tmux select-pane -t "$EXISTING"
else
  TOOL_PANE=$(tmux new-window -P -F '#{pane_id}' -t "${SESSION}:" -n "ah-${TOOL}-${SESSION_ID}" \
    "tmux set-option -p remain-on-exit on; /bin/sh -c $(quote "$TOOL_SCRIPT")")
  tmux set-option -p -t "$TOOL_PANE" @ah_workspace_tool "$MARK"
fi
```

`split` placement opens the same command, marked the same way, but not in a new window: it
goes through the viewer's one split routine
([Clickable-Identifiers.md § Split routine](../Clickable-Identifiers.md#split-routine)),
which splits the viewer's own pane for the first view beside it, and the largest of the panes it
opened for each later one.

Notes

- The adapter runs `tmux set-option -p remain-on-exit on` before the command of every window
  and split it opens, to keep a launch that fails at once on screen. A tool's script turns the
  option off again and does the holding itself: the pane closes when the tool exits with
  status 0; after any other status it shows, for example,
  `[Changes viewer exited with status 3] press any key to close`, and closes on the next key.
- Known defect: both `set-option -p` commands inside the pane carry no `-t`, so tmux applies
  them to the active pane of the session's current window, not to the pane that runs them. The
  two are the same when the tool's window opens in front, as it does here. The adapter opens a
  window behind the current one (`-d`) when it is not to take the focus or when no client is
  attached to the session; the commands then change the pane in front and leave the new pane's
  option as it was. ☐ Planned: address the pane that runs them, with `-t "$TMUX_PANE"`.
- The tool runs through the session's runtime entry, `ah session run <id> --tty -- <cmd>`,
  which gives it the session's workspace as its working directory, so `new-window` needs no
  `-c`. The pane is always local. `ah session run` runs a command in a local session;
  ☐ planned: in a remote, devcontainer or VM session, which it refuses today (milestone M5 of
  [TUI Workspace Tools](../../milestones/2026-11-17-TUI-Workspace-Tools.milestones.org)).

## Launching Commands in Each Pane

- Prefer starting the command as part of `new-window`/`split-window`:
  - `tmux split-window -v -c "$WORKSPACE" "lazygit"`
- Alternatively use `send-keys 'cmd' C-m` to simulate Enter. [2]

## Replacing a Pane's Process (Respawn)

`respawn_pane` uses `tmux respawn-pane -k [-c dir] [-e K=V]... -t <pane>
<command>`: tmux ends the pane's process and runs the command in the same
pane, which keeps its id, position, size and options (`remain-on-exit`
included). The directory and the environment are passed as for
`split-window` (the environment through a launcher script when it does not
fit tmux's command buffer). A crashed viewer reopens this way
([Live-Upgrades.md § Restart in place](../Live-Upgrades.md#restart-in-place)).

## Scripting Interactive Answers (Send Keys)

- Use `send-keys -t <target-pane> 'y' C-m` to confirm prompts, or named keys like `Escape`, `C-c`. [2]
- For complex sequences, send one token per call with small delays if needed.

## Focusing an Existing Task’s Pane/Window

```
TASK_ID=$1
WIN=$(tmux list-windows -a -F '#S:#I:#W' | awk -F: -v t="ah-task-${TASK_ID}" '$3==t{print $1":"$2; exit}')
[ -n "$WIN" ] && tmux select-window -t "$WIN"
```

## Programmatic Control Interfaces

- CLI only; tmux server listens on a UNIX socket selected via `TMUX`/`-L`/`-S`. [2]
- Exit codes reflect success; parse output with `display -p` for IDs. [2]

## Detection and Version Compatibility

- Detect via `command -v tmux`; verify `tmux -V`.
- The commands used here are stable across tmux 2.x+. Consult the man page on target systems if older. [1][2]

## Cross‑Platform Notes

- macOS: Homebrew tmux uses system `login` shell; `-c` sets cwd per pane. [1]
- Windows: Use within WSL; native Windows console not supported.

## Example: Focus or Create Flow

Combine the scripts above to focus an existing `ah-task-<id>` window (found by its
`@ah_attach_session` pane marker) or create it.

## The AH View Button

> **Status:** operator request R6 of 2026-11-05, ☐ not yet met.
> Milestones: [`2026-11-05-tmux-AH-View-Button.milestones.org`](../../milestones/2026-11-05-tmux-AH-View-Button.milestones.org).

A tmux pane that runs an Agent Harbor session (an `ah <agent>` pane)
shows an **AH view** button in the tmux status bar, with the key binding
`prefix A`. It splits the window and runs `ah session view <id>` for that pane's
session beside the pane, and a second press closes the split. The button
itself is fleet tooling outside this repository: `bin/tmux-ah-split` and
`stow/tmux/ah-buttons.conf` in the dotfiles repository. The viewer it runs,
the daemon's REST endpoints and the recorder are in this repository. The
requirements below hold for the pair.

The operator, verbatim: "I've tried the "AH View" buttons in few sessions and
it started with quite a bit of delay, but produced a wildly different output
than its corresponding native TUI. As far as I can tell, it doesn't show data
from the same session."

Measured on nixos-ci-bare-002 the same day:

- **Delay.** `ah session view` waits for
  `GET /api/v1/sessions/<id>/recording/moments` before it opens the terminal
  stream. That request took 3.3 to 4.1 s for a long session (a 4.4 MB
  recording) and returned an empty list. The view stayed blank meanwhile.
- **Different output.** The terminal stream rendered the right session
  garbled: word fragments at the left edge and stray letters at the right.
  That held even at the session's own size, 197×42. An idle session showed
  nothing. The button also pressed F4, which switched to the Agent Activity
  view, and that view was empty for these sessions.
- **The session itself.** Every stamped pane on three fleet hosts named its
  own session. The button could still open another session in three cases:
  - a pane whose session could not be found yet took the id set on its window;
  - a pane carried an id that something other than the button had stamped,
    which a restart or resume in the pane leaves stale;
  - before the stamping work (dotfiles `0c2abbc`), most panes carried no id.

### TMUX-AREQ1: The view opens the session the pane runs, or refuses

☐ Planned.

The AH view of a pane opens the Agent Harbor session that runs in that pane's
process tree now, and no other. When it cannot tell which session that is, it
opens nothing and says why. It never falls back to the newest session in the
directory or on the host, or to an id set on the window or tmux session.

- _Rationale:_ the operator could not tell whether the view showed the pane's
  session. A view of another session is worse than none: it is acted on.
- _Design:_ the session id of a pane is resolved from the pane's processes,
  in this order:
  1. the `AH_SESSION_ID` in the environment of the agent that the pane's launcher
     recorded on the pane (`@ai_live_pid`), if that process still runs under the pane and
     the id differs from the one the pane itself inherited;
  2. else the shallowest `ah` process under the pane: the session whose
     recorder socket it listens on (`run/background/<id>.sock`), else the id
     in its agent's environment.

  The result is stamped on the pane as pane-level options: `@ah_session_id`,
  plus `@ah_session_pid` as `pid:start-time` of that process. The stamp holds
  only while that process still runs under the pane, so a restart, a resume
  or pid reuse invalidates it. An id put on the pane by anything else stands
  only while no session runs in the pane, as in a pane that attaches a hub
  session (`@ah_attach_session`). For a pane its launcher tagged as an `ah <agent>` pane (pane-level
  `@ai_ah_lite`), ids set on the window or tmux session are ignored. The
  button refuses with "cannot tell which Agent Harbor session runs in pane
  %N" when no id is resolved. Two sessions in one directory are told apart
  because each pane has its own process tree. The split shows the session id
  and the pane id it was opened for, so the operator can check them.

- _Observed:_ an end-to-end test on a private tmux socket (never the default
  server) runs real `ah <agent>` panes, launched as the fleet launches them, with a fake agent and checks:
  - two sessions started in one directory are each stamped with their own
    id, and each pane's view runs `ah session view` with its own id;
  - after the pane's session changes (a stale id left on the pane, or the
    `ah` restarted), the view opens the session that runs now;
  - an ah-lite pane with no `ah` under it yet, in a window carrying another
    session's id, opens no view and shows the refusal.

### TMUX-AREQ2: The view starts at once

☐ Planned.

The split shows its first paint within 0.5 s of the click, naming the session
and the pane. On the local daemon, the viewer shows the session's current
terminal content within 1 s of the click, however long the recording is.

- _Rationale:_ "it started with quite a bit of delay". A blank split for
  seconds reads as broken, and the operator clicks again.
- _Design:_
  - The split's command prints a placeholder before it starts `ah`:
    `[AH view]`, the session id, the pane and the server.
  - The viewer opens the terminal stream first and paints from it. The
    recording moments (the timeline marks) are fetched alongside or after
    the stream and never gate the first paint.
  - The moments endpoint does not scan the whole recording to answer. It
    serves an index kept as the recording is written, or reads it lazily,
    so its cost does not grow with the recording's size.
- _Observed:_
  - The e2e test on a private tmux socket measures click to placeholder
    with a viewer that starts slowly. It must be under 0.5 s; 241 ms was
    measured.
  - A viewer test checks that the terminal stream is requested before the
    moments response arrives: a stub server holds that response for 5 s
    while the first frame paints.
  - A daemon test times the moments request on a recording of at least
    4 MB against a fixed bound.

### TMUX-AREQ3: The view shows what the pane shows

☐ Planned.

When the view opens, it shows the session's current screen, the same text the
agent's own pane shows, then follows it live. This holds for an idle session
too. It does not replay output from an arbitrary point in the recording, and
it does not start in a different view (Agent Activity) unless asked.

- _Rationale:_ "a wildly different output than its corresponding native TUI".
  A view that differs from the pane beside it cannot be trusted, even when it
  is the right session.
- _Design:_
  - The daemon's terminal stream (`/sessions/<id>/terminal`) begins with a
    snapshot of the recorder's current screen at the session's size. That
    snapshot includes the cursor, the attributes, the scroll region and the
    alternate screen. The live bytes follow from exactly the point where the
    snapshot was taken.
  - When the viewer is a different size, it renders the snapshot in the
    session's grid, cropped or padded. It does not reflow it.
  - The button opens the native view. The Agent Activity view stays one
    `F4` away, and the button no longer presses F4 itself.
- _Observed:_ an e2e test on a private tmux socket:
  - it runs a fake agent that draws a known full-screen frame with absolute
    and relative cursor moves, then sits idle;
  - it opens the view after the recording holds more than one screen of
    earlier output;
  - it compares the view's visible text with the agent pane's
    `capture-pane`, cell for cell over the session's grid;
  - it repeats the check after the agent draws a new frame.

## References

1. tmux(1) manual — panes/windows, `split-window`, `-c <start-directory>`: [man7 tmux(1)][1]
2. OpenBSD tmux man page — `send-keys`, `new-window`, `split-window`: [OpenBSD tmux(1)][2]

[1]: https://man7.org/linux/man-pages/man1/tmux.1.html
[2]: https://man.openbsd.org/tmux
