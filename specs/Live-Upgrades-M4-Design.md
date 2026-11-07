---
title: LU-M4 design — viewers upgrade in place behind an "upgrading" placeholder
status: Folded into Live-Upgrades.md § Viewer Upgrades by ah-live-upgrades (2026-11-06); kept for its test list and history
last_updated: 2026-11-06
---

# LU-M4: viewer upgrade in place

This design implements `specs/Live-Upgrades.md` § Viewer Upgrades (LU-AREQ2,
OD-3). It does not change the decisions there. The spec file itself is not
edited here: ah-live-upgrades owns it, so this is a proposal they review
before it goes in.

## Scope

- Upgrade (execve) of a viewer whose build is no longer current, for tmux and
  the native multiplexer. The pane, PID and terminal stay the same.
- Respawn of a crashed viewer in its pane: tmux (`respawn-pane -k`) and the
  native multiplexer (kill, then spawn in the same pane slot). Zellij, screen,
  WezTerm and kitty: each records its primitive in its own backend spec, or
  falls back to a new window (`ah session attach --running`).
- The hand-over protocol between the old viewer and the new build.
- The rollback constraint below.

Not in scope: agent upgrades (LU-M6), the activity record (LU-M5), Windows.

## Placeholder

The viewer draws the placeholder over its whole area, with the title, the line
`Upgrading the viewer to <version> — the agent keeps running`, and the previous
frame dimmed beneath, before it writes its state file. The viewer draws it with
the chrome module (`crates/ah-cli/src/attach_chrome.rs`) and the screen model
(`crates/ah-cli/src/attach_screen.rs`): the placeholder is a repaint whose content
is the placeholder, not the agent's screen.

## Hand-over (old viewer to new viewer)

1. Trigger: the viewer's build is not current, or the daemon sends
   `ViewerUpgradeRequested`. It waits for any interaction of its own to end.
2. Write the restart state file (private, 0600): session id, follower cursor,
   scroll position, viewer mode, the `--launched` duty and the exit-status duty.
3. Run the new build as `ah session attach --check-viewer <state file>`: it
   loads the state, connects to the session socket, answers ready, and exits.
   The check must answer within 10 s. The 10 s budget is suspended while the
   session reports `RunnerReplacing`.
4. If the check passes, `execve` the new build as
   `ah session attach --resume-viewer <state file>`. PID, controlling terminal
   and pane are unchanged.
5. The new viewer reconnects to the session socket, takes the screen snapshot
   (cursor and modes included), and replaces the placeholder with it in one frame.
6. If the check fails or times out, the old viewer stays on its build and reports
   the failed upgrade in its status line.

## Respawn (crashed viewer)

A viewer that is gone is not an upgrade: the session keeps running. Reopening it
in the same pane uses the `Multiplexer` trait's `respawn_pane`
(`crates/ah-mux-core/src/lib.rs`), added for this (tmux and the native
multiplexer so far).

- tmux: `respawn-pane -k -t <pane> <command>`.
- native multiplexer: kill the pane's process, then spawn in the same pane slot.
- zellij, screen, WezTerm, kitty: the backend's spec records its primitive or
  why there is none. Without one, the crashed viewer reopens in a new window.

Upgrades never use respawn: they use `execve`, which keeps the process.

## Rollback constraint (from nixos-ci-bare-003:viewer-enter)

An older `ah` launched from inside a newer session's command-trace shim
environment inherits both versions' shims, and its supervisor spins at 100% CPU.
Any rollback path that launches an older build (a viewer or an agent) must run it
with the shim environment removed: the preload variables and the command-trace
variables (`AH_CMDTRACE_*`, the shim socket and log) and the session markers
(`AH_SESSION_ID` and the recorder socket) are not passed to it. The rollback test
(below) checks this.

## Named tests (LU-M4 verification list)

The tests are written and ignored until the path exists, in
`crates/ah-cli/tests/live_upgrades_m4.rs`. An ignored test is not a passing test.

- `viewer_upgrade_in_place_tmux`
- `viewer_upgrade_in_place_native`
- `viewer_upgrade_falls_back_to_previous_build`
- `crashed_viewer_is_respawned_in_place_tmux`
- `crashed_viewer_is_respawned_in_place_native`
- `rollback_launch_has_no_shim_environment`

## Open questions for ah-live-upgrades (answered 2026-11-06)

1. Whether the state file path is under the session's run dir (proposed) or the
   daemon's state directory. **The session's run dir**, one file per viewer
   (`viewer-restart-<pid>.json`), as § Restart in place now says.
2. Whether `--check-viewer` may reuse the `--launched` duty's socket, or needs its
   own. **Neither**: it connects as an ordinary follower and takes no duty (§
   Failure).

The rollback constraint is now § Running an older build.
