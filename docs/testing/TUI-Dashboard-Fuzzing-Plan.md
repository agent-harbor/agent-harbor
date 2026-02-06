# TUI Dashboard Fuzzing Plan (Linux / `tui-linux-dashboard`)

## Goals

Build a comprehensive, deterministic fuzz and regression suite that exercises the TUI dashboard's core user flows:

- Start new agent tasks: enter description, select repo path, branch, models/agents, advanced options, and launch
- Arena mode: select opponent model (or auto-pick), start, stop, and choose a winner (keep left/right)
- Task management: stop task(s), delete/clear tasks, open task info, and navigate between tasks
- Navigation and UX: focus changes, modals, autocomplete, scrolling, mouse hit-zones, and keyboard shortcuts
- Safety: ensure no panics, no out-of-bounds indices, no stale tmux targets, and no runaway background tasks

## Current snapshot (`origin/tui-linux-dashboard` @ `75f03d8c`)

Representative snapshot/golden files show the current dashboard shape:

- `New Task` card at top
- Selector row in the draft card (`ARENA`, `repo`, `branch`, `model`, `GO`, `OPTIONS`)
- `Existing Tasks` grid below
- 2-column grid on 80x24, 3-column grid on wider terminals
- Running cards show `Stop`; completed/paused prompt-needed cards show `Clear`
- Paused/prompt-needed cards render a strong visual cue and use success-color emphasis

Recent branch work (vs `origin/main`) clusters into:

- tmux launch correctness and stale-target regressions
- arena launch/focus/keep flows
- stop/clear lifecycle behavior and tmux cleanup
- event/state handling for completion/failure/prompt-needed
- selector UX and background loading for repo/branch/model
- default selection sanitization and cross-provider arena constraints

Note on model labeling drift:

- Tests in this branch still include `Claude Opus 4.5` strings in multiple places.
- Baseline item `[52]` remains useful as a catalog-label churn check and should be implemented as a version-tolerant assertion in fuzz-derived regression tests.

## Baseline behavior corpus (seed IDs)

This is the canonical baseline for fuzzer seed scenarios.

### Core launch/mux/task lifecycle

- [1] Arena launch followed by single-task launch still works (no stale split target regression).
- [2] Shared tmux task window splits by window target, not stale pane target.
- [3] Shared tmux task window rotates when pane capacity is reached.
- [4] Multi-session (arena-like) launch uses dedicated task window.
- [5] Arena-like launch fails clearly if second session cannot start.
- [6] tmux launch environment propagation into panes (auth/env continuity).
- [7] Open task window in arena keeps panes not zoomed so both remain visible.
- [8] Stop button triggers stop action for selected task.
- [9] Stop action targets mapped session IDs (not just task ID fallback).
- [10] Arena keep action only terminates the losing side.
- [11] Clear/Delete action removes completed tasks.
- [12] Clear/Delete action removes all terminal-state tasks.
- [13] Clear action targets mapped session IDs before card removal.
- [14] Stop semantics are interrupt-only (Ctrl+C) and do not escalate kill.
- [15] Clear semantics force terminate (SIGTERM then SIGKILL).
- [53] Deleting one task kills only that task's tmux window when others remain.
- [54] Deleting last task kills all AH tmux windows.
- [55] Exiting dashboard kills AH tmux windows.
- [56] tmux cleanup can discover windows via pane metadata if window names drift.
- [57] Deleting last task also kills AH task tmux sessions.
- [58] tmux mouse enable command targets session scope (for scrollback enablement).

### Task state/event semantics

- [16] Task transitions to completed on terminal status event.
- [17] Task transitions to failed when event stream closes without terminal status.
- [18] Raw ACP `end_turn` marks task completed.
- [19] Raw ACP non-terminal stop reasons keep task running.
- [20] Completed state remains sticky vs later non-final updates.
- [21] Stopped status is not collapsed back to running.
- [22] Login-prompt logs set waiting-for-input/prompt-needed state (Claude + Codex paths).
- [23] Running card shows `Stop`, completed/paused prompt-needed card shows `Clear`.
- [24] Paused/prompt-needed visual cue is rendered and color-highlighted.

### Title, layout, navigation, input, and selectors

- [25] Non-arena task title derived from meaningful summary (not opaque task ID).
- [27] Summary heuristics strip markdown/list prefixes.
- [29] Dashboard uses 3 columns on wide terminals (2 rows x 3 cols behavior).
- [30] Dashboard row scrolling is stable.
- [31] Moving from new-task area to tasks does not prematurely scroll draft off-screen.
- [33] Draft-only mouse actions work when draft is focused.
- [35] Shift+Enter newline behavior in draft input.
- [36] Ctrl+J alias newline behavior for terminals that emit it instead of Shift+Enter.
- [37] Repository modal accepts existing typed directory path.
- [38] Repository modal rejects missing/nonexistent typed path.
- [39] Repository modal shows manual path hint when list is empty.
- [40] Repository suggestions filter /tmp noise/missing/duplicates.
- [41] Repository modal suggests directories for typed path prefix.
- [42] Repository modal lists child directories at each typed path level.
- [43] Repository modal populates after background loading.
- [44] Branch modal accepts typed branch.
- [45] Branch modal populates after background loading.
- [46] Branch loading uses current draft repository.
- [47] Default draft is non-arena single Codex.
- [48] Default selection sanitizes cross-provider defaults and effort-suffixed IDs.
- [49] Arena opponent defaults prefer valid cross-provider pairings.
- [50] Arena opponent selection rejects same-provider pairing.
- [51] Agent catalog/model list auto-refreshes without dashboard restart.
- [52] Claude Opus 4.6 appears in default/fallback model labeling tests.

### AgentFS regressions tied to dashboard/task flows

- [59] AgentFS restart-readiness regression: orphan cleanup on restart.
- [60] AgentFS mount/unmount stub-host regression.

### Manual / environment-dependent scenarios

- [M1] Live Codex/Claude successful runs always transition `Running -> Completed -> Clear` (without error-path only).
- [M2] Claude OAuth-expired flow (`/login`) recovery works in real sessions.
- [M3] Real tmux wheel/scroll behavior works end-to-end in target terminal emulator + tmux client.

### Scenarios not yet formalized as dedicated automated tests

- [P1] "Every second task fails" intermittent launch pattern.
- [P2] Individual tasks failing after arena has run.
- [P3] Individual tasks failing even without arena usage.
- [P4] F1 return from agent window back to dashboard reliability.
- [P5] Branch selector behavior expectations for "in-place" launch mode semantics.

## Strategy: test at multiple layers

### Layer A (primary): headless stateful fuzzing of VM + Render contract

Why:

- Fast and deterministic
- Broad UI-state coverage (focus, modals, scrolling math, hit-testing, render paths)

Contract under test:

1. `ViewModel::update(Msg)` mutates state
2. `view::render(...)` + `modals::render_modals(...)` renders frame + hit-zones (`HitTestRegistry<MouseAction>`)
3. Follow-up inputs are generated from valid hit-zones (not guessed coordinates)

Key property:

- Every step is `input -> update -> render -> invariants`

### Layer B: scenario and golden regressions (keep + extend)

Keep focused snapshot/scenario tests and promote high-value fuzz findings into stable targeted tests.

### Layer C: tmux side-effect oracle harness (deterministic fake tmux)

Use a fake `tmux` binary + command transcript assertions to cover tmux behavior IDs.

- Verify command targets, ordering, and scope (`window` vs `pane`, session mapping, cleanup scope)
- Never touch real user tmux sessions in CI

### Layer D: process-level fuzz smoke (optional)

Spawn `tests/tools/mock-tui-dashboard` through `crates/tui-testing::TestedTerminalProgram` and send seeded key/resize streams to catch loop wiring and terminal plumbing issues.

### Layer E: AgentFS lifecycle harness (scenario-driven)

Use existing AgentFS test harness helpers to validate restart and mount/unmount regressions connected to dashboard workflows.

## Coverage mapping by layer

- Layer A target IDs: `16-24`, `25`, `27`, `29-31`, `33`, `35-36`, `47-50`
- Layer B target IDs: `37-46`, `51-52`, plus promoted fuzz counterexamples
- Layer C target IDs: `1-15`, `53-58`
- Layer E target IDs: `59-60`
- Manual target IDs: `M1-M3`
- Backlog formalization target IDs: `P1-P5`

## Implementation plan (phases)

### Phase 0: baseline ingestion and traceability

1. Define a canonical baseline catalog in test code:
   - stable case IDs (`1..60`, `M*`, `P*`)
   - owner layer (`A/B/C/D/E/manual/backlog`)
   - current status (`covered`, `partial`, `missing`)
2. Add a machine-readable coverage report emitted by tests (e.g. JSON in `target/...`) to make baseline drift obvious.

### Phase 1: deterministic test dependencies

1. TaskManager stubs
   - deterministic `launch_task` paths (single vs arena)
   - deterministic and bounded `task_events_receiver`
   - deterministic `get_initial_tasks` mixes for navigation/stop/delete paths
2. Enumerators
   - keep repo/branch/catalog/workflow lists small but non-trivial
3. Side-effects controls
   - Layer A/B runs with `TMUX` unset
   - Layer C runs with fake tmux script on `PATH` and explicit `TMUX` env
   - no clipboard/system calls in fuzz loops

### Phase 2: headless harness (Layer A)

Create reusable harness owning:

- `ViewModel`
- `ViewCache`
- `HitTestRegistry<MouseAction>`
- `ratatui::Terminal<TestBackend>`

Harness operations:

1. `apply_msg(msg)`
   - call `vm.update(msg)`
   - call render (dashboard + modals)
   - run invariants
2. `render_frame()`
   - clear/re-render each step (or honor `needs_redraw` if desired)
   - reset hit registry each frame
3. `valid_mouse_input()`
   - choose from actual hit-zones

### Phase 3: action model = user intents (not raw keycodes)

Define `Action` families:

- Draft actions: type, newline, open selectors, toggle arena, launch/options
- Modal actions: filter, move, accept, cancel, increment/decrement counts
- Task actions: select, stop, delete/clear, open, arena keep
- Global actions: tab/shift-tab, focus transitions, scroll, tick, resize
- Event actions: inject status/log/tool events to exercise sticky/prompt-needed semantics

State-aware generation:

- bias by active UI context (modal, draft, task card, filter bar)
- enforce per-case minimum behavior budget:
  - one launch attempt
  - one task interaction
  - one selector/modal interaction
  - one state/event transition

### Phase 4: invariants and oracles

Core invariants after every step:

- Index safety for all focused/selected indices
- Modal consistency (`modal_state` and `active_modal`)
- Scroll bounds and non-negative derived geometry
- Arena constraints (valid pairings, idempotent winner finalize)
- Render stability and hit-test safety

Behavioral invariants for baseline IDs:

- prompt-needed and completion action-label mapping (`Stop` vs `Clear`)
- sticky final-state handling
- stopped-state non-collapse
- summary/title sanitization invariants
- selector acceptance/rejection invariants for typed paths/branches

### Phase 5: tmux oracle harness (Layer C)

1. Build a reusable fake-tmux helper:
   - scripted responses for `list-windows`, `list-panes`, `list-sessions`, etc.
   - full command transcript log per test
2. Add targeted scenario generators for:
   - stale split target
   - shared-window rotation at pane capacity
   - arena keep/stop session mapping
   - clear/delete cleanup scope
   - renamed-window metadata fallback cleanup
3. Assert transcript semantics, not just "command was called".

### Phase 6: reproducibility, shrinking, and artifacts

1. Use `proptest` (or equivalent):
   - bounded sequence lengths
   - shrinking to minimal failure sequences
2. On failure print only:
   - log file path + size
   - repro artifact path (`seed`, actions, config)
3. Add deterministic replay test for repro artifacts.

### Phase 7: CI integration and budgets

- Fast default budget in CI
- heavier local runs via env vars:
  - `TUI_FUZZ_CASES`
  - `TUI_FUZZ_STEPS`
  - `TUI_FUZZ_SEED`
- keep compatibility with `just test-rust`

### Phase 8: process-level and AgentFS extensions

1. Process-level smoke (`Layer D`)
   - bounded seeded key/resize streams
   - assert process survives and screen remains parseable
2. AgentFS lifecycle scenarios (`Layer E`)
   - restart orphan cleanup checks
   - mount/unmount stub-host checks
3. Keep `[M1-M3]` as explicit manual gates until automation is reliable.

## Risks and mitigations

- Accidental real tmux manipulation:
  - default `TMUX` unset in fuzz suites
  - fake tmux only in isolated harness tests
- Nondeterministic event streams:
  - use deterministic stubs for fuzzing
- Runaway background tasks:
  - bounded channels and finite event bursts
- Crossterm stdout side effects:
  - avoid real terminal writes in headless tests
- Baseline drift:
  - track case IDs and layer ownership in generated coverage report

## Success criteria

- CI runs a small deterministic fuzz budget and catches regressions early.
- Every baseline ID has an explicit coverage status (covered/partial/missing).
- Failures are reproducible from a single artifact (`seed + action list + config`).
- tmux regressions are caught via transcript assertions before manual validation.
- Manual-only scenarios are clearly separated and reduced over time by promotion to automated tests.
