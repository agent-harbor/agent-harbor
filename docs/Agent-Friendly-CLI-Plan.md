# Agent-Friendly CLI Plan

Date: 2026-03-10
Branch: `codex/cli-agent-friendliness`

## Goal

Make `ah` reliable enough to be driven by another running agent, while keeping the live dashboard accurate enough for a human and an agent to share the same session state.

## Product Decisions

- Start with direct `ah` commands as the canonical automation surface.
- Add REST parity after the CLI flows are reliable and well-tested.
- Keep launch semantics under `ah agent ...`.
- Add a new top-level `ah session ...` surface for lifecycle and inspection of existing sessions.
- A running dashboard should auto-discover all externally created sessions, not only same-repo or same-context sessions.

## Priorities

### P0: CLI reliability for agent-driven control

The CLI must support, without UI-only fallbacks:

- starting agents
- listing/running sessions
- checking output and follow mode
- sending follow-up input
- stopping/pausing/resuming sessions
- launching arena mode
- handling all major launch options through explicit flags

### P1: Live dashboard parity

When tasks are created or controlled through CLI or backend API calls, an already-running TUI dashboard must reflect those changes with minimal lag and without requiring restart/manual refresh.

### P2: Simulated-input friendliness

The TUI should be controllable from automation layers such as OpenClaw, Telegram bridges, tmux, or other multiplexers. This is optional after P0 and P1, but the fixes in P0/P1 should avoid making it harder.

## Relevant Context From 2026-02-10 Through 2026-03-10

Recent work already moved the codebase in the right direction:

- `2026-02-19` to `2026-02-23`: REST SSE races, task-manager socket forwarding, and session listing races were fixed.
- `2026-02-17` to `2026-02-27`: the E2E harnesses expanded to cover REST API, native TUI, multi-agent, sandbox, and real-agent flows.
- `2026-03-03`: `fix(dashboard): use task_manager_socket_path to detect dashboard launch` fixed a bad launch heuristic in `ah-core`.
- `2026-03-04`: `fix(tui,core): stabilize mouse handoff and recorder launch paths` tightened tmux mouse handling, recorder startup, and binary resolution.
- `2026-03-04`: follow-up TUI fixes restored focus after mouse handoff and re-enabled mouse on the first return event.

This means the current gaps are likely in cross-path consistency, not missing primitives.

## Current Technical Picture

The current architecture has three control planes:

- Local dashboard path: `ah tui` -> `LocalTaskManager` -> recorder/task-manager socket -> live task card updates
- Remote/dashboard-over-REST path: `RestTaskManager` -> REST task creation -> SSE session updates
- Direct agent path: `ah agent start` and related commands, sometimes launched with task-manager socket forwarding, sometimes not

Important seams:

- The dashboard depends on task-manager socket or SSE subscriptions, not plain subprocess state.
- Launches only behave like "dashboard-managed" launches when the right socket/subscription wiring is present early enough.
- `tmux send-keys` cannot trigger tmux key bindings reliably; it sends raw keys to the pane program.

## Working Hypotheses

### H1: CLI surface area is functionally fragmented

The code supports the underlying operations, but the user-facing CLI does not yet provide a clean, fully scriptable contract for all session lifecycle actions.

### H2: Dashboard parity breaks on session creation/control paths that bypass the dashboard's expected subscription model

Likely causes:

- sessions created via REST or direct CLI launch do not always get picked up by the running TUI
- event consumers may attach too late or only for locally launched tasks
- some commands update session state without emitting the exact event sequence the dashboard expects

### H3: Simulated input should target panes/sessions directly, not tmux key bindings

For automation, direct pane input and explicit session control commands are more reliable than trying to emulate human F-key workflows through `tmux send-keys`.

## Execution Plan

### Phase 1: Define and test the agent-facing CLI contract

Add a focused matrix for these flows:

- start one agent
- list sessions
- inspect latest output
- follow live output
- send prompt/input to a running session
- stop/pause/resume a session
- launch arena mode
- launch with important advanced options

Implementation direction:

- prefer explicit session-oriented commands over TUI-only workflows
- make output available in both one-shot and follow modes
- ensure failures are machine-readable and stable
- treat CLI-first behavior as the source of truth, then mirror it in REST

Recommended command split:

- `ah agent start ...`
  Used to create new execution.
- `ah session list`
  Enumerate running and historical sessions.
- `ah session show <session-id>`
  Show high-level state and metadata for one session.
- `ah session tail <session-id>`
  Show output, optionally with follow mode.
- `ah session prompt <session-id> --message ...`
  Send follow-up input to a running session.
- `ah session stop <session-id>`
  Stop a session.
- `ah session pause <session-id>`
  Pause a session.
- `ah session resume <session-id>`
  Resume a session.

Arena recommendation:

- Keep arena launch under `ah agent start` rather than `ah session`, because arena creates a new execution rather than operating on an existing one.
- If arena semantics become large enough later, split them into a dedicated `ah arena ...` surface.

### Phase 2: Close dashboard parity gaps

Verify that each control path updates a running dashboard:

- task launched from dashboard
- task launched from CLI
- task launched from REST API
- follow-up prompt injected through REST/CLI
- stop/pause/resume through REST/CLI
- arena launch through CLI

Implementation direction:

- unify session event emission across local and REST-backed launches
- ensure already-running dashboards can refresh session discovery
- auto-discover all externally created sessions
- make event subscription attachment deterministic

### Phase 3: Add automation-first control affordances

Add CLI entry points that remove the need for simulated keypresses where possible:

- `session list`
- `session show`
- `session logs` or `session tail`
- `session prompt`
- `session stop`
- `session pause`
- `session resume`
- `session attach` or `session focus` only if needed

If tmux interaction remains necessary, prefer:

- pane/socket-addressed operations
- direct PTY input forwarding
- stable pane/session identifiers

Avoid depending on tmux bindings like `F1`/`F2` for automation.

### Phase 4: Optional TUI automation mode

If OpenClaw still needs UI-level control after Phase 3:

- add a "control mode" with predictable key bindings
- expose stable clickable regions or a machine-readable hit-test map
- consider a reduced-motion / reduced-overlay mode for automation

## Automated Verification Plan

Primary automated coverage should be added close to existing infrastructure:

- `crates/ah-cli`
- `crates/ah-core`
- `crates/ah-rest-server`
- `tests/e2e-tests/acp-client-runs-scenario`
- `crates/ah-mux` only when tmux/pane behavior is the real subject

Use this order while iterating:

1. targeted tests for the touched code path
2. `just test-rust-single <test_name>` for focused failures
3. `just test-rust`
4. `just lint-rust`
5. `prek run`

## Manual Acceptance

Manual acceptance for this branch should use your OpenClaw + Telegram setup against a real `agent-harbor` process:

1. Start or discover a session from the CLI.
2. Read current output from the CLI.
3. Send follow-up input from the CLI.
4. Launch arena mode from the CLI.
5. Confirm the live TUI reflects all of the above.
6. Only if still needed, verify simulated clicks/keys.

## Next Slice

The first implementation slice should do three things:

1. introduce `ah session` as a minimal, scriptable lifecycle surface
2. wire the dashboard to auto-discover externally created sessions
3. add end-to-end tests that prove a CLI-created session appears in a running dashboard and remains controllable through CLI commands
