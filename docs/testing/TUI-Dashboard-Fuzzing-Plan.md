# TUI Dashboard Fuzzing Plan (Linux / `tui-linux-dashboard`)

## Goals

Build a comprehensive, deterministic fuzz test suite that exercises the TUI dashboard’s core user flows:

- Start new agent tasks: enter description, select repo path, branch, models/agents, advanced options, and launch
- Arena mode: select opponent model (or auto-pick), start, stop, and choose a winner (keep left/right)
- Task management: stop task(s), delete/clear tasks, open task info, and navigate between tasks
- Navigation & UX: focus changes, modals, autocomplete, scrolling, mouse hit-zones, and keyboard shortcuts
- Safety: ensure no panics, no out-of-bounds indices, and no runaway background tasks in tests

## Strategy: test at multiple layers

### Layer A (primary): headless stateful fuzzing of “VM + Render” contract

**Why:** Fast, deterministic, and hits the most surface area (focus, modals, scrolling math, hit-testing, render paths).

**Contract under test:**

1. `ViewModel::update(Msg)` (keyboard/mouse/tick) mutates state
2. `view::render(...)` + `modals::render_modals(...)` renders the frame and produces hit-zones (`HitTestRegistry<MouseAction>`)
3. Next inputs can be generated from **valid hit-zones**, rather than guessing coordinates

**Key property:** Every step is “input → update → render → invariants”.

### Layer B: scenario/golden tests (keep + extend)

Keep existing focused regression tests (goldens / snapshots) for specific screens and UI components. Use fuzzing to find new “interesting” sequences and promote them into stable scenario tests when useful.

### Layer C (optional): process-level fuzz smoke test

Spawn `tests/tools/mock-tui-dashboard` via `crates/tui-testing::TestedTerminalProgram` and send seeded key/resizes to catch wiring issues in the real loop/terminal plumbing. Keep this bounded and likely `#[ignore]` or feature-gated if it’s flaky.

## Implementation plan (phases)

### Phase 1: define deterministic test dependencies

1. **TaskManager stub (test-only)**
   - Deterministic `launch_task`:
     - success immediately
     - return 1 session id for normal launch
     - return 2 session ids when params imply arena (e.g. `models.len() == 2`)
   - Deterministic `task_events_receiver`:
     - closed receiver, or a small fixed burst of events then drop sender
     - never an infinite event stream in tests
   - Deterministic `get_initial_tasks`:
     - return a small mix of draft + active/completed tasks so stop/delete/scroll can run without launching

2. **Enumerators**
   - Use existing test enumerators where possible (workspace files, workflows, terms, repos/branches, agent catalog).
   - Keep lists small but non-trivial (enough to exercise filtering and selection).

3. **Side effects controls**
   - Ensure `TMUX` is unset inside fuzz tests to prevent any real `tmux` calls (`OpenTaskWindow` should take the guarded path).
   - Avoid any clipboard/system integrations (keep them as no-ops in tests).

### Phase 2: build the headless fuzz harness

Create a reusable harness type (test module) that owns:

- `ViewModel`
- `ViewCache` (or a test-safe alternative)
- `HitTestRegistry<MouseAction>`
- a `ratatui::Terminal<TestBackend>` for drawing into an in-memory buffer

Harness responsibilities:

1. `apply_msg(msg)`:
   - call `vm.update(msg)`
   - call `render_frame()` (render + modals)
   - run invariants

2. `render_frame()`:
   - clear and re-render each step (or only when `vm.needs_redraw`, matching production)
   - always reset hit registry each frame and collect the new zones
   - never touch real stdout/crossterm side effects from tests

3. “Valid mouse input” helpers:
   - pick an existing hit-zone (or pick by action class) and generate `Msg::MouseClick` using the recorded rect/coords
   - optionally: click the center of the rect for stability

### Phase 3: fuzz input model = user intents (not raw keycodes)

Define an `Action` enum expressing _intent-level_ interactions, e.g.:

- Draft: type text, open repo modal, open branch modal, open model modal, toggle arena, open launch options
- Modal: type filter text, move selection, accept/cancel, toggle group expand, choose enum value
- Tasks: select task, stop, delete, open info, keep left/right (arena), scroll
- Global: focus next/prev, tick, resize, quit/dismiss overlay

Then compile each `Action` into one or more `Msg` values (Key / MouseClick / Tick / Resize).

**State-aware generation:**

- If a modal is open: bias toward modal navigation + accept/cancel actions
- If autocomplete is open: bias toward its navigation/accept/dismiss actions
- If a task card is focused: bias toward stop/delete/info/winner actions
- Ensure a minimum “coverage budget” per case (with high probability):
  - at least one launch attempt
  - at least one task interaction (stop/delete/info)
  - at least one modal interaction (repo/branch/model or launch options)

### Phase 4: oracles/invariants (assertions after every step)

Beyond “no panic”, assert invariants like:

- **Index safety**
  - focused indices are in range for `draft_cards` / `task_cards`
  - modal `selected_index` is in range for `filtered_options` when non-empty
- **Modal consistency**
  - `modal_state == None` iff `active_modal.is_none()` (and settings dialog state is consistent)
  - inline enum popup state (if present) has in-range selection
- **Scroll bounds**
  - `scroll_offset <= task_list_max_row_offset`
  - max row offsets and visible heights are sane (never negative/underflow in derived calculations)
- **Arena invariants**
  - if an arena card exists, it has exactly two agents with `count == 1` and different providers
  - if winner is finalized, keep-left/right should be idempotent and never panic
- **Render invariants**
  - rendering after any step must succeed
  - hit registry can be hit-tested without panics

### Phase 5: reproducibility + shrinking + artifacts

1. Use `proptest` (or similar) for:
   - bounded sequence length (e.g. 200–1000 actions)
   - shrinking to minimal failing sequences

2. On failure, output **only**:
   - path + byte size of a unique per-test log file (per repo testing guidelines)
   - path of a reproduction artifact (seed + action list) saved to a deterministic location, e.g. `target/tui-fuzz-reproductions/...`

3. Add a deterministic “replay” helper/test:
   - load repro artifact
   - apply action sequence step-by-step and re-run invariants

### Phase 6: CI integration and runtime controls

- Keep fuzz tests fast by default in CI:
  - low case count and bounded action count
- Allow opt-in “heavier” runs locally via env vars:
  - `TUI_FUZZ_CASES`, `TUI_FUZZ_STEPS`, `TUI_FUZZ_SEED`
- Integrate with existing `just test-rust` flow (tests should run in the configured nix shell).

### Phase 7 (optional): process-level fuzz smoke test

- Spawn `mock-tui-dashboard` using `tui-testing`
- Send a seeded sequence of:
  - key presses
  - resizes
  - short waits/ticks
- Assertions:
  - process remains alive (no crash)
  - screen is parseable (vt100 parser continues to work)
- Keep bounded and likely `#[ignore]` unless it’s proven stable.

## Risks & mitigations

- **Accidental `tmux` shell-outs**: ensure `TMUX` is unset in fuzz tests; longer term, inject a “multiplexer” trait.
- **Non-deterministic mock event streams**: avoid `MockRestClient` randomness for fuzzing; use a deterministic stub.
- **Runaway background tasks**: keep event receivers closed or finite; avoid infinite loops in spawned consumers.
- **Crossterm stdout side effects (cursor style)**: ensure tests never call code paths that write to real stdout; add a test-safe cursor-style adapter if needed.

## Success criteria

- Fuzz suite reliably runs in CI with a small budget and catches panics/regressions early.
- Failures are reproducible from a single seed + action list.
- The suite covers the “basic functionality” surface: launch flows, modals, arena, stop/delete, scrolling, and selection changes, with meaningful invariants beyond “no crash”.
