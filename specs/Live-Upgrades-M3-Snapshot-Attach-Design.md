---
title: LU-M3 design — a late attach paints the recorder's screen snapshot
status: Proposal for review by ah-live-upgrades (not yet part of Live-Upgrades.md)
last_updated: 2026-11-07
---

# LU-M3: a late attach paints the recorder's screen snapshot

This design closes the open LU-M3 deliverable "The runner serves a session
socket whose snapshot carries the cursor and terminal modes"
(`milestones/Live-Upgrades.milestones.org`, LU-M3). It implements
`specs/Live-Upgrades.md` § Target Process Model, duty 3 ("the follower socket
and its screen backlog, including the cursor and terminal modes, so a new
viewer repaints exactly"), and the snapshot format that
`specs/REST-Service/API.md` § "Attach Session Terminal" already names for the
recorder's session socket after LU-M3. It does not change those decisions.

## The defect

A late viewer is painted from the session socket's retained frames
(`SessionBacklog`, 1024 frames / 4 MiB). For a long-running full-screen agent
those frames start mid-stream once they are evicted. The sequence that set the
cursor hidden (`ESC [ ? 25 l`) was sent before the filler, so it is gone from
the backlog, and the late viewer draws with a visible cursor. The test
`late_attach_after_eviction_shows_the_current_screen` shows it: on
`nixos-ci-bare-002` the viewer's `#{cursor_flag}` is `1` where the agent's
state is hidden.

The screen itself is already right on that path. The gap is the modes, and
the cause is that the recorder keeps bytes, not a screen. The viewer keeps a
screen model (`AttachScreen`), but it is fed only the bytes it receives, so it
cannot know about the evicted sequence either.

## Where a late viewer was painted from (found 2026-11-07)

An interactive launch's runner (`ah claude`, … run by `agent_launchers.rs`
through `ah_tui::record::execute`) bound **no follower socket at all**
(`session_socket: None`). So `ah session attach` found nothing under
`ah-sess/<short-id>/` and attached through the local daemon's terminal
WebSocket, which serves the binary framing from the daemon's retained frames
unless the URL asks for `backlog=screen`. The viewer's `RequestScreenBacklog`
reached the daemon's executor socket, which ignores it. That is why neither
`discover_session_socket`'s socket nor the recorder's `SessionSocket::start` was
involved in the failing test, and why changing only
`PassthroughRecorder` could not turn it green. Every process of the test ran the
test build: no foreign `ah` was involved.

`ah_tui::record::execute` also kept its own copy of the follower socket's
backlog (no recording offsets, no `BacklogFloor`, no terminal model), separate
from `ah_recorder::passthrough_recorder`'s.

## The change

The runner serves its viewers a follower socket painted from a terminal model,
using the builder the rest of the system already shares:

1. **One follower backlog, shared.** `ah_recorder::passthrough_recorder` owns
   the backlog (`SessionBacklog`, retained frames plus an
   `ah_recorder::screen_snapshot::ScreenModel` at the agent's size) and three
   functions over it and its broadcast sender: `publish_follower_frame` (feeds
   the model, the retained frames and the broadcast under one lock hold),
   `subscribe_retained` (the floor, then the retained frames) and
   `subscribe_screen` (the snapshot below). The passthrough recorder's
   `SessionSocket` and `ah_tui::record`'s follower socket both use them, so the
   two servers cannot drift again. `ah_tui::record`'s followers now receive the
   `BacklogFloor` frame first, as the passthrough recorder's always did.

2. **The runner binds one.** An interactive launch's recording binds
   `ah-sess/<short-id>/runner.sock` (`launch_runner_session_socket`), so
   `ah session attach` and `ah session attach --launched` take the local route
   to the runner. It is **private** (`RecordArgs::private_session_socket`): it
   is not exported to the agent as `AH_CMDTRACE_SESSION_SOCKET`, which would turn
   on the command-trace shim's exec rewrite inside the agent
   (`issues/2026-10-17-an-agents-first-exec-under-a-session-socket-recording-clobbers-the-recorder.org`).
   A private socket that cannot be bound is logged and skipped, never fatal:
   viewers then attach through the daemon. It is bound on Unix only; a Windows
   named pipe leaves no file to discover, and the Windows runner is LU-W1's.
   Discovery passes over a socket file no live recorder serves (a runner killed
   before it could remove it), so such a session falls back to the daemon.

3. **A request frame from the viewer.** A `FollowerToServer` variant,
   `RequestScreenBacklog`, is the viewer's first frame. Its wire form is
   `TaskManagerMessage::ScreenBacklogRequest(u8)`, appended at the end of the
   union so every existing frame keeps its encoding. Followers that never send
   it are served exactly as before.

4. **The retained frames first, then the snapshot on request.** Every follower
   is subscribed and sent the retained frames at connect, so no follower waits
   for a request. When a viewer's request arrives, the reader takes the screen
   snapshot and a fresh subscription under one backlog-lock hold, and hands
   both to the writer. The writer switches to the fresh subscription and writes
   the snapshot, which is:
   - `BacklogFloor` at `total_raw_bytes` (the offset the snapshot stands at),
   - `PtyResize` to the model's size,
   - one `PtyData` holding `ScreenModel::snapshot()`, which starts with a
     terminal reset and so repaints over the retained fragments before it.

   The live frames that follow start exactly where the snapshot stops, because
   the snapshot and the subscription are taken together. The old subscription's
   buffered frames are dropped, since the snapshot already holds them.

   Both servers replay the retained frames with the follower's reader already
   running, and a request seen during the replay cuts it short.

   A follower that asked for the screen is, once its request has been read,
   never dropped for being slow: it has no per-frame write timeout (a timeout in the middle of a frame would
   leave it waiting for the rest of that frame on a connection that stays
   open), and when it falls behind the broadcast (`Lagged`) it is repainted
   from a fresh snapshot, taken with a receiver at the live tail. A viewer
   behind a slow terminal keeps its session. A follower that asked for nothing
   keeps today's write timeout and is still evicted on lag.

5. **The viewer.** `run_follower_with_options` writes `RequestScreenBacklog`
   first, before the latency probe and any input. `AttachScreen` is fed the
   retained frames and then the snapshot like any output, so the palette and
   repaint keep working unchanged. The snapshot starts with a full reset
   (`ESC c`), which also clears the viewer's own chrome, the scroll region and
   the status row. So the viewer draws its chrome again after any output that
   resets the terminal, at the flush that ends that frame, whether the reset
   came from a snapshot or from the agent itself.

### Why no wait

An earlier draft held every follower until its request or a 250 ms timeout. A
session that ended within that window tore its followers down before they got
any output, so a short session's last output was lost to a late follower
(`test_external_pty_relay_data`). The swap keeps plain followers' timing exactly
as it was, at the cost of a brief fragment before the viewer's repaint.

## What does not change

- The retained-frame backlog, its eviction limits and `BacklogFloor` semantics
  for followers that send no request.
- The hub's screen snapshot (`ah-rest-server/src/terminal_snapshot.rs`), which
  serves the browser and remote followers. An `ah session attach` that reaches
  a session through the daemon (no local runner socket, e.g. a viewer started
  before the runner bound it) is still painted from the daemon's retained
  frames; `ah session view` asks the daemon for `backlog=screen`, as before.
- The `Resize`, `PtyData` and `ExitCode` frames the viewer already handles.

## Named tests (written first, red until implemented)

- `ah-passthrough-protocol`: `screen_backlog_request_round_trips` — the new
  variant round-trips; `follower_to_server_round_trip_all_variants` keeps every
  existing variant's encoding.
- `ah-recorder` (unit, `passthrough_recorder.rs`):
  `screen_follower_is_sent_the_model_not_the_retained_frames`,
  `plain_follower_still_gets_retained_frames`, `snapshot_follows_a_resize`,
  `lagging_screen_follower_is_repainted_not_evicted`.
- `ah-tui` (unit, `record.rs`): `screen_request_paints_the_model_after_eviction`
  — the runner's follower socket answers the request with the model after the
  hiding sequence was evicted; `lagging_screen_viewer_is_repainted_not_evicted`.
- `ah-cli` (unit, `show_execution.rs`):
  `viewer_asks_for_the_screen_before_anything_else` — the first frame a viewer
  writes is the request.
- `ah-cli` (integration, `live_upgrades_m3.rs`):
  `late_attach_after_eviction_shows_the_current_screen` — the end-to-end proof:
  a late viewer of a real launch shows the current screen with the agent's
  hidden cursor.

## Open questions

- **OD-M3-1.** Move the backlog mode into the session socket path (a second
  socket, or a suffix), so a viewer needs no request frame. Cost: a second
  endpoint to keep in step with the hub. Recommendation: keep the request frame
  for now; revisit if the brief fragment before the repaint shows.
- **OD-M3-2 (settled 2026-11-07).** `ah session view` sends
  `RequestScreenBacklog` too. Its screen model is fed only the bytes it
  receives, so on the runner's local socket it needs the snapshot exactly as it
  needs `backlog=screen` on the daemon's terminal WebSocket.

## Out of scope

Viewer upgrades (LU-M4), the palette and F4 behaviour (already in place), and
the filler stall, which is tracked in its own issue.
