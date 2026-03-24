---
title: TUI Live QA Automation - Implementation Plan and Status
started: 2026-03-24
last_updated: 2026-03-24
---

# TUI Live QA Automation - Implementation Plan and Status

This status file tracks the infrastructure needed to let an agent drive a live
Agent Harbor dashboard, capture the dashboard and individual agent panes, file
bugs from observed regressions, and rerun the same scenario set after fixes.

The initial phase assumes the operator starts `ah tui` manually. Automation
attaches to the live dashboard instead of owning dashboard startup.
Primary verification should use live authenticated agents so the runner can
inspect real agent panes rather than mock-only behavior.

## Goal

Build a "Playwright for the TUI" workflow that can:

- attach to a live dashboard that is already running
- drive dashboard interactions and agent-pane interactions deterministically
- capture dashboard and agent-pane screen state at each important step
- compare observed behavior against scenario expectations
- emit a bug bundle when a scenario fails
- rerun the same scenarios after rebuilding the dashboard and confirm fixes

## Current Starting Point

- Existing live QA shell driver: `scripts/qa-dashboard-live.sh`
- Existing master dashboard scenario catalog: `specs/Public/TUI-Dashboard-Test-Scenarios.md`
- Existing CLI-to-TUI bridge: `task.list`, `task.create`, `task.stop`, `session.list`, `session.status`, `session.inject_input`, `tui.refresh`
- Existing agent-pane input helper: `ah tui send-keys --session-id ...`
- Existing screenshot-oriented TUI harness code:
  - `tests/e2e-tests/agent-activity-integration/src/harness.rs`
  - `tests/e2e-tests/agent-activity-integration/src/e2e_harness.rs`

## Gaps To Close

- No structured scenario runner for a live manually-started dashboard
- No first-class artifact manifest for dashboard QA runs
- No unified capture pipeline for dashboard pane plus mapped agent panes
- No bug bundle format that an implementation agent can consume directly
- No fix-loop runner that reuses the exact failed scenarios against a rebuilt dashboard
- No compact focused-scenario manifest for a first live campaign
- The current CLI/control socket surface does not yet expose granular dashboard input and capture primitives
- No preflight/authentication contract for runs that depend on already-authenticated live agent providers

## Initial Constraints

- Phase 1 assumes the operator starts the dashboard manually in a dedicated tmux session/socket so automation can attach reliably.
- We do not attempt the full dashboard master list first. We start with a focused core pack of 5-10 scenarios, then expand it with a second 10-scenario tranche once the attach/input/capture path is stable.
- The first version should optimize for deterministic text/ANSI/tmux captures, not pixel-perfect image diffing.
- Richer CLI/control-socket commands are explicitly in scope when they reduce runner brittleness or remove ad-hoc tmux scripting.
- Primary wave-1 verification uses authenticated live agents with simple prompts. Mock agents may still be useful for debugging, but they do not satisfy the main verification goal because they do not exercise real agent-pane behavior.

## Preferred Automation Surface

Wave 1 should prefer semantically named `ah` commands over embedding raw tmux logic in the scenario runner whenever that improves clarity or stability.

Candidate additions:

- `ah tui inspect --json`
  - Return dashboard attach state, focused card/pane, active modal, tmux/socket metadata, and visible task/session IDs.
- Extend `ah tui send-keys`
  - Support `--target dashboard|active` in addition to the existing `--session-id`.
- `ah tui click`
  - Send clicks by stable `target_id` or explicit coordinates against `dashboard`, `active`, or a specific `session`.
- `ah tui capture`
  - Capture `dashboard`, `active`, or `session` targets in `plain|ansi|json` form.
- `ah task wait` / `ah session wait`
  - Provide stable polling/waiting primitives for the live runner.
- `ah qa live-run ...`
  - Optional higher-level wrapper once the lower-level primitives are stable.

The scenario runner may still use tmux directly in the first implementation, but the plan should bias toward moving reusable behaviors behind the CLI.

## Focused Scenario Pack (Wave 1 Core)

These are the first scenarios the live QA infrastructure must support end-to-end.
Wave 1 should run them primarily against authenticated live agent profiles with
minimal prompts so the runner can inspect real agent windows without depending
on long or fragile task instructions.

1. `LQ-001` Dashboard open/focus handoff
   References: `DS-105`
   Outcome: open a task window from the dashboard, confirm focus moves to the task window, then return to the dashboard with `F1`.

2. `LQ-002` Normal completion lifecycle
   References: `DS-041`, `DS-071`
   Outcome: launch a task, observe `Running -> Idle/Completed`, and confirm the card reaches a clearable terminal state.

3. `LQ-003` Interrupt is not kill
   References: `DS-106`, `DS-055`
   Outcome: interrupt a running task, confirm interrupt semantics are used, and verify the session behavior matches the expected reprompt/exit path.

4. `LQ-004` Clear removes completed work cleanly
   References: `DS-052`, `DS-054`
   Outcome: clear a completed task and confirm the card disappears and mapped session resources are cleaned up.

5. `LQ-005` Login/reprompt state is actionable
   References: `DS-070`
   Outcome: force a reprompt/login-needed style scenario and confirm the dashboard surfaces a clearable recovery state instead of a silent hang.

6. `LQ-006` Agent-pane prompt history
   References: `DS-088`
   Outcome: send follow-up input to an agent pane, use Up-arrow history, and confirm the pane behavior matches the expected PTY interaction.

7. `LQ-007` Agent-pane double-click isolation
   References: `DS-090`
   Outcome: double-click inside an agent pane and confirm the dashboard does not spawn a draft/task modal.

8. `LQ-008` Repository modal click-selection
   References: `DS-158`
   Outcome: open the repository selector, click a suggestion, and confirm the selected repository is accepted without full manual typing.

9. `LQ-009` Branch and repo metadata refresh on real activity
   References: `DS-245`, `DS-246`
   Outcome: perform repo/branch-changing agent actions and confirm the dashboard card metadata updates from live events.

## Focused Scenario Pack (Wave 1 Expansion)

These scenarios extend the initial core pack with another 10 high-signal checks
that focus on draft editing, selector acceptance, focus handoff, title
rendering, and agent selection. They are intended to run once the runner can
assert against plain dashboard/session captures in addition to structured JSON.

10. `LQ-010` Draft multiline entry via keyboard newline
    References: `DS-011`, `DS-012`
    Outcome: use the live dashboard keyboard path to insert a newline into the draft, confirm the draft stays focused, and verify the prompt remains multiline without launching.

11. `LQ-011` Repository modal accepts an existing typed directory path
    References: `DS-031`
    Outcome: open the repository selector, type a real existing path, press Enter, and confirm the modal closes with the draft repo field updated.

12. `LQ-012` Repository modal rejects a missing path but stays actionable
    References: `DS-032`, `DS-033`
    Outcome: type a nonexistent path into the repository selector, press Enter, and confirm the modal remains open with the manual-path guidance still visible.

13. `LQ-013` Branch modal accepts a typed branch name
    References: `DS-038`, `DS-039`, `DS-040`
    Outcome: open the branch selector, type a branch name, press Enter, and confirm the draft branch field updates without requiring arrow navigation.

14. `LQ-014` First dashboard click after `F1` return is honored
    References: `DS-110`, `DS-111`
    Outcome: open a task window, return with `F1`, click a dashboard control immediately, and confirm the first click is not lost to mouse-handoff suspension.

15. `LQ-015` Task Info modal exposes live task metadata
    References: `DS-006`
    Outcome: open the Task Info modal for a live task and confirm key metadata such as working directory is visible in the captured dashboard.

16. `LQ-016` Completed cards show the done cue and clear action
    References: `DS-014`, `DS-016`, `DS-017`
    Outcome: wait for a simple task to complete and confirm the card renders a visible done cue plus a `Clear` action instead of a running-state control.

17. `LQ-017` Title summary removes generic opener and markdown prefix noise
    References: `DS-020`, `DS-021`, `DS-080`, `DS-081`
    Outcome: launch a task whose prompt starts with a generic opener and markdown list prefix, and confirm the card title is the cleaned actionable sentence.

18. `LQ-018` Long task titles truncate at a sane word boundary
    References: `DS-243`
    Outcome: launch a task with a deliberately long first sentence and confirm the card title is truncated around the configured width without an awkward mid-word cut.

19. `LQ-019` Agent selector click applies the clicked live model
    References: `DS-027`, `DS-028`, `DS-029`, `DS-030`
    Outcome: open the agent selector, filter to a different live provider/model, click the option row, and confirm the draft agent label updates after the modal closes.

## Latest Live Run

- Date: 2026-03-24
- Dashboard instance: `qa-dev-loop-4`
- Attach mode: manual named-instance control socket
- Artifact root: `logs/tui-live-qa-full-20260324T104543Z`
- Scenario count executed: 19

Corrected scenario outcomes after reviewing artifacts:

- Pass: `LQ-001`, `LQ-003`, `LQ-006`, `LQ-008`, `LQ-011`, `LQ-014`, `LQ-015`, `LQ-017`, `LQ-018`
- Fail: `LQ-002`, `LQ-004`, `LQ-007`, `LQ-009`, `LQ-010`, `LQ-012`, `LQ-013`, `LQ-016`, `LQ-019`
- Blocked: `LQ-005`

Notes:

- The ad-hoc one-off runner script produced several false negatives (`LQ-003`, `LQ-014`, `LQ-015`, `LQ-017`, `LQ-018`) because the script itself had tuple/lambda bookkeeping bugs. The artifact review above corrects those outcomes.
- `LQ-002`, `LQ-004`, and `LQ-016` were originally filed as product failures, but follow-up investigation showed the pack was exercising interactive live Codex sessions with completion-style assertions. These scenarios need a non-interactive completion profile and a wait-for-clear step, not a dashboard code change.

## Verified Bug Backlog From `qa-dev-loop-4`

1. Natural completion does not surface a clearable terminal state.
   Affects: `LQ-002`, `LQ-004`, `LQ-016`
   Observed: simple "reply and stop" tasks remained `running`, never exposed `Clear`, and therefore could not complete the normal clear lifecycle without manual interrupt/cleanup.

2. Active-pane click automation is still unsupported once the agent pane is active.
   Affects: `LQ-007`
   Observed: `ah tui click --target active ...` failed with `Active-pane clicks are currently supported only when the dashboard pane is active`, blocking Playwright-style agent-pane click verification.

3. Live repo/branch metadata does not refresh from agent activity.
   Affects: `LQ-009`
   Observed: the live agent pane showed the branch-switch command executing, but the dashboard card metadata stayed on the old branch/repository values.

4. Draft multiline capture is not stable immediately after `Ctrl+J`.
   Affects: `LQ-010`
   Observed: the draft remained focused and did not launch, but the immediate dashboard capture truncated the second line (`second l` instead of `second line`), indicating redraw/input-settle issues in the multiline draft path.

5. Repository selector missing-path rejection lacks visible actionable guidance.
   Affects: `LQ-012`
   Observed: entering a definitely missing path kept the repository selector open, but the expected `Tip:` / `directory path` guidance was not visible in the captured UI state.

6. Typed branch acceptance does not update the draft branch field.
   Affects: `LQ-013`
   Observed: entering `main` and pressing Enter closed the branch selector, but the draft branch field did not switch to `main`.

7. Agent selector row clicks can land on the wrong filtered model.
   Affects: `LQ-019`
   Observed: the filtered click intended for `GPT-5.2 Codex (medium)` closed the selector but left the draft on a different Codex model (`GPT-5.2 Codex (extra-high thinking)`), so click targeting/model application is still not deterministic.

## Follow-Up Fix Status

- Fixed in code:
  - dashboard key input now has a control-socket path with redraw acknowledgement, so modal filtering and multiline draft entry no longer depend on raw tmux key timing
  - dashboard automation inspect now exposes draft text, modal input/options, inline modal messages, and stable modal option target ids for runner assertions
  - repository selector now renders visible inline hint/error text for typed path entry
  - repository and branch specialized modal key handling now refreshes the legacy filtered options used by the automation layer
  - `ah tui click --target active` now falls back to a tmux pane-selection route instead of hard-failing when an agent pane is active
- Deferred product bug:
  - `LQ-009` live repo/branch metadata propagation from real agent activity
- Reclassified verification issues:
  - `LQ-002`, `LQ-004`, `LQ-016` should use a non-interactive completion profile plus explicit wait-for-clear verification
  - `LQ-010` should assert draft text via `tui.inspect` and treat pane capture as artifact evidence, not as the source of truth for multiline text
  - `LQ-013` must explicitly switch the draft working-copy mode away from `in-place` before asserting free-text branch selection
  - `LQ-019` should click the exact stable modal option id discovered from `tui.inspect`, not a hard-coded row index

## Run Artifact Contract

Every live QA run should produce a timestamped run directory containing:

- `manifest.json`
  - branch, commit SHA, binary path, build timestamp, scenario pack, operator-supplied attach parameters, selected live-agent profile, authentication preflight result
- `summary.json`
  - per-scenario result, duration, primary failure reason, bug bundle path if failed
- `dashboard/`
  - per-step plain-text pane capture
  - per-step ANSI-preserved pane capture
  - tmux window/session metadata snapshots
- `sessions/<session_id>/`
  - per-step pane captures for each mapped agent session
  - session status snapshots from `ah session status --json`
  - optional logs/events snapshots when useful
- `bugs/`
  - one bundle per failure with concise repro metadata and artifact links

Tests and harness runs must print only compact summaries on success and artifact paths on failure.

## Milestones

### M0 - Manual Attach Contract

- **Deliverables**
  - Define the initial attach contract for a manually-started dashboard.
  - Require a dedicated tmux socket/session for the live dashboard in wave 1.
  - Add a run manifest schema so every QA run records the attach parameters and binary provenance.
  - Define preflight checks for required live-agent authentication before any scenario starts.
- **Verification**
  - [ ] Smoke attach: the runner detects a live dashboard and fails fast with an actionable error when it cannot.
  - [ ] `ah task list --json` and `ah session list --json` return valid JSON against the live dashboard during an attached run.
  - [ ] First dashboard capture is written to the run directory before any scenario steps execute.
  - [ ] The runner fails fast with an actionable authentication error when the selected live provider is not already authenticated.

### M1 - Live Driver And Action Layer

- **Deliverables**
  - A single runner that can drive:
    - dashboard keyboard input
    - dashboard mouse input
    - task/session control through `ah` CLI subcommands
    - agent-pane input through `ah tui send-keys` and tmux targeting
  - Add granular CLI helpers where raw tmux targeting would otherwise leak into scenario definitions.
  - Stable waiting primitives that combine CLI state polling with screen-pattern polling.
  - Deterministic attach arguments for dashboard tmux socket/session and terminal size.
- **Verification**
  - [ ] Driver can perform `LQ-001` and `LQ-002` end-to-end against an authenticated live agent without manual intervention after attach.
  - [ ] Dashboard-input commands emit stable JSON or well-defined exit codes on success and failure.
  - [ ] Driver emits per-step action logs with timestamps and target pane/session metadata.
  - [ ] Failures stop the current scenario, preserve artifacts, and continue to the next scenario unless `--fail-fast` is set.

### M2 - Capture And Comparison Pipeline

- **Deliverables**
- Dashboard capture helpers for plain text, ANSI-preserved text, and normalized screen content.
- Agent-pane capture helpers keyed by live `session_id` and resolved tmux window/pane metadata.
- Prefer CLI capture commands for reusable dashboard/session capture paths; fall back to tmux only where no CLI primitive exists yet.
- Optional normalization reuse from the existing agent-activity screenshot harness where it improves diff quality.
- Plain-capture assertion helpers for `textContains` / `textNotContains` style checks so draft text, modal copy, and card titles can be verified without pixel diffs.
- **Verification**
  - [ ] Every scenario step that asserts UI state stores both dashboard and relevant agent-pane artifacts.
  - [ ] Capture commands can target dashboard and session panes independently.
  - [ ] Artifact names are deterministic within a run and grouped by scenario and step.
  - [ ] On failure, the console output prints only the scenario ID, failing step, and artifact paths.

### M3 - Focused Scenario Pack Runner

- **Deliverables**
  - Encode the Wave 1 scenario pack as structured data rather than shell-only imperative logic.
  - Each scenario must declare:
    - referenced DS IDs
    - preconditions
    - actions
    - expected dashboard capture points
    - expected agent-pane capture points
    - pass/fail assertions
  - Support selective rerun by scenario ID.
- **Verification**
- [ ] The runner can execute all `LQ-001` through `LQ-009` in one pass.
- [ ] The runner can execute `LQ-010` through `LQ-019` once plain-capture text assertions are wired into the scenario engine.
  - [ ] The runner can rerun a single scenario without rewriting the command sequence.
  - [ ] At least one intentionally broken expectation produces a clean failing bug bundle.

### M4 - Bug Bundle And Triage Output

- **Deliverables**
  - A machine-readable and human-readable bug bundle format.
  - Each failure bundle should include:
    - scenario ID and DS references
    - short failure summary
    - observed vs expected notes
    - exact artifact paths
    - branch and commit SHA
    - suggested repro command
  - Dedup key for repeated failures in the same scenario/step/assertion.
- **Verification**
  - [ ] Every failing scenario emits exactly one bug bundle.
  - [ ] Bug bundles are concise enough for an implementation agent to consume directly.
  - [ ] Summary output links each failed scenario to its bug bundle path.

### M5 - Fix Loop And Reverification

- **Deliverables**
  - A rerun mode that:
    - rebuilds the requested binaries
    - attaches to a newly started dashboard
    - reruns the previous scenario pack or only previous failures
    - compares new results with the previous run summary
  - Regression guard: previously passing scenarios must stay green.
- **Verification**
  - [ ] Reverify mode can rerun only prior failures from a baseline run.
  - [ ] Reverify mode reports `fixed`, `still failing`, and `regressed` buckets.
  - [ ] A full rerun after a rebuild can prove that a previously failing scenario now passes with fresh artifacts.

### M6 - Higher-Level QA CLI

- **Deliverables**
  - Consolidate the lower-level attach, input, capture, and rerun primitives behind a dedicated QA-oriented CLI entrypoint once the lower-level pieces are stable.
  - Keep the initial runner architecture compatible with either tmux-backed or control-socket-backed dashboard driving.
- **Verification**
  - [ ] QA entrypoint can run the focused scenario pack from a saved manifest.
  - [ ] Lower-level commands remain independently testable and scriptable.
  - [ ] The live runner can swap dashboard input/capture backends without changing scenario definitions.

## Recommended Implementation Order

1. M0 attach contract
2. M1 live driver
3. M2 capture pipeline
4. M3 focused scenario pack
5. M4 bug bundles
6. M5 fix loop
7. M6 higher-level QA CLI after the lower-level automation primitives settle

## Key Source Files To Reuse Or Extend

- `scripts/qa-dashboard-live.sh`
- `specs/Public/TUI-Dashboard-Test-Scenarios.md`
- `specs/Public/TUI-Live-QA-CLI.md`
- `tests/scenarios/tui-live-qa/wave1_manual_attach.yaml`
- `crates/ah-cli/src/task.rs`
- `crates/ah-cli/src/session.rs`
- `crates/ah-cli/src/tui.rs`
- `crates/ah-cli/src/tui_bridge.rs`
- `crates/ah-core/src/control_socket.rs`
- `crates/ah-tui/src/dashboard_loop.rs`
- `tests/e2e-tests/agent-activity-integration/src/harness.rs`
- `tests/e2e-tests/agent-activity-integration/src/e2e_harness.rs`

## Out Of Scope For Wave 1

- Full automation of starting/stopping the dashboard process
- Full 248-scenario master-list coverage
- Pixel-perfect image regression testing for the entire dashboard
- Multi-OS live dashboard runs
- Non-tmux live dashboard attachment
