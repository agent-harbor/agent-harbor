---
title: LU-M3 design — a late attach paints the recorder's screen snapshot
status: Proposal for review by ah-live-upgrades (not yet part of Live-Upgrades.md)
last_updated: 2026-11-06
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

## The change

The recorder keeps a terminal model of the session and paints late screen
followers from it, using the builder the rest of the system already shares:

1. **A model in the recorder.** `PassthroughRecorder` owns an
   `ah_recorder::screen_snapshot::ScreenModel` created at the agent's terminal
   size. `broadcast_data` feeds it the same bytes it pushes to the backlog, and
   `broadcast_resize` resizes it. Both run under the existing backlog lock, so
   the model always matches the stream every follower has been sent up to that
   point. No new dependency: `ScreenModel` is in `ah-recorder` already.

2. **A request frame from the viewer.** A new `FollowerToServer` variant,
   `Attach { backlog: BacklogMode }` with `BacklogMode::{Frames, Screen}`, is
   the first frame a follower sends. Its wire form is a new
   `TaskManagerMessage` variant, appended at the end of the union so every
   existing frame keeps its encoding. Followers that never send it keep the
   retained frames exactly as now.

3. **The snapshot, taken atomically with the subscription.** When a follower
   has asked for `Screen`, `serve_follower_inner` takes the snapshot under the
   same backlog-lock hold that subscribes it (as it already does for the
   retained frames). It sends, in order:
   - `BacklogFloor` at `total_raw_bytes` (the offset the snapshot stands at),
   - `PtyResize` to the model's size,
   - one `PtyData` holding `ScreenModel::snapshot()`.

   Because the snapshot and the subscription are taken under one lock, the live
   frames that follow start exactly where the snapshot stops. No skip filter is
   needed, unlike the hub's `ResentFilter`, which joins a stream it did not
   start.

4. **The viewer.** `ViewerState` sends `Attach { backlog: Screen }` before the
   reader starts. Its `AttachScreen` is fed the snapshot like any output, so the
   status row, palette and repaint keep working unchanged.

### Waiting for the request

The recorder must know a follower's mode before it sends the backlog. It waits
up to `ATTACH_REQUEST_WAIT` (250 ms) for the first frame, then falls back to
the retained frames. The viewer sends its request at once, so it never waits.
Followers that never send one (`ah show-sandbox-execution`, `ah session view`
over the local socket) pay that 250 ms once per attach, which is the cost this
design accepts. Open question OD-M3-1 below asks whether to drop the wait by
moving the mode into the socket path.

## What does not change

- The retained-frame backlog, its eviction limits and `BacklogFloor` semantics
  for followers that send no request.
- The hub's screen snapshot (`ah-rest-server/src/terminal_snapshot.rs`), which
  serves the browser and remote followers.
- The `Resize`, `PtyData` and `ExitCode` frames the viewer already handles.

## Named tests (written first, red until implemented)

- `ah-passthrough-protocol`: `attach_request_round_trips_and_leaves_other_frames_unchanged`
  — the new variant round-trips; the encoding of every existing variant is
  byte-identical to today.
- `ah-recorder` (unit, `passthrough_recorder.rs`):
  `screen_follower_is_sent_the_model_not_the_retained_frames` — feed a hidden
  cursor, evict it, connect with `Attach { Screen }`; the replay of the frames
  received leaves the cursor hidden.
- `ah-recorder`: `plain_follower_still_gets_retained_frames` — a follower that
  sends no request receives exactly the frames it receives today.
- `ah-recorder`: `snapshot_follows_a_resize` — after `broadcast_resize`, the
  snapshot's `PtyResize` and grid match the new size.
- `ah-cli` (integration, `live_upgrades_m3.rs`):
  `late_attach_after_eviction_shows_the_current_screen` — already present; its
  `cursor_flag == 0` assertion is the red-first proof for this change, on
  `nixos-ci-bare-002`, where the filler finishes. On `nixos-ci-bare-001` it is
  blocked by the filler stall (`issues/2026-11-06-the-agent-output-stalls-under-the-live-upgrades-test-recorder.org`).
- `ah-cli` (unit, `session_attach_terminal.rs`):
  `viewer_sends_the_screen_request_first` — the first frame a viewer writes is
  `Attach { Screen }`.

## Open questions

- **OD-M3-1.** Move the backlog mode into the session socket path (a second
  socket, or a suffix), so no follower waits for a frame. Cost: a second
  endpoint to keep in step with the hub. Recommendation: keep the request frame
  for now; revisit if the 250 ms matters.
- **OD-M3-2.** Whether `ah session view` over the local socket should move to
  `Attach { Screen }` too. It already paints from a screen model, so it would
  gain nothing from the change; leave it on the retained frames for now.

## Out of scope

Viewer upgrades (LU-M4), the palette and F4 behaviour (already in place), and
the filler stall, which is tracked in its own issue.
