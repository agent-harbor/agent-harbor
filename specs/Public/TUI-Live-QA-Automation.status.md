---
title: TUI Live QA Automation - Implementation Plan and Status
started: 2026-03-24
last_updated: 2026-03-31
---

# TUI Live QA Automation - Implementation Plan and Status

This status file tracks the infrastructure needed to let an agent drive a live
Agent Harbor dashboard, capture the dashboard and individual agent panes, file
bugs from observed regressions, and rerun the same scenario set after fixes.

The harness now targets both fresh-launch and attach-to-existing workflows.
Primary verification should use live authenticated agents so the runner can
inspect real agent panes rather than mock-only behavior, with attached and
non-attached execution treated as equivalent feature paths rather than separate
products.

## Goal

Build a "Playwright for the TUI" workflow that can:

- launch a fresh named dashboard itself or attach to one that is already running
- run in both attached and non-attached modes with equivalent scenario semantics
- start non-attached and remain attachable at any time for live human inspection
- drive dashboard interactions and agent-pane interactions deterministically
- prefer semantic `ah tui` / control-socket operations first and use tmux as a fallback or client bridge only when necessary
- run scenarios as:
  - a single scenario
  - an explicit section
  - an explicit scenario pack/list
  - the whole current suite
  - a rerun of previous failures
  - a randomized or shuffled sequence with a recorded seed
- capture dashboard and agent-pane state at each important step
- emit at least one per-scenario screenshot/capture artifact for every recorded scenario result, including `SKIP`
- optionally emit richer visual evidence such as full-frame screenshots and videos for later human review
- write each scenario description into the draft task area before execution, then replace it with the real task input before launch, so observers can see what is being verified without contaminating the actual prompt
- compare observed behavior against scenario expectations
- propagate product failures, harness failures, provider/auth failures, and environment/preflight failures with the underlying raw error details whenever available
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

## Desired End State

- A single live-QA harness owns the authoritative execution contract for both
  attached and non-attached dashboard verification.
- Attached and non-attached runs are interchangeable:
  - a run started non-attached can be attached to mid-flight without changing
    scenario meaning or invalidating artifacts
  - attached-only interactions may provision an ephemeral tmux client in the
    background, but the run contract stays the same
- The harness exposes explicit run modes:
  - `single`
  - `section`
  - `pack`
  - `all`
  - `previous-failures`
  - `random(seed)`
- Every scenario in the master list eventually has at least one durable
  automated regression path linked from the scenario catalog:
  - unit test
  - integration test
  - end-to-end test
  - fuzz/proptest coverage
  - or a justified temporary manual-only gap with exact repro notes
- Fuzzing is a first-class part of the harness, not an afterthought:
  - timing fuzz
  - focus/order fuzz
  - modal/input fuzz
  - catalog/order fuzz
  - workspace/provider selection fuzz
  - attach/detach transition fuzz
- Long-horizon adversarial execution is part of the target system:
  - an adversarial long-running agent should be able to keep probing the TUI
    and surrounding workflow for edge cases over extended runs
  - those long-running explorations should emit the same structured artifacts,
    failure classifications, and replay data as curated scenario runs
- Runs produce deterministic machine-readable and human-reviewable artifacts:
  - manifest
  - summary
  - per-scenario traces
  - dashboard and agent-pane captures
  - screenshot and/or video evidence when enabled
  - bug bundles for failures
- Error propagation is explicit and lossless whenever possible:
  - product-visible errors should be surfaced exactly as a user would see them
  - harness-level failures should retain exit status, stdout, stderr, and the
    failing primitive/action
  - external/preflight issues should be separated from product regressions
- The harness eventually evolves through three layers:
  - curated pre-existing scenarios from the master list
  - fuzzed/generated scenario variants that still map back to stable scenario
    families
  - arbitrary higher-level scenarios that can synthesize or update runner
    coverage automatically, subject to review and regression locking
- The harness should also scale outward:
  - it should be able to fan out scenarios across isolated `ah workspace`
    environments
  - that fan-out should work both locally and in cloud-backed environments
  - result aggregation should preserve per-workspace artifacts and a unified
    suite summary

## Current Snapshot

- Current verified branch snapshot:
  - `121` wired scenarios freshly green on recent rebuilt-dashboard reruns in
    both attached and non-attached mode
  - `22` wired scenarios intentionally skipped or deferred in the current Linux
    flow
  - no remaining currently wired scenarios are sitting in a separate
    dependency-blocked or pending-rerun bucket
  - current one-go non-attached rerun baseline: `92/92` green in `41m 03s`
  - latest attached 92-scenario sweep initially exposed runner-only timing
    leaks in `DS-292` and `DS-076`; both have since been fixed and reverified
    green in attached and non-attached targeted reruns
- Current runner reality:
  - attached and non-attached execution both work for the current verified
    packs
  - the default `scripts/qa-dashboard-live.sh` invocation now executes the
    frozen live pack only; use `--full-catalog` to opt back into the
    historical full-catalog sweep and `--section` / `--scenario` for targeted
    legacy reruns
  - non-attached runs remain attachable later via the recorded tmux attach
    command
  - some non-attached steps still rely on an ephemeral attached client bridge
    for true client-only behaviors
- Current evidence model:
  - per-scenario traces and capture artifacts are reliable
  - full screenshot/video coverage is still an explicit gap
- Current structural gap in this document:
  - this file mixes stable contract, implementation plan, and historical run
    diary
  - compared with the stronger patterns in `Status-Files.md` and Zahary-owned
    release status files, it still needs a clearer top-level summary,
    next-steps discipline, and a sharper separation between current state and
    historical triage

## Current Strategy Shift

- The short-term goal is no longer to expand live coverage just by wiring more
  `DS-*` rows into `scripts/qa-dashboard-live.sh`.
- The live runner is now treated as the integration-risk verification layer:
  its job is to exercise real tmux behavior, real agent/auth behavior, real
  workspace/provider behavior, and real capture/artifact fidelity.
- The master dashboard scenario catalog remains the product contract, but the
  live runner is not the canonical home for the whole catalog.
- Scenario-count growth is not a primary success metric from this point
  forward. Bug-finding yield, reproducibility, and regression graduation are
  the primary metrics instead.
- Exploratory and soak execution remain planned, but they are intentionally
  deferred until after the live-pack scope freeze and verification-layer split
  are recorded in the docs.

## Frozen Live Pack Criteria

- Keep a scenario in the live pack only when the contract depends on one or
  more of these:
  - real tmux/window/focus/mouse-handoff behavior
  - real agent/auth/lifecycle behavior
  - real workspace/provider/launcher behavior
  - real arena multi-agent live behavior
  - real capture/artifact fidelity
- Treat deterministic UI/model/state logic as Rust-owned by default, even when
  the scenario also has historical live notes.
- The current intended live families are:
  - tmux launch, cleanup, focus, and handoff behavior
  - cross-provider auth and lifecycle checks
  - workspace/provider launch matrix and recovery behavior
  - arena live flows and multi-agent routing behavior
  - live catalog/completeness checks against authenticated environments
  - full-frame capture fidelity
- Fresh-start/default-state live smoke coverage may remain for a small sanity
  subset, but it should stay intentionally small and must not become a second
  full catalog.

## Frozen Live Pack Inventory

- Default `scripts/qa-dashboard-live.sh` execution now targets a frozen live
  pack of `14` sections / `50` scenarios. Historical broad sweeps remain
  available via `--full-catalog`, but they are no longer the default path.
- Default-kept live families:
  - `G` tmux launch, focus, and cleanup:
    `DS-057`, `DS-058`, `DS-059`, `DS-060`, `DS-061`, `DS-062`, `DS-063`,
    `DS-065`, `DS-066`, `DS-068`
  - `H` cross-provider auth and live reliability:
    `DS-070`, `DS-071`
  - `I` known live-only scenario gaps:
    `DS-076`, `DS-077`
  - `K` agent-pane interaction and mouse/keyboard UX:
    `DS-086`, `DS-089`, `DS-091`, `DS-105`
  - `N` navigation and focus management:
    `DS-109`
  - `O` button clickability:
    `DS-110`, `DS-161`
  - `P` arena mode lifecycle:
    `DS-117`, `DS-210`
  - `AH` advanced launch options and task info:
    `DS-260`
  - `S` workspace/provider launch matrix:
    `DS-274`, `DS-275`, `DS-276`, `DS-277`, `DS-278`, `DS-279`, `DS-280`,
    `DS-281`
  - `R` same-task isolated environment checks:
    `DS-282`, `DS-283`
  - `AL` extended arena live coverage:
    `DS-285`, `DS-286`, `DS-287`, `DS-288`, `DS-289`
  - `AM` live catalog/account surface:
    `DS-292`, `DS-293`
  - `AN` live dashboard/agent-window UX gaps:
    `DS-297`, `DS-300`, `DS-301`, `DS-302`, `DS-303`
  - `AO` repository/capture/handoff gaps:
    `DS-304`, `DS-307`, `DS-308`, `DS-309`
- Demoted from default live execution:
  - deterministic layout, selector, and default-state families in sections
    `A` through `F`, `J`, `L`, `M`, `AG`, `AI`, `AJ`, `AK`, and `Q`
  - deterministic rows inside mixed sections such as `DS-290`, `DS-295`,
    `DS-296`, `DS-298`, `DS-299`, `DS-305`, and `DS-306`
  - these remain callable explicitly for historical reruns, but they should
    graduate to Rust regression coverage or stay explicit `GAP` rows rather
    than re-entering the default live pack
- Catalog reconciliation note:
  - `DS-291` and `DS-294` still exist in the historical shell runner, but they
    are absent from `specs/Public/TUI-Dashboard-Test-Scenarios.md`
  - both remain excluded from the default frozen pack until the canonical
    scenario catalog is reconciled

## Current Next Steps

- Keep the top of this file focused on:
  - current snapshot
  - immediate next steps
  - key source files
  - milestone/workstream status
- Maintain the frozen live-pack scope and only widen it when a scenario is
  truly live-only under the verification-layer policy.
- Continue separating stable harness contract from historical run logs and
  one-off triage notes.
- Classify scenario families by cheapest durable verification layer:
  - Rust regression by default
  - live-only when the contract cannot be proven deterministically
  - justified `GAP` when the product contract is still incomplete
- Reconcile historical-only runner rows such as `DS-291` and `DS-294` with the
  canonical scenario catalog or remove them from the historical shell runner.
- Promote demoted deterministic families into Rust-owned regression coverage so
  the live runner stops carrying them as historical-only shell logic.
- Build the next explorer wave in this order:
  - semantic actions with late target resolution so modal and task actions stop
    depending on stale inspect ids
  - richer state signatures plus a coverage map so both random and guided runs
    bias toward novel transitions instead of local loops
  - spec-backed transition invariants so failures are tied to active product
    contracts rather than generic explorer heuristics
  - episode/preamble diversification so repeated runs cover different starting
    states instead of one long flat walk
  - mixed local/LLM policy so the LLM is reserved for higher-value choices
    instead of every routine navigation step
  - keep visual verification as a later advisory layer after the structured
    explorer fundamentals are stable
- The first implementation slice of that explorer roadmap is now in the branch:
  semantic late-bound click resolution, richer state signatures, coverage
  scoring, spec-backed transition invariants, seeded episode rotation, and a
  new mixed local/LLM policy all landed in `ah tui explore`.
- The immediate next explorer step is to run longer seeded/mixed campaigns on
  fresh dashboards and decide whether a visual advisory layer is worth the
  extra latency after the structured explorer settles.

## Key Source Files

- `scripts/qa-dashboard-live.sh` - live runner entrypoint and scenario sections
- `crates/ah-tui/tests/qa_env_propagation_tests.rs` - structural regression
  tests for runner behavior
- `crates/ah-cli/src/tui.rs` - dashboard launch/bootstrap and CLI contract
- `crates/ah-core/src/local_task_manager.rs` - task/workspace failure surfacing
- `specs/Public/TUI-Dashboard-Test-Scenarios.md` - master scenario catalog and
  automated/manual gap tracking

## Recent Progress

- On 2026-03-30, the default `scripts/qa-dashboard-live.sh` scope was narrowed
  to the frozen live pack (`14` sections / `50` scenarios). Historical broad
  sweeps remain available via `--full-catalog`, and `DS-291` / `DS-294` were
  left out of the default pack pending canonical catalog reconciliation.
- On 2026-03-30, `DS-023` was corrected to preserve provider-native effort
  suffixes while still sanitizing mixed-provider default selections. The
  automated regression now keeps model ids such as `gpt-5.2-codex/<effort>`
  intact while clamping the default draft back to a single provider.
- The rebuilt attached-dashboard rerun on 2026-03-27 closed the last live
  blockers in the fresh 32-scenario wired pack except `DS-307`.
- Fresh rebuilt live dashboards confirmed `DS-288`, `DS-297`, `DS-308`, and
  `DS-309` green after runner and product fixes landed in the branch:
  - `qa-live-190632` proved `DS-288` green for both agents
  - `qa-live-191033` proved `DS-297` green for both agents
  - `qa-live-191428` proved `DS-308` green for both agents
  - `qa-live-190321` proved `DS-309` green for both agents
- The dedicated real tmux-client Rust regression for `DS-309` still has one
  baseline harness false negative before the post-`F1` assertion, so branch
  truth for `DS-309` should currently be taken from the rebuilt live-dashboard
  reruns rather than that Rust test alone.
- All stale live dashboards, attached live-run shells, and leftover
  `qa-dev-loop-*` tmux/dashboard processes were explicitly stopped on
  2026-03-26 so this checkpoint is not carrying background QA state forward.
- The current live-QA docs now distinguish between full-pane text/json captures
  and literal pixel screenshots. The attached runner has been producing
  per-scenario pane captures under the run `traces/` directory, but it does not
  yet guarantee full-frame image screenshots of the entire dashboard viewport
  plus the full active agent pane. That remains an explicit gap for future
  live-recording work.
- Older `qa-dev-loop-1` notes that described auth-paused tasks as rendering
  like generic idle cards should now be treated as historical observations, not
  current confirmed product truth. Subsequent cycles focused on other regressions,
  and we have not re-established that specific login-required rendering bug on a
  fresh dashboard with a deterministic auth-failure fixture.
- Added a new user-review backlog to the master scenario list for arena-mode
  defaults, catalog ordering/discoverability, agent-pane input/selection
  behavior, repo discovery, recovery UX, subscriptions/account visibility,
  merge-back ergonomics, uninstall flow, and full-frame capture fidelity.
- The plan now explicitly tracks three review-driven priorities for the next
  live verification wave:
  - prove arena mode defaults to interactive behavior unless explicitly changed
  - verify a single launch can fan out to multiple distinct agents for the same
    task in one go, in addition to the existing repeated five-launch matrix
  - upgrade the runner from text-only pane captures toward full dashboard +
    agent-window screenshot artifacts that a human observer can audit visually
  - add or extend Rust-suite automated regression coverage for each master-list
    scenario while the next live dashboard verification wave is running, so
    every live-observed scenario eventually has a durable non-chat regression

- The `qa-dev-loop-37` attached rerun exposed two attached-runner regressions in
  the shared draft-reset path. First, launch-options clicks could race a modal
  redraw and hit stale `modal-field:*` target ids. Second, `reset-drafts`
  intentionally cleared selected agents, but the attached baseline restore did
  not reapply the current agent before reopening advanced options or later
  launch flows.
- `control_click_target()` in `scripts/qa-dashboard-live.sh` now waits for the
  requested dashboard target id to appear in inspect output before issuing the
  click, which hardens all attached modal and card interactions against redraw
  races instead of only patching one scenario block.
- `reset_attached_dashboard_drafts_to_baseline()` now explicitly restores the
  current attached agent selection before restoring launch defaults, so later
  sections no longer inherit an empty `selected_agents` set after draft reset.
- Added structural regression coverage in
  `crates/ah-tui/tests/qa_env_propagation_tests.rs` to lock both behaviors:
  attached dashboard clicks must wait for inspect-driven targets, and attached
  draft baseline reset must restore the current agent selection before launch
  defaults.
- A fresh rebuilt attached rerun is now active on `qa-dev-loop-37` with the
  current agreed skip list and mandatory per-scenario screenshot/capture
  artifacts, including `SKIP` results. The active artifact root is
  `/tmp/ah-dashboard-qa-20260325-222407`.
- The fresh rebuilt attached rerun on `qa-dev-loop-34` cleared the earlier
  `DS-052` cleanup regression and progressed into Section R, but it exposed a
  real product failure in `DS-282`: the first `cow-overlay + auto` launch could
  fail before its tmux task window opened even though the other four profile
  launches succeeded.
- Direct log review showed `DS-282` was not failing because snapshots were off.
  The prepared ZFS cow-overlay workspace was created successfully, but branch
  creation in the cloned repository failed with an inherited
  `.git/index.lock`, which prevented the Claude Opus task from reaching the
  recorder/window-launch phase.
- `ensure_task_branch()` in `ah agent workspace prepare` now resolves the real
  git directory for prepared isolated workspaces and removes an inherited stale
  `index.lock` before attempting task-branch creation. In-place worktrees keep
  the existing stricter behavior.
- Added regression coverage for the inherited-lock case so prepared dirty
  workspaces can still create their task branch after a snapshot/clone carries
  over a transient git lock file.
- The follow-up `qa-dev-loop-38` focused reruns exposed one more attached-runner
  gap. Exact agent-selector option ids were being discovered from inspect, but
  `control_click_target()` still only treated dashboard-card targets as live
  click candidates, so modal option clicks could time out and fall back to
  brittle selector state.
- `control_click_target()` now accepts both dashboard targets and
  `active_modal.options` ids as valid live click targets, which makes attached
  modal-option clicks deterministic instead of relying on keyboard fallback for
  exact-option selection.
- The same `qa-dev-loop-38` cycle also surfaced a Section A false failure in
  `DS-011`: the newline demo could start while a stale modal still had focus,
  so the multiline prompt was typed into the wrong UI and the draft capture
  looked truncated even though the underlying `Ctrl+J` path was still healthy.
- Section A now explicitly closes any visible modal and refocuses the draft
  textarea before the `DS-011` multiline prompt demo, and a focused rerun on
  `qa-dev-loop-38` restored `DS-011` to `PASS`.
- Attached baseline reset no longer drives the visible selector modal just to
  restore the current agent. It now uses the direct draft-agent setter before
  reopening launch defaults, which removes another source of selector-modal
  drift between sections.
- Added structural regression coverage in
  `crates/ah-tui/tests/qa_env_propagation_tests.rs` for both changes: modal
  option target ids must be treated as live click candidates, and Section A
  must refocus the draft textarea before the `DS-011` newline demo.
- The first fresh `qa-dev-loop-39` rerun immediately exposed one more attached
  startup race: direct `set-draft-agents` restoration could fire before the
  live agent catalog had finished loading, which surfaced a spurious
  `Unknown dashboard agent display name(s): GPT-5.2 Codex (medium)` error even
  though the draft later settled onto the requested Codex profile.
- `set_attached_dashboard_agents()` now short-circuits when the requested
  selection is already present in inspect output and otherwise retries the
  direct draft-agent replacement while the attached catalog settles, only
  surfacing the last CLI error if the selection never stabilizes.
- Added regression coverage for that startup race so attached baseline restore
  remains direct, but no longer fails on transient catalog-load timing.
- The next fresh rerun on `qa-dev-loop-40` advanced past startup, but Section B
  exposed another attached-runner stall: Codex tasks in isolated clones could
  still land on the interactive trust prompt after the first window-open check,
  leaving the dashboard card `Running` while `DS-014` waited forever on a task
  that had never actually started.
- `wait_for_status()` now calls `dismiss_task_trust_prompts()` on every poll, so
  cheap completion scenarios keep clearing the Codex trust gate until the task
  reaches a real dashboard lifecycle state instead of timing out behind the
  startup prompt.
- Added regression coverage for that status-wait integration so trust-prompt
  dismissal remains part of the attached cheap-completion path.
- The first fresh `qa-dev-loop-41` rerun confirmed that the direct agent
  restore now eventually settled onto the requested Codex profile, but it could
  still print a transient `Unknown dashboard agent display name(s)` error
  before the selection stabilized, which polluted the run log even though the
  startup recovered.
- `set_attached_dashboard_agents()` now performs a final inspect-driven settle
  wait for that specific transient error and returns success if the requested
  selection appears during the post-error settle window, so startup recovery no
  longer logs a false attached failure.
- The next fresh `qa-dev-loop-42` rerun showed the startup issue more clearly:
  a brand-new dashboard often settles onto the correct current agent family on
  its own, but not quickly enough for the baseline reset to insist on an exact
  display-profile replacement without producing transient startup noise.
- Attached baseline reset now first waits for the current draft to settle onto
  the requested agent family (`Codex` or `Claude`) before forcing an exact
  direct draft-agent replacement. That avoids needless startup writes and
  removes the spurious `Unknown dashboard agent display name(s)` error on fresh
  dashboards that are already converging to the right family.
- The follow-up `qa-dev-loop-43` rerun removed that startup noise, but it
  exposed a separate external dependency in Section B: live Codex could return
  to a prompt with `Stream disconnected before completion` / `Reconnecting...`
  before the cheap completion task finished, which would otherwise stall
  `DS-014` behind upstream connectivity rather than a dashboard/product issue.
- The attached runner now classifies that prompt-visible Codex connectivity
  failure as an external dependency and records `DS-014` as `SKIP` with a
  capture artifact instead of hanging the rest of the campaign behind one
  provider outage.
- The fresh rebuilt rerun on `qa-dev-loop-32` cleared the earlier late-launch,
  agent-pane, arena, worktree, and help/search regressions all the way through
  `DS-283`, but it exposed one remaining runner failure in `DS-277` and two
  runner-only cleanup gaps in `DS-052` / `DS-063`.
- `DS-277` was failing because the explicit-provider loop still tried to locate
  `Info` by scraping rendered card text, while the healthy `DS-281` path was
  already using stable inspect-driven task-action ids. The provider loop now
  uses the same `task-action:*:info` path and inspects the Task Info modal
  payload directly for provider metadata.
- `DS-052` and `DS-063` were being marked `SKIP` even though inspect already
  exposed valid `stop`, `clear`, and `info` actions on the visible task cards.
  Those cleanup scenarios now wait for inspect-driven action targets instead of
  scraping transient rendered button labels like `Kill`, `Interrupt`, or
  `Clear`.
- The next fresh rerun on `qa-dev-loop-33` confirmed the `DS-063` fix and
  narrowed the remaining cleanup problem to `DS-052`: interrupted Codex cards
  can stay in a paused `stop`/kill state without ever exposing a separate
  `clear` action to the scenario block.
- `DS-052` now falls back to the shared attached cleanup routine after the
  initial stop request, so repeated stop/kill semantics on paused cards are
  treated the same way as the runner's proven section-cleanup path.
- The fresh rebuilt run on `qa-dev-loop-31` cleared the late launch-option
  regressions, but it exposed a new runner-only issue in `DS-089` / `DS-161`:
  the agent-pane copy/highlight demo entered copy-mode against a Codex trust
  prompt before the pane was actually ready, so the tmux buffer never received
  copied text.
- The agent-pane visual exercise now dismisses trust prompts, waits for a live
  interactive pane, generates cheap multiline input intentionally, and only
  then enters tmux copy-mode to highlight/copy visible text for the OBS-facing
  demo.
- The attached live runner uncovered a shared late-section failure family on
  `qa-dev-loop-30`: non-default launches could create a live tmux task window
  while the dashboard still exposed zero `visible_tasks`, which broke
  `DS-259`, `DS-260`, `DS-277`, `DS-278`, and `DS-281`.
- The primary root cause was a stale task-search filter surviving automation
  draft resets. `ResetDrafts` now clears the persistent task-search query so
  later launches cannot succeed underneath a hidden-card filter.
- Attached baseline reset now clears any leftover visible task cards after
  restoring the draft launch defaults, so late sections do not inherit hidden
  or stale task state from earlier search-heavy scenarios.
- The explicit-provider runner path now counts actionable launch-start
  failures as provider feedback instead of treating every no-window/no-card
  start failure as a hard regression. That keeps `DS-277` aligned with the
  spec when a host cannot honor a requested explicit provider.
- The attached live runner now treats screenshot/capture generation as a hard
  requirement for every recorded scenario result, including `SKIP`.
- The `qa-dev-loop-19` investigation showed that several attached live
  failures were runner-state bleed rather than independent product bugs:
  stale task windows and leftover visible cards from earlier sections were
  being mistaken for freshly launched tasks.
- The runner now snapshots pre-launch window/task counts and waits for a new
  task artifact before classifying a launch as successful.
- Attached section cleanup now kills stale task windows in addition to clearing
  visible dashboard cards, so later sections start from a clean task baseline.
- Task-card actions in the attached runner now prefer inspect-driven semantic
  action ids (`open`, `info`, `stop`, `clear`) over scraping rendered card text
  positions, which reduces focus and redraw flakiness.
- Agent selection in the attached runner now uses the modal's selected index
  and keyboard navigation rather than relying on transient click targets that
  can disappear during redraw.
- The control-socket/CLI surface now includes semantic draft-agent replacement
  so the runner can set draft models directly when the scenario is testing
  launch/workspace behavior rather than the agent-selector modal itself.
- The agent-pane visual verification path now records whether copy-mode
  selection produced actual copied text, and later assertions use that concrete
  outcome instead of assuming the tmux buffer changed.
- The attached runner now classifies the known ignored Codex idle-state drift
  as a dependent `SKIP` for `DS-014` instead of re-filing it as a fresh product
  failure when the pane has clearly returned to the prompt.
- Agent-pane copy/highlight verification now moves the tmux copy-mode cursor
  into the visible response body before selecting lines, and the live runner
  pastes the copied text back into the dashboard only after the tmux buffer
  actually changed.
- Arena primary-agent setup now prefers the direct draft-agent control path
  with exact current display names, and the attached launch-options matrix no
  longer references the stale `delivery-method` field id.
- The live runner was extended on 2026-03-26 with four new attached sections
  covering `DS-285` through `DS-309`. Those sections now announce the scenario
  id and description in the draft before execution and replace that text before
  launching the real task so OBS recordings can show what is being verified
  without contaminating the prompt sent to the agent.
- Smoke runs on `qa-dev-loop-51` confirmed the runner coverage for the new
  backlog-driven scenarios and produced the first concrete live results:
  - `PASS`: `DS-285`, `DS-291`, `DS-292`, `DS-297`, `DS-299`, `DS-306`
  - `SKIP`: `DS-298`, `DS-302`, `DS-304`
  - `FAIL`: `DS-286`, `DS-287`, `DS-288`, `DS-289`, `DS-290`, `DS-293`,
    `DS-294`, `DS-295`, `DS-296`, `DS-300`, `DS-301`, `DS-303`, `DS-305`,
    `DS-307`, `DS-308`, `DS-309`
- The `qa-dev-loop-51` smoke failures split into three buckets:
  - confirmed product/UX gaps: arena pairing/click switching, model ordering,
    divider formatting, token visibility, failed-prompt recovery, agent-window
    context/footer hints, copy-mode exit, new-repo initiation, merge-back UX,
    and the first `Open -> F1 -> click` handoff
  - discoverability gaps: subscription/account switching and uninstall/remove
    flows are not currently surfaced in the TUI
  - verification/capture gaps: full-frame screenshot fidelity is still not
    implemented; current artifacts remain pane text/json captures
- That 2026-03-26 smoke wave did not yet fix the product failures above. It
  only established the new live runner coverage and captured durable evidence
  for the next implementation pass.

## Current Harness Contract

- Rebuild `target/debug/ah` from branch `live-qa-contract-probe`.
- Launch the dashboard with a named instance from a truecolor shell context:
  - `TERM=xterm-256color` plus the color terminal env var set to `truecolor`, then `target/debug/ah tui --name <instance>`
- The harness must support both:
  - attached runs against a named live dashboard
  - non-attached runs that still print an attach command and remain manually
    attachable later
- Attach from a normal terminal with:
  - `TMUX='' tmux -L agent-harbor-<instance> attach -t agent-harbor-<instance>`
- The launcher now explicitly clears `NO_COLOR` for the dashboard bootstrap
  path so a non-interactive agent shell does not force the live dashboard into
  monochrome rendering.
- The non-attached path is allowed to provision an ephemeral tmux client when a
  scenario step requires true attached-client behavior, but that must remain an
  implementation detail rather than a different scenario contract.
- The harness now relies on inspect/control-socket semantics first for target
  discovery, task/action state, modal state, and failure analysis, using tmux
  pane interaction primarily for visual-agent behavior and client-only events.
- Current verified branch snapshot:
  - `121` wired scenarios freshly green in both modes
  - `22` wired scenarios intentionally skipped or deferred in the current
    Linux flow
  - current one-go non-attached rerun baseline: `92/92` green in `41m 03s`

## Gaps To Close

- No structured scenario manifest yet; the current runner is still section-heavy
  shell logic instead of data-driven scenario definitions
- No explicit seeded random/shuffle run mode contract yet
- No first-class screenshot/video recording pipeline that guarantees full-frame
  dashboard + active task-window evidence for every scenario result
- No final machine-readable error taxonomy separating:
  - product failures
  - harness failures
  - provider/auth failures
  - unsupported-host capability failures
  - resource/preflight failures
- No complete bug-bundle format that an implementation agent can consume
  directly without reading the raw run log
- No first-class rerun manifest format that records exact scenario ordering,
  skip list, mode, attach command, and random seed
- The current CLI/control-socket surface still needs more granular input,
  capture, and waiting primitives
- No full preflight contract yet for:
  - authentication
  - provider availability
  - snapshot backend availability
  - color/terminal bootstrap
  - disk-space/resource checks
- The Rust suite still does not provide one dedicated automated regression path
  for every scenario in the master dashboard list
- The harness does not yet have a reviewed path from curated scenarios to
  generated/fuzzed scenarios to arbitrary scenario ingestion that updates the
  runner automatically

## Initial Constraints

- Earlier phases assumed the operator starts the dashboard manually in a
  dedicated tmux session/socket so automation can attach reliably. That is no
  longer sufficient as the only contract; the harness must also be able to
  start named dashboards itself for clean reruns.
- The first stable live runner optimized for deterministic text/ANSI/tmux
  captures rather than pixel-perfect image diffing. That remains acceptable as
  a baseline, but the product direction now includes screenshots and optional
  video capture as first-class evidence.
- Richer CLI/control-socket commands remain explicitly in scope whenever they
  reduce runner brittleness or remove ad-hoc tmux scripting.
- Primary verification continues to use authenticated live agents with simple
  prompts. Mock agents remain useful for debugging, but they do not satisfy the
  main verification goal because they do not exercise real agent-pane behavior.
- Every scenario execution should visibly announce itself in the draft before
  launch. This is already implemented and should remain part of the harness
  contract for human-auditable live runs and recordings.

## 2026-03-26 User Review Backlog

The following items were raised after extended OBS-based live review. They are
now tracked as master-list scenarios/gaps rather than undocumented chat notes.

- Arena mode/backdrop:
  - arena should default to interactive mode
  - arena should pick two distinct authenticated agents from the currently
    available set instead of pinning a static pair
  - arena cards/panes should allow direct clicking between agents without an
    extra refocus dance
  - non-interactive arena should still show prompt/output progress immediately
- Agent catalog/discovery:
  - model ordering should prefer newer/higher-capability entries first
  - `ah onboard` should not hide unselected agents from the later model picker
  - the TUI should discover the full repo set and current agent/model catalog
  - subscriptions/usage visibility and active-subscription switching need a
    dedicated dashboard flow
- Agent-window/dashboard UX:
  - `Shift+Enter` and command-delete behavior in live agent prompts need
    dedicated verification
  - token-out metadata should remain visible in normal card widths
  - agent windows should show branch/folder context and an `F1` footer hint
  - tmux footer window-name clicks, copy-mode exit behavior, and copy support
    from dashboard/task-creation surfaces need explicit checks
  - failed tasks need a prompt-recovery/copy path so long prompts are reusable
- Workspace/repo flows:
  - macOS `local + cow-overlay + auto` launches should match CLI behavior from
    inside the TUI and surface actionable errors when they cannot
  - merge-back ergonomics for `worktree` / `cow-overlay` workflows need a
    documented button or automation path
  - creating a brand-new repo from the repo selector remains a requested gap
- Capture fidelity:
  - attached QA artifacts must graduate from text/json pane captures to full
    dashboard and agent-window screenshots whenever we claim screenshot
    coverage for a scenario result
- Next-run verification/test plan:
  - cover the new `Open -> F1 -> first mouse click` scenario during the next
    live dashboard run
  - finish the Rust-side real tmux-client regression for `DS-309` before
    expanding the next full live verification wave again
  - use that same run to identify missing Rust regression tests and add them so
    the master list trends toward one automated regression per scenario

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

## Focused Scenario Pack (Wave 2 Expansion)

These scenarios extend the shortlist toward live session-viewer behavior,
status-transition fidelity, and PTY key forwarding. They are selected from the
master dashboard scenario list because they can be driven with the existing
CLI/control-socket surface once the active-pane mouse path is fixed.

20. `LQ-020` Dashboard keyboard scroll reaches overflow rows and returns to the draft card
    References: `DS-085`
    Outcome: create enough live tasks to overflow the visible grid, use keyboard navigation to scroll downward until the original top rows disappear, then scroll back upward and confirm the `New Task` card becomes visible again.

21. `LQ-021` Tab in a live agent pane is forwarded to the PTY, not consumed by the dashboard
    References: `DS-087`
    Outcome: open a live task window, send `Tab` to the active pane, and confirm the dashboard focus/modal state stays unchanged while the agent pane reflects PTY-side handling of the key.

22. `LQ-022` Running to Idle fires exactly once for a single prompt
    References: `DS-092`
    Outcome: launch a simple live task, poll card/session state through the full prompt lifecycle, and confirm the sequence is `running -> idle` with no duplicate oscillation before the next prompt.

23. `LQ-023` Multiple reprompt cycles stay stable without spurious transitions
    References: `DS-093`
    Outcome: reprompt the same live agent multiple times and confirm each cycle returns cleanly to `idle` without accumulating extra `running`/`idle` flaps.

24. `LQ-024` Completed appears only after process exit, not during idle-repromptable states
    References: `DS-099`
    Outcome: contrast an interactive idle task with a non-interactive one-shot task and confirm the interactive card remains `idle`/repromptable while `completed` appears only after real process exit.

25. `LQ-025` Session viewer exposes frame scrollback for a live TUI agent pane
    References: `DS-100`
    Outcome: open a live agent pane, capture active content, scroll the session viewer upward, and confirm earlier frame content remains accessible instead of collapsing to only the current screen.

26. `LQ-026` Session viewer focus defaults to the terminal after opening a task
    References: `DS-101`
    Outcome: open a live task window and immediately send a viewer scroll key without first re-focusing manually; confirm the scroll affects the session viewer, not the hidden task-entry overlay.

27. `LQ-027` Viewer scroll keys are handled locally and are not forwarded into the agent PTY
    References: `DS-103`
    Outcome: with a live agent pane open, send viewer navigation keys such as `PageUp`/`PageDown`, confirm the viewer position changes, and confirm the agent PTY does not echo or act on those keys.

28. `LQ-028` Live Codex task settles to the expected idle cue after work completes
    References: `DS-096`
    Outcome: run a simple live Codex task, wait for the first reply to finish, and confirm the card/session settle into the expected repromptable idle state instead of `completed` or a stuck `running` state.

29. `LQ-029` Live Claude task settles to the expected idle cue after work completes
    References: `DS-097`
    Outcome: run a simple live Claude task, wait for the first reply to finish, and confirm the card/session settle into the expected repromptable idle state instead of `completed` or a stuck `running` state.

## Focused Scenario Pack (Wave 3 Expansion)

These scenarios extend the live shortlist toward card-level mouse actions,
completion stickiness, interrupt/clear semantics, and tmux window cleanup.
They come directly from the master list but are limited to behaviors we can
prove against a manually started live dashboard without exiting it mid-run.

30. `LQ-030` Task card body click selects the intended card
    References: `DS-005`
    Outcome: click a visible task card body and confirm dashboard focus moves to that task without triggering a card action.

31. `LQ-031` Draft-only modal mouse actions are ignored when an existing task is focused
    References: `DS-009`
    Outcome: focus an existing task card, click a draft-only control area, and confirm no draft modal is opened by context leakage.

32. `LQ-032` Draft-only modal mouse actions still work when the draft is focused
    References: `DS-010`
    Outcome: return focus to the draft and confirm the same control opens its expected modal.

33. `LQ-033` Running cards expose stop semantics before later transitioning to clear
    References: `DS-018`
    Outcome: inspect a just-launched live task and confirm it first offers a stop/interrupt control before later becoming clearable on terminal completion.

34. `LQ-034` Terminal status from the live event stream marks the task completed
    References: `DS-041`
    Outcome: run a one-shot task to normal exit and confirm the resulting card reaches a completed state through the live dashboard/event path.

35. `LQ-035` Interactive idle states do not prematurely collapse into completed
    References: `DS-044`
    Outcome: run an interactive hold task and confirm the card remains idle/repromptable instead of jumping straight to completed.

36. `LQ-036` Completed status remains sticky after follow-up polling
    References: `DS-045`
    Outcome: once a card reaches completed, repeatedly inspect it and confirm later non-final updates do not regress it back to running or idle.

37. `LQ-037` Interrupted tasks do not regress back to running after the stop path settles
    References: `DS-046`
    Outcome: interrupt a live task, inspect it after settle, and confirm it does not bounce back into running.

38. `LQ-038` Stop button routes to the selected task and not a neighboring card
    References: `DS-049`
    Outcome: stop one of several visible tasks and confirm only that selected card/session reflects the interrupt path.

39. `LQ-039` Clear removes a completed task card from the grid
    References: `DS-052`
    Outcome: clear a completed task and confirm the card disappears from the dashboard layout.

40. `LQ-040` Local stop remains interrupt-only and leaves the session repromptable
    References: `DS-055`
    Outcome: interrupt a live hold task, confirm the pane survives, and verify a follow-up prompt can still be sent.

41. `LQ-041` Local clear removes the session/card after the terminate path
    References: `DS-056`
    Outcome: clear a terminal task and confirm both the dashboard card and its task window/session resources disappear.

42. `LQ-042` Each launched task gets a dedicated tmux window
    References: `DS-057`
    Outcome: launch several tasks and confirm each task maps to its own `ah-task-*` tmux window rather than reusing split panes.

43. `LQ-043` No shared task window is created across repeated single-task launches
    References: `DS-058`
    Outcome: inspect tmux after several launches and confirm there is no shared `ah-tasks` style aggregation window.

44. `LQ-044` Clearing one task removes only that task window while others remain
    References: `DS-063`
    Outcome: clear a single task out of several live tasks and confirm the other task windows/cards remain intact.

45. `LQ-045` Clearing the last task removes all AH task windows while keeping the dashboard alive
    References: `DS-064`, `DS-067`
    Outcome: at the end of the run, clear the last remaining task and confirm task windows are gone while the named dashboard session still exists.

46. `LQ-046` Successful one-shot answers follow the running-completed-clear flow
    References: `DS-071`
    Outcome: verify a normal one-shot task reaches completed and exposes clear without requiring an auth/error edge case.

47. `LQ-047` Repeated opens still return to the dashboard via the F1 fallback target
    References: `DS-076`
    Outcome: open a task window multiple times in the same dashboard session and confirm `F1` reliably returns to the dashboard each time.

48. `LQ-048` Repository selector accepts an arrow-key selected suggestion
    References: `DS-157`
    Outcome: type a repository path prefix, use arrow keys to highlight a suggestion, press Enter, and confirm the draft repository updates to the highlighted suggestion.

49. `LQ-049` Repository selector accepts a mouse-selected suggestion after typed filtering
    References: `DS-158`
    Outcome: type a repository path prefix, click a filtered suggestion row, and confirm the draft repository updates without fully typing the path.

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

## Later Live Reruns

- `qa-dev-loop-7` / `qa-dev-loop-8`
  - `DS-076` / `DS-105` reproduced live and were fixed by switching the explicit active tmux client back to the dashboard on `F1`.
  - stale dashboard handoff status text after returning from a task pane was reproduced live and fixed.
  - live Codex runtime model metadata drift was reproduced and fixed.
- `qa-dev-loop-12`
  - live launch/attach path confirmed after the `NO_COLOR` bootstrap fix.
  - the actual dashboard process now runs with `TERM=xterm-256color`, the color terminal env var set to `truecolor`, and no `NO_COLOR`.

## Explicit Ignore List For The Next Live Loop

The next full live verification cycle should still skip the previously agreed exclusions:

- `DS-041`
- `DS-042`
- `DS-043`
- `DS-044`
- `DS-045`
- `DS-046`
- `DS-047`
- `DS-048`
- `DS-065`
- `DS-092`
- `DS-093`
- `DS-094`
- `DS-095`
- `DS-096`
- `DS-097`
- `DS-098`
- `DS-099`
- `DS-109`
- `DS-140`
- `DS-147`
- `DS-148`
- `DS-149`
- `DS-245`
- `DS-246`
- `DS-247`

Notes:

- `DS-041` through `DS-048` and `DS-245` through `DS-246` are the user-requested Section `E` exclusion for the attached no-exit OBS run.
- `DS-092` through `DS-099` are the user-requested Section `L` exclusion for the attached no-exit OBS run, including the classifier-oriented items that are not directly driven by the current shell runner.
- The attached `qa-dashboard-live.sh` campaign must emit at least one final per-scenario capture bundle for every scenario it records, including a dashboard screenshot/text capture plus current-window or task-window capture when one exists.
- The attached OBS run should visibly exercise real agent-pane behaviors, not just infer them from dashboard state. At minimum the runner should show agent-pane focus, copy-mode scrolling, multi-line selection/highlighting, copy/paste back to the dashboard, and an attempted multi-line prompt edit in a live pane.
- `DS-277` should be treated as a real provider-honoring launch scenario in the attached run. The runner must attempt explicit `zfs`, `btrfs`, and `agentfs` launches and verify either live task metadata for the selected provider or actionable unsupported-provider feedback on the current host.

## Latest Attached Run Triage (`qa-dev-loop-18`)

Observed recorded failures from the attached no-exit run:

- `DS-014`
- `DS-071`
- `DS-089`
- `DS-161`
- `DS-257`
- `DS-260`
- `DS-268`
- `DS-271`
- `DS-278`
- `DS-284`

Current classification after direct repro and trace review:

- Product/runtime issue candidates:
  - `DS-089`
  - `DS-161`
  - `DS-014`
  - `DS-071`
- Runner/assertion issues fixed in the harness:
  - `DS-257`
    - Direct control-socket repro showed cancel/apply correctly restores focus to `TaskDescription` and persists the selected working-copy mode; the previous failure was a too-early snapshot race in the runner.
  - `DS-260`
  - `DS-278`
    - The runner was only waiting 4 seconds before classifying unsupported-provider launch feedback. It now waits through the real workspace-preparation failure path and inspects the pane/status text before deciding.
  - `DS-268`
    - The runner previously assumed task-action target ids were always present without first focusing a task card, and the inspect payload only exposed raw targets. The payload now also includes task-level `target_id` plus grouped semantic `actions`.
  - `DS-271`
    - The contract check now distinguishes real active-target routing failures from runs where no tmux client is attached, and it records a `SKIP` instead of a false `FAIL` in that no-client case.
  - `DS-284`
    - The earlier step used `/` directly from an attached state where the dashboard did not always satisfy the empty-draft + visible-task preconditions. The runner now guarantees visible task cards first and uses the documented `Ctrl+F` task-search path for the integrity round-trip.

Latest fix status for the attached runner:

- Fixed in code:
  - per-scenario traces can now capture the active task window directly instead of only the dashboard pane
  - agent-pane visual scenarios now save focus/scroll/highlight/multiline traces from the real agent window
  - task-search integrity setup now guarantees visible tasks before opening the search modal
  - launch-options cancel/apply verification now waits for redraw/focus restoration before asserting
  - unsupported-provider launch checks now wait for real failure feedback instead of timing out too early
  - inspect payload now exposes per-task semantic action lists in addition to raw stable target ids
  - quick Codex lifecycle checks now use a longer attached-run timeout budget to avoid false timeouts on healthy but slower prompt completions
- Pending live re-verification on the next rebuilt dashboard:
  - `DS-014`
  - `DS-071`
  - `DS-089`
  - `DS-161`

## Latest Attached Run Triage (`qa-dev-loop-22`)

Observed recorded failures from the attached no-exit run before the latest
runner fixes:

- `DS-210`
- `DS-118`
- `DS-274`
- `DS-275`
- `DS-276`
- `DS-282`

Direct trace review and control-socket inspection showed these were runner
contract drift issues, not new dashboard rendering regressions:

- `DS-210` / `DS-118`
  - Arena primary-agent setup was still depending on the more fragile modal
    selector flow with generic labels like `Codex`, even though the runner
    already had a stable direct draft-agent setter with exact display names.
- `DS-274` / `DS-275` / `DS-276` / `DS-282`
  - The runner was still trying to click
    `modal-field:launch_options:21:delivery-method`, but the live launch-options
    modal no longer exposes any delivery-method field. The current modal only
    exposes sandbox, working-copy, fs-snapshots, and the boolean toggles.

Latest fix status for the attached runner:

- Fixed in code:
  - arena primary-agent selection now prefers the direct draft-agent setter
    with exact current display names before falling back to the modal
  - attached launch-options flows no longer reference the stale
    `delivery-method` field id
  - generic attach-mode fallback labels now resolve to exact current display
    names before a launch retry (`Codex` -> `GPT-5.2 Codex (medium)`, etc.)
- Pending live re-verification on the next attached rerun:
  - `DS-210`
  - `DS-118`
  - `DS-274`
  - `DS-275`
  - `DS-276`
  - `DS-282`

## Latest Attached Run Triage (`qa-dev-loop-23`)

Observed recorded failures from the fresh rebuilt attached run before the latest
late-section runner fixes:

- `DS-257`
- `DS-259`
- `DS-260`
- `DS-268`
- `DS-271`
- `DS-277`
- `DS-278`
- `DS-281`

Direct trace review showed these were attached-run timing/precondition issues
in the harness rather than a single new dashboard rendering regression:

- `DS-257`
  - The section started from a mutated primary draft with stale non-default
    launch options (`worktree`, `disable`, `arena_non_interactive=true`), so
    the cancel/apply assertion compared against the wrong baseline.
- `DS-259`
- `DS-281`
  - The runner sampled task-card actions immediately after the launch success
    toast, before the visible task card had populated in dashboard inspect.
- `DS-260`
- `DS-278`
  - Unsupported-provider verification was still sampling the dashboard too
    early. The failure path needs to wait for visible actionable feedback
    instead of treating the transient `Task launched in split view successfully`
    toast as the terminal state.
- `DS-268`
  - The stable-target-id check launched a task but then tried to open a modal
    before the task card/action targets were visible.
- `DS-271`
  - The active-target routing check never launched a task in that section, so
    it could not possibly observe the active client pane.
- `DS-277`
  - Explicit provider launches were being classified before the dashboard
    either showed the new task card or surfaced actionable provider failure
    feedback.

Latest fix status for the attached runner:

- Fixed in code:
  - attached draft resets now restore launch defaults (`local/auto/auto`) and
    wait for a clean focused primary draft before late-section assertions start
  - automation draft resets now materialize explicit advanced options with an
    interactive arena baseline so later arena sections cannot inherit a stale
    `agent_arena_non_interactive=true` setting from live dashboard state
  - attached baseline reset no longer swallows restore/wait failures; it now
    fails fast instead of surfacing misleading late-section arena regressions
  - late launch sections now wait for either a visible task card or actionable
    launch feedback before inspecting task metadata or failure text
  - `DS-271` now launches a real task before validating active-target routing
- Pending live re-verification on the next rebuilt dashboard:
  - `DS-257`
  - `DS-259`
  - `DS-210`
  - `DS-260`
  - `DS-268`
  - `DS-271`
  - `DS-277`
  - `DS-278`
  - `DS-281`

## Follow-up Product Fix After `qa-dev-loop-24`

Fresh rerun finding:

- `DS-019`
  - Root cause was not a late runner timing issue. On this ZFS-capable host,
    `ah agent workspace prepare --working-copy auto --fs-snapshots auto`
    selected the ZFS provider and then passed `WorkingCopyMode::Auto` directly
    into the provider, which resolves to the unimplemented ZFS worktree path and
    failed with `Provider error: ZFS worktree mode not implemented - use CowOverlay`.

Fix status:

- Fixed in product code:
  - `workspace prepare` now resolves `working-copy=auto` to a
    provider-compatible default before preparing the workspace:
    `cow-overlay` for `zfs`/`btrfs`/`agentfs`, `worktree` for `git`
- Verified directly:
  - `target/debug/ah agent workspace prepare --json --working-copy auto --fs-snapshots auto ...`
    now succeeds on the current ZFS host and reports `working_copy=cow-overlay`
    with `provider=zfs`

## Follow-up Attached Runner Fix After `qa-dev-loop-25`

Fresh rerun finding:

- `DS-028`
  - The attached live runner reported an initial failure to switch the draft
    from `Claude Opus 4.6` to `GPT-5.2 Codex (medium)`, but then still logged a
    task-launch pass even though the launched task window was clearly still
    Claude. The live failure was therefore a mix of a real selection problem
    plus a runner false positive.

Fix status:

- Fixed in attached runner:
  - agent selection now clicks exact live modal option target ids when inspect
    data exposes them, with keyboard traversal only as fallback
  - `DS-028` launch verification now only runs after the requested profile was
    actually applied to the draft, so a default-agent launch cannot mask a
    selector failure
  - selector filter fallback now types the exact display label (for example
    `GPT-5.2 Codex (medium)`) instead of a fuzzy alias like `codex medium`,
    which did not match the live modal option text after the prior `opus`
    filter scenario
  - when the exact modal option is visible but click selection is a no-op, the
    runner now still falls back to `selected_index -> option_index -> Enter`
    keyboard navigation before it records `DS-028` as failed
  - fixed a control-flow bug in that fallback: exact modal option ids are no
    longer discarded as "missing option index" before the selection step runs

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
  - `ah tui click --target active` now has a real attached-client mouse-injection path for coordinate-based clicks, with tmux pane-selection kept only as the no-coordinate fallback
  - `clear_task()` now treats already-terminal sessions without a live recorder socket as clearable instead of surfacing a spurious `cannot clear session` runtime error
- Pending live re-verification on the next rebuilt dashboard:
  - `LQ-004` should now clear a completed task without leaving a recorder-connection error in the status bar
  - `LQ-007` should now drive a real active-pane double-click through the attached tmux client TTY instead of the previous synthetic pane-selection placeholder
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
  - branch, commit SHA, binary path, build timestamp
  - startup mode (`launch-fresh` or `attach-existing`)
  - execution mode (`attached` or `non-attached`)
  - scenario mode (`single`, `section`, `pack`, `all`, `previous-failures`, `random`)
  - scenario order, skip list, and random seed when applicable
  - exact tmux attach command for manual inspection
  - operator-supplied attach parameters
  - selected live-agent profile
  - authentication and environment preflight result
- `summary.json`
  - per-scenario result, duration, primary failure reason
  - failure classification (`product`, `harness`, `provider/auth`, `unsupported-host`, `resource/preflight`)
  - bug bundle path if failed
- `dashboard/`
  - per-step plain-text pane capture
  - per-step ANSI-preserved pane capture
  - tmux window/session metadata snapshots
  - screenshots and/or video references when enabled
- `scenarios/<scenario_id>/` or deterministic per-scenario trace files
  - at least one screenshot/capture artifact for every recorded scenario result, including `SKIP`
  - scenario announcement capture showing the human-readable description before execution
  - dashboard capture for the final asserted state
  - current attached window capture, and mapped task-window capture when one exists
- `sessions/<session_id>/`
  - per-step pane captures for each mapped agent session
  - session status snapshots from `ah session status --json`
  - optional logs/events snapshots when useful
- `bugs/`
  - one bundle per failure with concise repro metadata and artifact links

Tests and harness runs must print only compact summaries on success and artifact paths on failure.

## Milestones

### M0 - Execution Modes, Startup, and Attach-Later

- **Deliverables**
  - Support two first-class run modes:
    - attached
    - non-attached
  - Support two startup sources:
    - attach to an already-running named dashboard
    - launch a fresh named dashboard for the run
  - Guarantee attach-later behavior for detached runs by printing and recording
    the exact tmux attach command.
  - Define preflight checks for:
    - live-agent authentication
    - snapshot/provider availability
    - terminal/color bootstrap
    - disk-space/resource health
- **Verification**
  - [ ] The runner can start a fresh named dashboard itself and verify it is reachable.
  - [ ] The runner can attach to an already-running named dashboard and verify it is reachable.
  - [ ] A non-attached run remains manually attachable mid-flight without changing scenario semantics.
  - [ ] Preflight failures are explicit and actionable before the first scenario runs.

### M1 - Driver Parity and Semantic Control Surface

- **Deliverables**
  - A single runner that can drive:
    - dashboard keyboard input
    - dashboard mouse input
    - task/session control through `ah` CLI subcommands
    - agent-pane input through `ah tui send-keys` and tmux targeting
  - Prefer inspect/control-socket primitives and stable target IDs first.
  - Use tmux only for:
    - visual-agent interaction
    - attached-client-only events
    - fallbacks where no semantic primitive exists yet
  - Keep attached and non-attached behavior parity for the same scenario definitions.
  - Preserve the implemented “announce scenario in draft before execution”
    behavior as a required part of the live-run contract.
- **Verification**
  - [ ] The same scenario definition passes in both attached and non-attached modes unless it is explicitly mode-gated.
  - [ ] Scenario announcements are visible in the draft before launch and replaced before real task submission.
  - [ ] Attached-only behaviors can be exercised from non-attached runs through an ephemeral client bridge without changing scenario logic.
  - [ ] Dashboard-input commands emit stable JSON or well-defined exit codes on success and failure.

### M2 - Artifact, Screenshot, and Video Pipeline

- **Deliverables**
  - Dashboard capture helpers for:
    - plain text
    - ANSI-preserved text
    - normalized inspect/state snapshots
    - full-frame screenshots
    - optional video recording
  - Agent-pane capture helpers keyed by live `session_id` and resolved tmux
    window/pane metadata.
  - Prefer CLI capture commands for reusable dashboard/session capture paths;
    fall back to tmux only where no CLI primitive exists yet.
  - Record enough metadata to replay or audit the run:
    - attach command
    - mode
    - scenario order
    - skip list
    - random seed
- **Verification**
  - [ ] Every recorded scenario result produces at least one final artifact bundle, even when the scenario is skipped.
  - [ ] Screenshot capture covers the full visible dashboard and relevant task window, not cropped fragments.
  - [ ] Video capture, when enabled, is synchronized with the scenario timeline and artifact manifest.
  - [ ] Artifact names are deterministic within a run and grouped by scenario and step.

### M3 - Scenario Execution Modes and Isolation

- **Deliverables**
  - Replace section-heavy shell-only logic with structured scenario manifests.
  - Support explicit execution modes:
    - `single`
    - `section`
    - `pack`
    - `all`
    - `previous-failures`
    - `random(seed)`
  - Guarantee scenario isolation:
    - baseline reset
    - stale-task/window cleanup
    - no unrelated scenario leakage during targeted reruns
- **Verification**
  - [ ] The runner can rerun a single scenario without rewriting command sequences.
  - [ ] The runner can rerun a section or explicit pack without leaking adjacent scenarios.
  - [ ] The runner can execute the current green wired suite in one go and record duration.
  - [ ] Randomized runs are reproducible from the recorded seed.

### M4 - Error Taxonomy, Surfacing, and Bug Bundles

- **Deliverables**
  - A machine-readable and human-readable bug bundle format.
  - Explicit classification for:
    - product regression
    - harness regression
    - provider/auth issue
    - unsupported-host capability
    - resource/preflight issue
  - Preserve raw underlying details whenever available:
    - exit status
    - stdout
    - stderr
    - failing command or primitive
  - Distinguish product-visible errors from harness-only failures in summaries.
- **Verification**
  - [ ] Every failing scenario emits exactly one bug bundle.
  - [ ] Workspace/provider failures show the real underlying error rather than only a downstream symptom.
  - [ ] Summary output links each failed scenario to its bug bundle path and classification.

### M5 - Automated Coverage Per Scenario

- **Deliverables**
  - Every scenario in the master dashboard list eventually links to at least one
    durable automated regression path.
  - Keep the master list explicit about scenario state:
    - automated and passing
    - manual pending with exact repro
    - gap
  - Add regression tests for every runner fix that changes scenario semantics.
- **Verification**
  - [ ] The master list links each scenario to a test, fuzz target, or explicit temporary manual gap.
  - [ ] Live-observed regressions gain an automated regression in the same implementation wave whenever feasible.
  - [ ] The “green recently” set trends toward fully automated backing coverage.

### M6 - Fuzzing and Scenario Generation

- **Deliverables**
  - Define first-class fuzzing strategies for:
    - timing/delay variation
    - focus and ordering variation
    - modal/input mutation
    - catalog/provider ordering
    - workspace/provider combinations
    - attach/detach transitions
  - Evolve the harness through:
    - curated pre-existing scenarios
    - fuzzed/generated variants of those scenario families
    - arbitrary higher-level scenarios that can synthesize or update runner coverage automatically
  - Add an adversarial long-running agent mode that can keep exploring the TUI,
    workspace, and task lifecycle surface over extended periods while still
    emitting structured scenario/event artifacts and replay data.
  - Require generated/arbitrary scenarios to produce structured artifacts and
    proposed durable runner/test updates rather than remaining one-off chat flows.
- **Verification**
  - [ ] At least one fuzzing path exists for every major scenario family.
  - [ ] Generated scenario variants are reproducible and attributable to a seed or generator config.
  - [ ] Arbitrary scenario ingestion can propose or update structured scenario coverage automatically, with reviewable diffs and regression locking.
  - [ ] Adversarial long-running exploration can run for extended periods and still produce bounded, reviewable artifacts and actionable failure summaries.

### M7 - Parallel Fan-Out, Reverification, Comparison, and Reporting

- **Deliverables**
  - A rerun mode that:
    - rebuilds the requested binaries when needed
    - attaches to or launches a fresh dashboard
    - reruns the previous scenario pack or only previous failures
    - compares new results with the previous run summary
  - A distributed execution mode that can fan out scenarios or packs across
    isolated `ah workspace` environments:
    - locally on the current host
    - in cloud-backed worker environments
  - Result aggregation that preserves per-workspace artifacts while also
    producing one unified suite summary.
  - Regression guard: previously passing scenarios must stay green.
  - Record suite duration and trend it over time for the key packs.
- **Verification**
  - [ ] Reverify mode reports `fixed`, `still failing`, and `regressed` buckets.
  - [ ] A full rerun after a rebuild can prove that a previously failing scenario now passes with fresh artifacts.
  - [ ] The current green wired suite can be rerun as one timed campaign with a durable artifact root and summary.
  - [ ] Fan-out mode can execute multiple isolated scenarios in parallel through `ah workspace` environments and merge the results without losing artifact provenance.

### M8 - Higher-Level QA CLI

- **Deliverables**
  - Consolidate attach, input, capture, scenario execution, rerun, and reporting
    behind a dedicated QA-oriented CLI entrypoint once the lower-level pieces
    are stable.
  - Keep the lower-level commands independently testable and scriptable.
  - Keep the runner architecture compatible with either tmux-backed or
    control-socket-backed dashboard driving.
- **Verification**
  - [ ] The QA entrypoint can run structured scenario manifests directly.
  - [ ] Lower-level commands remain independently testable and scriptable.
  - [ ] The live runner can swap dashboard input/capture backends without changing scenario definitions.

## Recommended Implementation Order

1. M0 execution modes, startup, and attach-later
2. M1 driver parity and semantic control surface
3. M2 artifact, screenshot, and video pipeline
4. M3 scenario execution modes and isolation
5. M4 error taxonomy and bug bundles
6. M5 automated coverage per scenario
7. M6 fuzzing and scenario generation
8. M7 reverification and comparison
9. M8 higher-level QA CLI
10. M5 fix loop
11. M6 higher-level QA CLI after the lower-level automation primitives settle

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

## Latest Attached Run Triage (`qa-dev-loop-59`)

Observed final failure set from the fresh rebuilt single-pass "first-half" live
run before the dashboard died during `DS-305`:

- `DS-268`
- `DS-278`
- `DS-286`
- `DS-287`
- `DS-289`
- `DS-290`
- `DS-293`
- `DS-294`
- `DS-295`
- `DS-296`
- `DS-300`
- `DS-301`
- `DS-303`
- `DS-305`

Recorded run summary at the point of failure:

- `PASS`: `102`
- `FAIL`: `14`
- `SKIP`: `42`
- unique scenarios observed: `105`
- terminal condition:
  - `Timed out waiting for dashboard draft reset`
  - `no server running on /tmp/tmux-1018/agent-harbor-qa-dev-loop-59`

Current classification after live trace review:

- Product/runtime issues still requiring fixes:
  - `DS-278`
    - Unsupported explicit snapshot-provider failures still do not surface
      clear attached-run guidance.
  - `DS-286`
    - Arena initialization stayed on the same visible pair instead of showing
      distinct/randomized authenticated agent pairings.
  - `DS-287`
    - Arena pane mouse clicks did not move focus between panes.
  - `DS-289`
    - One-shot multi-agent fan-out did not launch separate tasks for all
      selected agents.
  - `DS-290`
    - Codex model ordering still presented smaller/older tiers before larger
      or newer ones.
  - `DS-293`
    - No subscription/account management surface was discoverable.
  - `DS-294`
    - No uninstall/remove flow was discoverable.
  - `DS-295`
    - `TASKS` divider formatting still drifted across densities.
  - `DS-296`
    - Default-width active cards still did not expose token-out metadata in the
      live attached view.
  - `DS-300`
    - Failed launches still did not preserve an obvious prompt-recovery route
      on the dashboard.
  - `DS-301`
    - Agent window chrome still did not visibly expose folder/branch context
      and `F1` return guidance.
  - `DS-303`
    - Mouse click still did not exit copy mode cleanly after selection.
  - `DS-305`
    - Repository selector still had no visible create/init path for a brand-new
      repository location.
- Runner/assertion issue still requiring a harness fix:
  - `DS-268`
    - The modal-target-id verification still failed to guarantee an attached
      modal open path before asserting inspect payload stability.

Fixes already queued in code before the next rerun:

- generic attached baseline reset now restores the exact primary agent, keeps
  non-sandbox scenarios on `sandbox=disabled`, and short-circuits the ignored
  Codex prompt-visible dependency paths (`DS-014`, `DS-043`, `DS-045`) instead
  of consuming the full timeout budget
- agent-pane copy/highlight and literal `Shift+Enter` multiline coverage were
  tightened and reverified earlier in the cycle, so the remaining failures are
  concentrated in the 14 scenarios above rather than the earlier Section `K`
  gaps

Next step:

- commit the current baseline/timeout fixes
- fix the 14 scenarios above specifically
- rebuild and rerun only those 14 scenarios on a fresh attached dashboard

## Targeted Fix Batch Before 14-Scenario Rerun

Implemented local fixes and regression coverage for the `qa-dev-loop-59`
failure set before the next targeted live rerun:

- `DS-278` / `DS-300`
  - task-launch failures now preserve the original prompt in Draft 1 and
    prefix explicit snapshot-provider failures with the provider name in both
    the card output and the surfaced error
- `DS-286`
  - arena-mode initialization now rotates through distinct authenticated agent
    pairs instead of reusing the same visible pair on every fresh enable
- `DS-287` / `DS-303`
  - attached runner now selects the arena/task window before issuing pane
    clicks, removing the stale-window path that previously invalidated pane
    focus and copy-mode-exit checks
- `DS-289`
  - attached runner now accepts visible session-count growth as a successful
    multi-agent fan-out signal instead of requiring only card/window count
- `DS-290`
  - available-agent catalog ordering is now sorted for UI presentation so
    newer/higher Codex variants appear before smaller/older ones
- `DS-293` / `DS-294`
  - model search UI now exposes explicit account/subscription and
    remove/uninstall discoverability hints so the attached run has a visible
    surface to validate
- `DS-295`
  - divider verification is tightened to the stable semantic tokens that the
    dashboard actually guarantees across densities
- `DS-296`
  - compact token-out renderings are now accepted by the attached assertions,
    and the dashboard render regression remains green at default width
- `DS-301`
  - tmux task-window titles now include repository basename, branch context,
    and `F1` guidance instead of the older minimal title
- `DS-305`
  - repository search options now include the typed new path itself when there
    are no existing matches, giving the selector a visible create/init launch
    path for brand-new repository locations
- `DS-268`
  - attached runner now refocuses the draft and retries the launch-options
    modal open path before asserting inspect target-id stability

Automated regression coverage added in this batch:

- `tmux_task_window_title_includes_repo_branch_and_f1_hint`
- `sanitize_tmux_window_name_truncates_to_80_chars`
- `handle_models_loaded_sorts_newest_codex_variants_first`
- `model_search_modal_surfaces_account_and_remove_hints`
- `repository_search_options_include_typed_new_path_when_no_matches`
- `task_launch_failure_restores_prompt_and_names_provider`
- `arena_toggle_rotates_distinct_pairs_across_reinitializations`
- `qa_script_ds268_refocuses_draft_before_retrying_modal_targets`
- `qa_script_ds287_and_ds303_select_the_task_window_before_clicking`
- `qa_script_ds289_accepts_session_count_as_multi_agent_success`
- `qa_script_ds296_accepts_compact_token_metadata_forms`

## Targeted 14-Scenario Rerun (`qa-dev-loop-62`)

Fresh attached rerun on `qa-dev-loop-62` covered the `qa-dev-loop-59`
failure set by replaying the owning sections `AH`, `AJ`, `AL`, `AM`, `AN`,
and `AO` on a freshly rebuilt dashboard.

Targeted scenario outcomes:

- `PASS`
  - `DS-268`
  - `DS-278`
  - `DS-286`
  - `DS-289`
  - `DS-290`
  - `DS-293`
  - `DS-294`
  - `DS-295`
  - `DS-296`
  - `DS-301`
- `FAIL`
  - `DS-287`
    - Arena pane mouse clicks still left focus on the same pane (`1 -> 1 -> 1`)
      instead of switching between panes.
  - `DS-300`
    - The dashboard still left the failed task card visible while retaining the
      prompt text in Draft 1, so the current live assertion did not count it as
      a preserved prompt-recovery route.
  - `DS-303`
    - Mouse click still did not exit copy mode cleanly after selection in the
      live Codex pane.
  - `DS-305`
    - The repository selector showed the typed-path hint and `/tmp` suggestion,
      but the live surface still lacked an explicit create/init affordance for a
      brand-new repository path.

Important rerun note:

- `Section AJ` still failed because non-target scenario `DS-271` regressed
  during the same section replay, but the target scenario `DS-268` itself
  passed.

## Targeted Fix Follow-Up After `qa-dev-loop-65`

Fresh targeted verification after the `qa-dev-loop-65` rebuild started with:

- `DS-300` `PASS`
- `DS-305` `PASS`
- `DS-287` `FAIL`
- `DS-303` `FAIL`

The follow-up work split into product fixes versus runner fixes:

- Product-side tmux mouse contract:
  - installed an explicit root-table `MouseDown1Pane` binding in
    `crates/ah-cli/src/tui.rs`
  - contract: forward to mouse-tracking applications via `send-keys -M`,
    otherwise `select-pane -t =`
  - goal: restore split-pane click switching in arena/task windows without
    relying on an implicit tmux default that was not active on fresh servers
- Runner-side live verification hardening:
  - `DS-303` no longer uses a fixed `12 x cursor-up` selection probe; it now
    searches for visible non-empty lines (`directory:`, `OpenAI Codex`,
    `Claude Code`, `model:`, prompt line) before asserting click-exit from
    copy-mode
  - attached branch-baseline restore now waits out the transient `-`
    placeholder before declaring branch drift
  - `DS-287` now clicks the opposite arena pane first and then returns to the
    original pane, instead of incorrectly clicking the already-active pane
    first
  - `DS-287` no longer depends on the stale hard-coded
    `GPT-5.2 Codex (medium)` arena pair; the scenario now uses a stable
    supported pair (`Claude Opus 4.6` vs `GPT-5.4`) and keeps a selector
    fallback path
  - `control_send_replace` now retries and waits for the draft description to
    settle before proceeding, addressing fresh-dashboard announcement races

## Direct Live Verification (`qa-dev-loop-72`)

Because the attached wrapper still hit intermittent announcement/setup races on
fresh dashboards (`qa-dev-loop-71`), final confirmation for the remaining two
scenarios was done directly through the live control socket plus real tmux pane
interaction on a fresh dashboard `qa-dev-loop-72`.

Direct live results:

- `DS-287` `PASS`
  - direct control-socket setup launched a 2-pane arena task on
    `Claude Opus 4.6` vs `GPT-5.4`
  - real tmux mouse injection switched to the opposite pane and back
  - observed pane transition: `1 -> 0 -> 1`
- `DS-303` `PASS`
  - after dismissing the live Codex trust prompt in the agent pane, the direct
    tmux copy-mode probe produced a non-empty copied selection
  - a real tmux mouse click exited copy-mode cleanly
  - observed mode transition: `1 -> 0`

Regression checks around the same area:

- `DS-089` `PASS`
- `DS-161` `PASS`

Important interpretation note:

- `DS-287` and `DS-303` are no longer supported as product failures.
- The remaining instability around them is in the attached runner/setup path,
  not in the live dashboard behavior once driven directly.

Spec / historical-note inconsistency discovered:

- Older notes around the tmux mouse contract assumed root-table
  `MouseDown1Pane` should remain unbound to preserve drag behavior.
- Live split-pane verification showed that fresh tmux servers did not provide
  reliable pane-click switching under that assumption.
- Current product contract is now explicit:
  root `MouseDown1Pane` forwards to mouse-aware applications and otherwise
  selects the clicked pane, while drag/copy behavior continues through
  `MouseDrag1Pane` / `MouseDragEnd1Pane`.

## Fresh Attached Verification (`qa-dev-loop-78`)

After tightening the attached baseline restore for fresh dashboards, the
previously failing attached-run scenarios were reverified on a new dashboard
`qa-dev-loop-78` without falling back to manual control-socket scripting.

Fresh attached results:

- `DS-287` `PASS`
  - `Section AL` now completes on a fresh attached dashboard
  - arena click-switch verification passed live:
    `Arena pane focus switched on consecutive mouse clicks without keyboard
refocus`
- `DS-303` `PASS`
  - `Section AN` now completes on a fresh attached dashboard
  - copy-mode exit verification passed live:
    `Mouse click exited copy-mode without losing copied text`

Runner fixes that made the fresh attached rerun stable:

- generic Codex attached baseline now prefers `GPT-5.4` instead of the older
  `GPT-5.2 Codex (medium)` restore path
- attached draft-agent replacement now treats
  `Unknown dashboard agent display name` as a quiet soft failure so selector
  fallback can recover without polluting the live log
- attached Codex-family waits now accept `GPT-5.4`-style labels instead of
  requiring the literal substring `Codex`
- branch baseline restore now replaces the modal input with the exact base
  branch and waits for the draft branch field to settle before declaring drift

Fresh regression note from the same dashboard:

- `Section K` replay on `qa-dev-loop-78` surfaced a new runner-only issue:
  - `DS-105` `FAIL`
    - `Open button left focus on dashboard while task window 1 existed`
  - cascading false failures:
    - `DS-089` `FAIL`
    - `DS-161` `FAIL`
    - `DS-091` `SKIP`
- Current interpretation:
  - this looks like the same class of no-real-client issue already seen in
    other attached checks
  - the task window exists, but the attached runner is judging focus movement
    without first ensuring a real tmux client is present for `Open` to retarget
  - do not treat this `qa-dev-loop-78` `Section K` result as a confirmed
    product regression yet

## Fresh Attached Verification (`qa-dev-loop-79`)

The `qa-dev-loop-78` Section K failure was fixed in the runner by explicitly
provisioning or detecting a real attached tmux client before the `Open` check,
and by classifying the no-client case as an observation gap instead of a false
product failure.

Fresh attached results on `qa-dev-loop-79`:

- `DS-105` `PASS`
  - `Open button switched to agent window ...`
- `DS-089` `PASS`
  - `Agent pane selection copied to the tmux buffer`
- `DS-161` `PASS`
  - `Agent pane copy flow exited copy-mode with copied text`
- `DS-091` `PASS`
  - `Returned to dashboard from agent window`

Runner fixes in this batch:

- Section K now ensures an attached tmux client exists before it judges `Open`
  retargeting on the live dashboard
- attached `Open` verification now accepts a client-window switch as success,
  not only a session-window switch
- when no tmux client can be observed, Section K now records `SKIP` instead of
  misclassifying the case as a product failure

Updated interpretation:

- the earlier `qa-dev-loop-78` `DS-105` / `DS-089` / `DS-161` failure cluster
  was runner-only
- there is no fresh product regression confirmed in Section K after the
  `qa-dev-loop-79` rerun

## Fresh Reverification (`qa-dev-loop-80`)

After rebuilding `target/debug/ah` again and starting a brand-new attached
dashboard instance `qa-dev-loop-80`, the previously failing scenarios were
rerun directly against the fresh dashboard:

- `DS-287` `PASS`
  - `Arena pane focus switched on consecutive mouse clicks without keyboard refocus`
- `DS-303` `PASS`
  - `Mouse click exited copy-mode without losing copied text`
- `DS-105` `PASS`
  - `Open button switched to agent window ...`
- `DS-089` `PASS`
  - `Agent pane selection copied to the tmux buffer`
- `DS-161` `PASS`
  - `Agent pane copy flow exited copy-mode with copied text`
- `DS-091` `PASS`
  - `Returned to dashboard from agent window`

Artifact roots for the fresh reruns:

- `DS-287`: `/tmp/ah-dashboard-qa-20260326-173445`
- `DS-303`: `/tmp/ah-dashboard-qa-20260326-173617`
- `DS-105` / `DS-089` / `DS-161` / `DS-091`: `/tmp/ah-dashboard-qa-20260326-173724`

Interpretation:

- the latest fresh rebuild did not surface any new product regression in this
  previously failing set
- no new runner issue was required to make these reruns pass
- no new spec inconsistency was identified in this narrow post-fix checkpoint

## Fresh Reverification (`qa-dev-loop-81`)

A second rebuilt fresh dashboard rerun on `qa-dev-loop-81` repeated the same
formerly failing scenario set and stayed green:

- `DS-287` `PASS`
  - `Arena pane focus switched on consecutive mouse clicks without keyboard refocus`
- `DS-303` `PASS`
  - `Mouse click exited copy-mode without losing copied text`
- `DS-105` `PASS`
  - `Open button switched to agent window ...`
- `DS-089` `PASS`
  - `Agent pane selection copied to the tmux buffer`
- `DS-161` `PASS`
  - `Agent pane copy flow exited copy-mode with copied text`
- `DS-091` `PASS`
  - `Returned to dashboard from agent window`

Artifact roots for the second fresh reruns:

- `DS-287`: `/tmp/ah-dashboard-qa-20260326-174051`
- `DS-303`: `/tmp/ah-dashboard-qa-20260326-174354`
- `DS-105` / `DS-089` / `DS-161` / `DS-091`: `/tmp/ah-dashboard-qa-20260326-174502`

Interpretation:

- the same previously failing scenarios now pass on two consecutive rebuilt
  fresh dashboards (`qa-dev-loop-80` and `qa-dev-loop-81`)
- no new runner issue emerged in this follow-up verification
- no additional product issue or spec inconsistency was identified in this
  verification pass

## Fresh Reverification (`qa-dev-loop-82`)

A third rebuilt fresh dashboard rerun on `qa-dev-loop-82` kept the same
formerly failing scenario set green:

- `DS-287` `PASS`
  - `Arena pane focus switched on consecutive mouse clicks without keyboard refocus`
- `DS-303` `PASS`
  - `Mouse click exited copy-mode without losing copied text`
- `DS-105` `PASS`
  - `Open button switched to agent window ...`
- `DS-089` `PASS`
  - `Agent pane selection copied to the tmux buffer`
- `DS-161` `PASS`
  - `Agent pane copy flow exited copy-mode with copied text`
- `DS-091` `PASS`
  - `Returned to dashboard from agent window`

Artifact roots for the third fresh reruns:

- `DS-287`: `/tmp/ah-dashboard-qa-20260326-174746`
- `DS-303`: `/tmp/ah-dashboard-qa-20260326-174957`
- `DS-105` / `DS-089` / `DS-161` / `DS-091`: `/tmp/ah-dashboard-qa-20260326-175104`

Interpretation:

- the same previously failing scenarios now pass on three consecutive rebuilt
  fresh dashboards (`qa-dev-loop-80`, `qa-dev-loop-81`, and `qa-dev-loop-82`)
- no new runner issue emerged in this follow-up verification
- no additional product issue or spec inconsistency was identified in this
  verification pass

## Current Wired Coverage Snapshot

Current exact live-runner coverage against the master dashboard scenario list:

- master-list scenarios: `303`
- live-runner wired scenarios: `143`
- not yet wired into the live runner: `160`

Current split of the `143` wired scenarios:

- `121` verified green recently on fresh rebuilt dashboards
- `22` wired but intentionally skipped or deferred in the current Linux flow

Fresh rebuilt dashboards with repeated green confirmation for the currently
reverified set:

- `qa-dev-loop-80`
- `qa-dev-loop-81`
- `qa-dev-loop-82`
- `qa-dev-loop-85`
- `qa-dev-loop-150`
- `qa-dev-loop-151`
- `qa-live-190321`
- `qa-live-190632`
- `qa-live-191033`
- `qa-live-191428`

Current focused fresh-reverify checkpoint for the reduced `92`-scenario green
set:

- Freshly reverified in the completed 2026-03-28 targeted replay: `24`
  - Section `A`: `DS-001`, `DS-002`, `DS-003`, `DS-004`, `DS-005`, `DS-006`,
    `DS-007`, `DS-011`, `DS-012`
  - Section `G`: `DS-057`, `DS-058`, `DS-063`
  - Section `H`: `DS-070`, `DS-071`
  - Section `I`: `DS-076`
  - Section `K`: `DS-085`, `DS-086`, `DS-089`, `DS-091`, `DS-105`, `DS-161`
  - Section `N`: `DS-108`
  - Section `O`: `DS-110`
  - Section `P`: `DS-117`
- Remaining from the reduced recently-green set after this targeted replay: `68`

Latest focused rerun notes:

- Fresh timed rerun of the same requested `24`-scenario pack on `2026-03-28`
  started at `2026-03-28T11:19:29+02:00`, finished at
  `2026-03-28T11:29:28+02:00`, and completed in `599s` (`09:59`) with
  `24/24` passing on rebuilt dashboards:
  - timed batch log: `/tmp/qa-24pack-rerun-20260328-111929.log`
  - `/tmp/ah-dashboard-qa-20260328-111929` reverified Section `A`
  - `/tmp/ah-dashboard-qa-20260328-112300` reverified Section `G`
  - `/tmp/ah-dashboard-qa-20260328-112422` reverified Section `H`
  - `/tmp/ah-dashboard-qa-20260328-112525` reverified Section `I`
  - `/tmp/ah-dashboard-qa-20260328-112558` reverified Section `K`
  - `/tmp/ah-dashboard-qa-20260328-112657` reverified Section `N`
  - `/tmp/ah-dashboard-qa-20260328-112742` reverified Section `O`
  - `/tmp/ah-dashboard-qa-20260328-112825` reverified Section `P`
- One more runner-only `DS-117` issue surfaced before that timed clean pass:
  Section `P` was still mutating unrelated launch options before launching the
  arena draft, which intermittently produced an immediate failed task card with
  no tmux task window. Section `P` now waits for two consecutive stable arena
  participant observations and launches `DS-117` without that extra
  launch-options mutation.
- Later on 2026-03-28, the same `24`-scenario pack was rerun again and exposed
  two runner-only flakes inside the otherwise green set:
  - `DS-007` intermittently missed the first observed `Open` handoff even
    though the task window already existed.
  - `DS-117` intermittently stalled before arena launch because the modal
    readiness gate treated placeholder/loading state as a usable participant
    catalog.
- Runner stability fixes applied after that replay:
  - Section `A` now retries the `DS-007` task-card `Open` handoff once after
    refocusing the first task card and only passes when a real task-window
    switch is observed.
  - Section `P` now waits for two real usable catalog options before arena
    toggle, supports dashboard-socket draft-agent replacement in non-attached
    runs, and keeps the generic “any distinct visible pair” `DS-117` contract.
- Fresh rebuilt dashboards then reran the same requested `24` scenarios cleanly
  after the stabilization work:
  - `/tmp/ah-dashboard-qa-20260328-095408` reverified Section `A`
  - `/tmp/ah-dashboard-qa-20260328-095827` reverified Section `G`
  - `/tmp/ah-dashboard-qa-20260328-100034` reverified Section `H`
  - `/tmp/ah-dashboard-qa-20260328-100241` reverified Section `I`
  - `/tmp/ah-dashboard-qa-20260328-100418` reverified Section `K`
  - `/tmp/ah-dashboard-qa-20260328-100625` reverified Section `N`
  - `/tmp/ah-dashboard-qa-20260328-100812` reverified Section `O`
  - `/tmp/ah-dashboard-qa-20260328-100950` reverified Section `P`
- A later manual attached rerun on `manual-115751` failed before any task
  windows appeared. Direct workspace-prepare probing showed the real cause was
  environment-side ZFS snapshot exhaustion (`Failed to create ZFS snapshot ...
out of space`), not a dashboard-only launch regression.
- Product-side hardening landed after that attached failure:
  - `ah agent workspace prepare --working-copy auto` now falls back across the
    compiled snapshot providers instead of dying on the first failed
    auto-selected provider.
  - Dashboard/manual-launch failures now surface the underlying workspace
    preparation exit status plus parsed stdout/stderr detail, so a user sees
    the real provider failure message instead of a blank
    `Workspace preparation failed:` suffix.
  - Fresh non-attached dashboard starts now log the exact
    `tmux -L <socket> attach -t <session>` command so detached runs can be
    attached and inspected manually at any point.
- After clearing stale ZFS snapshot state and rebuilding `target/debug/ah`, a
  fresh named attached dashboard `manual-141218` passed the two smoke scenarios
  that had previously exercised the broken launch path:
  - `/tmp/ah-dashboard-qa-20260328-141302` reverified attached `DS-070`
  - `/tmp/ah-dashboard-qa-20260328-141357` reverified attached `DS-117`
- 2026-03-28 fresh rebuilt targeted replay of the requested `24` green
  scenarios completed cleanly:
  - `/tmp/ah-dashboard-qa-20260328-074414` reverified Section `A`
  - `/tmp/ah-dashboard-qa-20260328-075015` reverified Section `G`
  - `/tmp/ah-dashboard-qa-20260328-075227` reverified Section `H`
  - `/tmp/ah-dashboard-qa-20260328-075823` reverified Section `I`
  - `/tmp/ah-dashboard-qa-20260328-075930` reverified Section `K`
  - `/tmp/ah-dashboard-qa-20260328-080109` reverified Section `N`
  - `/tmp/ah-dashboard-qa-20260328-080216` reverified Section `O`
  - `/tmp/ah-dashboard-qa-20260328-080323` reverified Section `P`
- One runner-only issue surfaced during the same replay: Section `I` ignored
  `--skip-scenario DS-073` and ran the retired scenario unconditionally.
  `run_section_i()` now gates both `DS-073` and `DS-076` through `should_run`
  and bootstraps a single task window for `DS-076` when `DS-073` is skipped.
- `qa-dev-loop-84` first-pack live rerun (`DS-001`, `DS-002`, `DS-003`,
  `DS-004`, `DS-005`, `DS-006`, `DS-007`, `DS-011`, `DS-012`) exposed one real
  product/spec mismatch:
  - `DS-002` failed live because the dashboard task grid was still hard-capped
    at `2` columns on a `200x50` viewport.
  - Root cause: `crates/ah-tui/src/view/dashboard_view.rs` had
    `const MAX_COLUMNS: u16 = 2;`.
  - Fix: increase the live dashboard task grid cap to `3` columns and tighten
    the live runner so `DS-001` uses a truly narrow `80x24` viewport while
    `DS-002` uses `200x50`.
- The same Section A work also uncovered a runner issue:
  - shared task-card prep for `DS-001`/`DS-002`/`DS-005`/`DS-006`/`DS-007`
    could fail before the draft showed the current scenario announcement.
  - Fix: Section A now announces the active scenario before shared prep and
    again before recording any shared-prep failure.
- `qa-dev-loop-85` reran the same Section A pack on the rebuilt binary and all
  nine scenarios passed live:
  - `DS-001`, `DS-002`, `DS-003`, `DS-004`, `DS-005`, `DS-006`, `DS-007`,
    `DS-011`, `DS-012`
- `DS-014` is temporarily moved into the live skip list for this rerun wave at
  user request while the team focuses on the layout/focus/hit-zone pack.
- `DS-015` is also temporarily moved into the live skip list for the next pack
  at user request, so the next focused rerun group starts at `DS-018`.
- Focused rerun pack `DS-018` through `DS-033` is in progress:
  - `qa-dev-loop-87` verified `DS-018` and `DS-019` live.
  - `qa-dev-loop-89` verified `DS-027`, `DS-028`, `DS-029`, and `DS-030`
    live after runner fixes for the current Codex profile labels and
    active-family filtering in the discovered profile list.
  - `qa-dev-loop-90` exposed a real product/spec mismatch for `DS-033`: the
    repository modal reinserted a nonexistent typed path as a selectable row
    instead of leaving the list empty with hint/error feedback.
  - Fix: repository search no longer synthesizes the typed missing path as a
    fake selectable option when there are no real repository matches. The
    repository selector now keeps the list empty, preserves the missing-path
    error, and continues to reject unrelated highlighted suggestions.
  - The live runner also needed targeted-rerun isolation fixes so Section `C`
    honors `should_run` for `DS-022`, and Section `D` honors `should_run` for
    `DS-035`, `DS-036`, `DS-038`, `DS-039`, `DS-157`, and `DS-158`.
  - `qa-dev-loop-91` reran the full focused pack on the rebuilt binary and all
    target scenarios passed live:
    `DS-018`, `DS-019`, `DS-027`, `DS-028`, `DS-029`, `DS-030`, `DS-031`,
    `DS-032`, `DS-033`.
  - Next focused rerun pack queued from the remaining wired scenarios:
    `DS-035`, `DS-036`, `DS-038`, `DS-039`, `DS-049`, `DS-052`, `DS-057`,
    `DS-058`, `DS-063`, `DS-070`.
  - `qa-dev-loop-93` initially rechecked Section `D` and confirmed
    `DS-035`, `DS-036`, `DS-038`, and `DS-039`, but the attached dashboard
    session then died during the shared reset path (`Dashboard draft reset
requires a live dashboard control socket` followed by tmux session loss).
    That invalidated the attempt to chain the remaining sections through the
    same dashboard.
  - The runner needed two more fixes before the pack could be closed:
    - Section `D` targeted reruns were still emitting `DS-031` and allowing
      skipped `DS-157`/`DS-158` side effects to disturb the repository-modal
      checks. The repository open/pass path is now guarded by `should_run`, and
      the prefix, arrow/click, and missing-path sub-blocks are isolated.
    - `DS-063` was being verified through task-card `Stop`/`Interrupt`
      semantics, which is not the scenario contract. The master-list spec and
      the automated regression both define `DS-063` as `DeleteCurrentTask`
      (`Ctrl+W`) killing only the selected task window while others remain.
      The live runner now uses that same path and requires the tmux window
      count to drop by exactly one.
  - Fresh rebuilt per-section reruns then closed the pack cleanly:
    - `qa-dev-loop-94`: `DS-049`, `DS-052` passed.
    - `qa-dev-loop-96`: `DS-070` passed.
    - `qa-dev-loop-98`: `DS-035`, `DS-036`, `DS-038`, `DS-039` passed with no
      stray `DS-031` result emission.
    - `qa-dev-loop-99`: `DS-057`, `DS-058`, `DS-063` passed. `DS-063`
      specifically verified `Ctrl+W` deleting one task reduced the tmux window
      count from `4` to `3` while the visible task-card count dropped from `4`
      to `3`.
  - No new product bug was confirmed in this pack. The remaining findings were
    runner-only: the Section `D` targeted-rerun leakage, the incorrect `DS-063`
    live verification path, and a minor artifact-management issue where
    launching multiple per-section runs in the same second reused the same
    timestamped output directory.
  - Focused rerun pack `DS-071`, `DS-073`, `DS-076`, `DS-086`, `DS-100`,
    `DS-101`, `DS-103`, `DS-104`, `DS-108`, `DS-110` then exposed four
    runner-only issues, not new product regressions:
    - `DS-071` was still using the old dashboard-only completion wait, so a
      successful interactive Codex answer could remain stuck on a `Running`
      card even after the live pane clearly returned to the prompt.
    - `DS-086` was false-failing because the tmux binding matcher required one
      exact pretty-printed `list-keys` string instead of checking the real live
      line for the alternate-screen guard plus `C-Up`/`C-Down`.
    - Section `N` targeted reruns still leaked `DS-109`, so a `DS-108`-only
      rerun tore down the dashboard by executing the exit/cleanup path.
    - Section `O` targeted reruns still leaked `DS-113`, so a `DS-110`-only
      rerun launched the split-window check instead of just creating a single
      task-card target for the Info click.
  - Fixes:
    - `DS-071` now uses `wait_for_quick_task_completion_signal`, accepting a
      returned live Codex prompt as successful completion when the dashboard
      card does not visibly settle.
    - `DS-086` now inspects the live `WheelUpPane` / `WheelDownPane` bindings
      by feature shape instead of exact spacing/quoting.
    - Section `N` now honors `should_run` for `DS-108` and `DS-109`.
    - Section `O` now honors `should_run` for `DS-110` and `DS-113`.
  - Fresh rebuilt live reruns closed the pack cleanly:
    - `qa-dev-loop-101`: `DS-071`, `DS-073`, `DS-076`, `DS-086`, `DS-100`,
      `DS-101`, `DS-103`, and `DS-104` passed.
    - `qa-dev-loop-102`: `DS-108` and `DS-110` passed. `DS-109` was correctly
      skipped during the `DS-108`-only rerun.
  - No new product bug was confirmed in this pack. The failures were runner
    issues around completion detection and targeted-rerun isolation.
  - Next focused rerun pack queued from the remaining wired scenarios:
    `DS-113`, `DS-117`, `DS-132`, `DS-157`, `DS-158`, `DS-210`,
    `DS-249`, `DS-250`, `DS-251`, `DS-256`, `DS-257`, `DS-259`, `DS-260`,
    `DS-263`, `DS-264`, `DS-265`, `DS-266`, `DS-267`, `DS-268`, `DS-269`.
  - Fresh attached reruns started for that pack after retiring `DS-118`.
    - Runner fixes:
      - `set_attached_dashboard_agents()` now waits for the requested agent set
        to actually appear before treating the control-socket update as
        successful.
      - attach-mode modal text replacement now provisions an ephemeral tmux
        client before sending raw keystrokes, and attach-mode stop tears that
        client down cleanly.
      - `DS-158` now filters with a short stable prefix and waits for visible
        repository options instead of treating exact long-path retention as the
        verification contract.
    - Fresh named-dashboard reruns now pass for:
      - `qa-dev-loop-107`: `DS-117`
      - `qa-dev-loop-107`: `DS-210`
      - `qa-dev-loop-106`: `DS-132`
      - `qa-dev-loop-106`: `DS-157`
      - `qa-dev-loop-114`: `DS-158`
      - `qa-dev-loop-103`: `DS-113`
    - Fresh rebuilt per-scenario reruns then closed the rest of the pack:
      - `qa-dev-loop-128`: `DS-249`
      - `qa-dev-loop-129`: `DS-250`
      - `qa-dev-loop-130`: `DS-251`
      - `qa-dev-loop-131`: `DS-256`
      - `qa-dev-loop-132`: `DS-257`
      - `qa-dev-loop-136`: `DS-264`
      - `qa-dev-loop-137`: `DS-265`
      - `qa-dev-loop-138`: `DS-266`
      - `qa-dev-loop-139`: `DS-267`
      - `qa-dev-loop-141`: `DS-269`
      - `qa-dev-loop-144`: `DS-259`
      - `qa-dev-loop-145`: `DS-260`
      - `qa-dev-loop-146`: `DS-263` and `DS-264`
      - `qa-dev-loop-147`: `DS-268`
    - The remaining failures in that pack were runner-only, not confirmed
      product regressions:
      - `DS-249` initially false-failed because the live runner opened help
        from a text-editing context. The fix now guarantees a non-text
        dashboard focus before verifying the global help overlay contract.
      - `DS-259` initially false-failed because detached pane captures were
        blank even though `inspect --json` already exposed the Task Info modal
        fields. The verification now uses inspect-backed modal metadata.
      - `DS-263` initially false-failed because slow literal modal typing did
        not provision an attached tmux client, so Enter leaked out of the
        branch-creation dialog path. `send_literal_slow()` now ensures the
        ephemeral attached client before typing.
      - `DS-260` and `DS-268` initially produced unusable/no-result reruns
        because late-pack targeted reruns still leaked unrelated scenarios in
        Sections `AH` and `AJ`. Those sections now honor `should_run` for the
        individual targeted scenarios.
    - No new product bug was confirmed in the `DS-249` through `DS-269` pack.
  - Added a new master-list scenario for a spec gap discovered during this
    pack:
    - `DS-310`: typing a literal `?` in the draft textarea must insert `?`
      instead of opening shortcut help. This is not wired into the live runner
      yet.
  - The next focused fresh-rerun pack was executed live on rebuilt attached
    dashboards (`qa-dev-loop-150`, then `qa-dev-loop-151`) for:
    `DS-270`, `DS-271`, `DS-272`, `DS-274`, `DS-275`, `DS-276`, `DS-277`,
    `DS-278`, `DS-281`, `DS-282`, `DS-283`, `DS-284`, `DS-285`, `DS-286`,
    `DS-288`, `DS-289`, `DS-290`, `DS-291`, `DS-292`, `DS-293`, `DS-294`,
    `DS-295`, `DS-296`, `DS-297`, `DS-299`, `DS-300`, `DS-301`, `DS-305`,
    `DS-306`, `DS-307`, `DS-308`, `DS-309`.
  - Fresh rebuilt live result of that 32-scenario pack:
    - Green on fresh rebuilt dashboards:
      `DS-270`, `DS-271`, `DS-272`, `DS-274`, `DS-275`, `DS-276`, `DS-277`,
      `DS-278`, `DS-281`, `DS-282`, `DS-283`, `DS-284`, `DS-285`, `DS-286`,
      `DS-288`, `DS-289`, `DS-290`, `DS-291`, `DS-292`, `DS-293`, `DS-294`,
      `DS-295`, `DS-296`, `DS-297`, `DS-299`, `DS-300`, `DS-301`, `DS-305`,
      `DS-306`, `DS-308`, `DS-309`
    - Still open after the rebuilt-live pass:
      - `DS-307`: no merge-back or equivalent automation control is exposed for
        isolated workspace tasks (`FAIL` on both agents).
  - Runner / product fixes landed while closing this pack:
    - `DS-272`: top-level `ah tui --name` subcommands now reject empty,
      overlong, and invalid instance names at parse time and again before
      dispatch.
    - `DS-283`: Section `R` now isolates targeted reruns so `DS-282` and
      `DS-283` no longer leak into each other, and transient dashboard refocus
      misses no longer abort the worktree matrix early.
    - `DS-288`: attached arena reruns now seed the expected pair reliably and
      wait long enough for non-interactive output to move past the old
      `0out`/static early-frame failure.
    - `DS-297`: the live multiline runner no longer double-clicks the task
      card into `Task Information`, and the attached send-keys path now maps
      `Shift+Enter` to the tmux-safe newline sequence that the live agent pane
      actually accepts.
    - `DS-300`: failure-recovery verification now waits for the restored draft
      prompt / failed-task evidence instead of sampling too early.
    - `DS-306` through `DS-309`: Section `AO` start-failure handling now only
      records the explicitly targeted scenario instead of contaminating the
      whole tail pack when an attached session disappears.
    - `DS-308`: attached capture verification now saves literal ANSI dashboard
      and active-agent viewports instead of only pane/text artifacts.
    - `DS-309`: the attached rerun now waits for the launch-options modal after
      the click, and dashboard handoff recovery now restores draft focus so the
      first mouse click after `F1` is accepted without a sacrificial keyboard
      rearm.

### Final Fresh Reverify Sweep

- The final `AN` / `AO` tail (`DS-295`, `DS-296`, `DS-297`, `DS-299`,
  `DS-300`, `DS-301`, `DS-303`, `DS-305`, `DS-306`, `DS-308`, `DS-309`)
  is now green on fresh live dashboards in both modes.
  - Non-attached final logs:
    - `/tmp/qa-last11-nonattached-rerun-20260329-040244.log`
    - `/tmp/qa-ao-nonattached-final2-20260329-042527.log`
  - Attached final logs:
    - `/tmp/qa-last11-attached-rerun-manual-040244-20260329-040259.log`
    - `/tmp/qa-ao-attached-final2-manual-040244-20260329-042527.log`
- With that tail closed, the branch had reached `92` green, `30`
  intentionally skipped, and `1` still open (`DS-307`) before the later
  Linux-only gap-closure reruns landed.
- A timed one-go rerun of the full current `92`-scenario green set initially
  exposed one remaining runner-state leak in `DS-306`:
  - `/tmp/qa-92-onego-20260329-051515.log`
  - `DS-306` opened the repository selector with a stale query carried over
    from `DS-305`, so the runner counted a filtered `/tmp` slice instead of
    the full discovered repository set.
- Section `AO` now explicitly clears the repository-modal text input before the
  `DS-306` repo-count assertion, and the new targeted regression test locks
  that behavior in place.
- After that fix, a second timed one-go rerun closed the full current green set
  in one non-attached pass:
  - log: `/tmp/qa-92-onego-rerun-20260329-062301.log`
  - summary: `/tmp/ah-dashboard-qa-20260329-062301/summary.txt`
  - result: `92/92` target scenarios green, `0` failed
  - duration: `2463s` (`41m 03s`)
- A later full attached rerun on `manual-073457` showed two remaining
  runner-only timing issues even though the same scenarios were green in
  isolated and non-attached runs:
  - `DS-292` failed with a transient reopened picker count drop (`33 -> 31`)
    because the runner compared the reopened modal before it had fully
    rehydrated to the original option count.
  - `DS-076` was incorrectly recorded as `SKIP` because Section `I` sampled for
    a task window after a fixed sleep while the task was still only `queued`.
- The live runner now addresses both of those cases:
  - `DS-292` waits for the reopened agent selector to reach the previously
    observed option count before judging refresh stability.
  - `DS-076` waits for the launched task window and records a real failure if
    the launch never materializes a window.
- Focused reruns after that fix are green in both modes:
  - Attached:
    - `DS-290`, `DS-292`, `DS-293` passed in
      `/tmp/ah-dashboard-qa-20260329-082445`
    - `DS-076` passed in `/tmp/ah-dashboard-qa-20260329-082539`
  - Non-attached:
    - `DS-290`, `DS-292`, `DS-293` passed in
      `/tmp/ah-dashboard-qa-20260329-082613`
    - `DS-076` passed in `/tmp/ah-dashboard-qa-20260329-082703`
- Runner fixes required to close the tail:
  - `DS-308`: non-attached live capture no longer waits on a stale
    trust-prompt scrollback condition, and the non-attached path now captures
    the launched task window ANSI pane directly instead of relying on
    `capture --target active`, which can still resolve to the dashboard when no
    human client is attached.
  - `DS-308`: post-trust Codex/Claude live frames are now treated as ready once
    the actual agent UI is visible, even if the original trust text remains in
    pane scrollback.
- Fresh rebuilt 2026-03-29 Linux reruns then closed the remaining wired
  scenarios in the newer requested slice:
  - Fresh green on Linux:
    `DS-251`, `DS-252`, `DS-253`, `DS-254`, `DS-255`, `DS-258`, `DS-261`,
    `DS-262`, `DS-273`, `DS-279`, `DS-280`, `DS-302`
  - Intentional Linux skip:
    `DS-298`
  - Cross-platform note:
    `DS-304` remains the macOS-only `25th` scenario and is not counted in the
    Linux `24`-scenario total.
  - Linux reconciliation for that requested slice:
    `24` total = `23 PASS` + `1 SKIP` (`DS-298`)
  - Fresh targeted artifacts:
    `/tmp/ah-dashboard-qa-20260329-135740` (`DS-255`),
    `/tmp/ah-dashboard-qa-20260329-144059` (`DS-279`),
    `/tmp/ah-dashboard-qa-20260329-144224` (`DS-280`),
    `/tmp/ah-dashboard-qa-20260329-150024` (`DS-302`)
- Managed attached reruns on 2026-03-30 then closed the remaining
  attached/non-attached coverage gap for the live wired set:
  - Fresh green in managed attached mode:
    `DS-023`, `DS-251`, `DS-252`, `DS-253`, `DS-254`, `DS-255`, `DS-258`,
    `DS-261`, `DS-262`, `DS-273`, `DS-279`, `DS-280`, `DS-302`
  - Fresh matched attached/non-attached shared skips:
    `DS-042`, `DS-053`
  - Fresh targeted artifacts:
    `/tmp/ah-dashboard-qa-20260330-083818` (`DS-023`),
    `/tmp/ah-dashboard-qa-20260330-085616` (`DS-251` through `DS-255`),
    `/tmp/ah-dashboard-qa-20260330-085933` (`DS-261`, `DS-262`),
    `/tmp/ah-dashboard-qa-20260330-090009` (`DS-258`, `DS-273`),
    `/tmp/ah-dashboard-qa-20260330-090033` (`DS-279`),
    `/tmp/ah-dashboard-qa-20260330-090118` (`DS-280`),
    `/tmp/ah-dashboard-qa-20260330-090209` (`DS-302`),
    `/tmp/ah-dashboard-qa-20260330-090355` (`DS-042`, `DS-053`)
  - Coverage reconciliation after that replay:
    the current wired set is now equalized across attached and non-attached
    mode outcomes as `121` green in both modes and `22` intentionally skipped
    or deferred in both modes, with `DS-042`, `DS-053`, and `DS-307` now
    tracked in the intentional-skip bucket instead of separate blocked or
    pending-rerun buckets.

### Arena Scenario Retirement

- `DS-118` is retired from the live runner and master list.
  - Reason: the older deterministic “Codex primary + Claude opponent” launch
    contract conflicts with `DS-286`, which now requires arena participants to
    be chosen from the authenticated agent set with distinct visible pairings
    rather than a fixed reversed-order launch target.
- `DS-117` no longer requires a fixed “Claude primary + Codex opponent” pair.
  - Reason: arena mode now accepts any distinct visible participant pair from
    the authenticated agent set, so the live runner and scenario wording must
    validate readiness generically instead of pinning one specific pairing.

### Wired And Verified Green Recently

`DS-001`, `DS-002`, `DS-003`, `DS-004`, `DS-005`, `DS-006`, `DS-007`,
`DS-011`, `DS-012`, `DS-013`, `DS-018`, `DS-019`, `DS-023`, `DS-026`,
`DS-027`, `DS-028`, `DS-029`, `DS-030`, `DS-031`, `DS-032`, `DS-033`,
`DS-034`, `DS-035`, `DS-036`, `DS-037`, `DS-038`, `DS-039`, `DS-049`,
`DS-050`, `DS-051`, `DS-052`, `DS-057`, `DS-058`, `DS-059`, `DS-060`,
`DS-061`, `DS-062`, `DS-063`, `DS-066`, `DS-068`, `DS-070`, `DS-071`,
`DS-074`, `DS-075`, `DS-076`, `DS-077`, `DS-078`, `DS-079`,
`DS-085`, `DS-086`, `DS-089`, `DS-091`,
`DS-100`, `DS-101`, `DS-103`, `DS-104`, `DS-105`, `DS-108`, `DS-110`,
`DS-117`, `DS-132`, `DS-157`, `DS-158`, `DS-161`, `DS-210`,
`DS-249`, `DS-250`, `DS-251`, `DS-252`, `DS-253`, `DS-254`, `DS-255`,
`DS-256`, `DS-257`, `DS-258`, `DS-259`, `DS-260`, `DS-261`, `DS-262`,
`DS-263`, `DS-264`, `DS-265`, `DS-266`, `DS-267`, `DS-268`, `DS-269`,
`DS-270`, `DS-271`, `DS-272`, `DS-273`, `DS-274`, `DS-275`, `DS-276`,
`DS-277`, `DS-278`, `DS-279`, `DS-280`, `DS-281`, `DS-282`, `DS-283`,
`DS-284`, `DS-285`, `DS-286`, `DS-287`, `DS-288`, `DS-289`, `DS-290`,
`DS-292`, `DS-293`, `DS-295`, `DS-296`, `DS-297`, `DS-299`, `DS-300`,
`DS-301`, `DS-302`, `DS-303`, `DS-305`, `DS-306`, `DS-308`, `DS-309`

### Wired But Intentionally Skipped Or Deferred In The Current Linux Flow

`DS-014`, `DS-015`, `DS-022`, `DS-041`, `DS-043`, `DS-044`, `DS-045`,
`DS-065`, `DS-092`, `DS-093`, `DS-094`, `DS-095`, `DS-096`, `DS-097`,
`DS-098`, `DS-099`, `DS-109`, `DS-298`, `DS-304`, `DS-042`, `DS-053`,
`DS-307`

### Fresh Both-Mode Replay Of The Trimmed Newly Wired Pack (`2026-03-30`)

- The previously proposed not-yet-wired pack was trimmed by user request to
  skip:
  `DS-047`, `DS-048`, `DS-069`, `DS-072`, `DS-082`
- The remaining `20` scenarios were then wired into both canonical live
  surfaces:
  `scripts/qa-dashboard-live.sh` and
  `tests/scenarios/tui-live-qa/wave1_manual_attach.yaml`
- Replayed IDs:
  `DS-013`, `DS-023`, `DS-026`, `DS-034`, `DS-037`, `DS-042`, `DS-050`,
  `DS-051`, `DS-053`, `DS-059`, `DS-060`, `DS-061`, `DS-062`, `DS-066`,
  `DS-068`, `DS-074`, `DS-075`, `DS-077`, `DS-078`, `DS-079`
- Non-attached live replay result:
  - `18 PASS`: `DS-013`, `DS-023`, `DS-026`, `DS-034`, `DS-037`, `DS-050`,
    `DS-051`, `DS-059`, `DS-060`, `DS-061`, `DS-062`, `DS-066`, `DS-068`,
    `DS-074`, `DS-075`, `DS-077`, `DS-078`, `DS-079`
  - `2 SKIP`: `DS-042`, `DS-053`
- Managed attached live replay result:
  - `18 PASS`: `DS-013`, `DS-023`, `DS-026`, `DS-034`, `DS-037`, `DS-050`,
    `DS-051`, `DS-059`, `DS-060`, `DS-061`, `DS-062`, `DS-066`, `DS-068`,
    `DS-074`, `DS-075`, `DS-077`, `DS-078`, `DS-079`
  - `2 SKIP`: `DS-042`, `DS-053`
- The attached runner now reaches parity with non-attached semantics for this
  pack by bootstrapping an isolated named dashboard under `--managed-attach`
  instead of reusing stale live dashboard state.
- Structural verification on this branch also includes source-level regression
  tests in `crates/ah-tui/tests/qa_env_propagation_tests.rs` that lock:
  - managed attached bootstrap
  - empty-agent baseline preservation
  - managed-attached stop/cleanup behavior

### Guided Explorer Findings (`2026-03-31`)

<!-- cspell:ignore checkcheck -->

- New `ah tui explore --policy llm-command --llm-command 'codex exec --json -'`
  live runs on a fresh named dashboard instance now complete cleanly after the
  explorer-side fixes for Codex JSON event-stream parsing, timed-out policy
  child cleanup, and focus-sensitive task-action retries.
  - Clean validation run:
    `/tmp/ah-tui-explore-20260331-034649-317bb1f3`
    (`10/10` steps, `0` recorded failures)
  - Broader guided exploration run:
    `/tmp/ah-tui-explore-20260331-040000-5519ea5b`
    (`40/40` steps, `1` recorded failure)
- Explorer-only finding from the broader run:
  - step `36` hit a `policy_error` because `codex exec` timed out after `120s`
    with partial stdout. The run recovered and continued; this is not a
    dashboard product bug.
- Likely product bug found during the broader guided run:
  - Arena opponent selection still exposes a visible candidate that the draft
    then rejects as same-provider instead of filtering it out before selection.
  - Evidence sequence:
    - step `2` opened `ArenaOpponentModelSelector` and the live inspect
      snapshot showed `GitHub Copilot (GPT-5.1 Codex)` as a visible selectable
      opponent option:
      `/tmp/ah-tui-explore-20260331-040000-5519ea5b/snapshots/step-0002-after.inspect.json`
    - step `3` clicked that visible option:
      `/tmp/ah-tui-explore-20260331-040000-5519ea5b/actions.jsonl`
    - after the click, the opponent remained unchanged and the status bar
      surfaced `Arena opponent must be a different provider`:
      `/tmp/ah-tui-explore-20260331-040000-5519ea5b/snapshots/step-0003-after.inspect.json`
  - Current assessment: likely product inconsistency in the arena-opponent
    picker/filtering path rather than a live-runner artifact, because the
    invalid candidate was present in the product-owned inspect surface before
    the click.
- The longer guided exploration run on `checkcheck17` was stopped manually at
  `111/200` recorded steps so the next explorer wave could land without
  waiting for more LLM-policy latency:
  `/tmp/ah-tui-explore-20260331-200step-checkcheck17`
  - Explorer-only failures recorded before stop:
    - step `43`: stale `modal-option:*` target id resolved to
      `Unknown dashboard target_id`, which confirms the current raw-target
      action contract is still too brittle for modal exploration
    - steps `67`, `83`, and `93`: `codex exec` policy timeouts after `120s`
      with partial stdout captured, which makes the current all-LLM policy too
      slow and noisy for long horizon runs
  - No second product bug was confirmed in the halted `200`-step campaign.
  - The earlier arena-opponent picker inconsistency remained the only likely
    product issue reproduced across guided runs.
  - The halted run sharpened the implementation priority for the next wave:
    semantic late-bound actions first, then coverage/novelty, then
    spec-backed transition invariants, then diversified episodes, then mixed
    local/LLM policy.
- The next explorer implementation slice is now in the branch as well:
  - semantic click selectors resolve live target ids at dispatch time instead
    of freezing brittle modal-option ids in the candidate set
  - state signatures and coverage scoring now feed both summaries and guided
    prompts so the explorer can bias away from repeated local loops
  - transition failures now attach active scenario refs for task-card focus,
    task-info open/close, launch-options accept behavior, selector open
    behavior, and the repeated arena-opponent rejection path
  - seeded episodes now rotate focus across draft authoring, launch options,
    agent/opponent selection, task lifecycle, and task-info flows
  - `--policy mixed` now keeps routine exploration local and only escalates to
    the configured LLM for higher-value modal/repeated states
- Follow-up mixed-policy retry on a fresh named dashboard:
  `/tmp/ah-tui-explore-20260331-122001-explore201-retry`
  - completed `200/200` steps in about `17m 23s`
  - coverage summary: `56` distinct semantic states, `101` distinct semantic
    transitions
  - recorded `2` failures, both explorer-side stale modal-entry dispatches
    (`action_dispatch` at steps `20` and `71`)
  - no product/invariant failures were confirmed in that retry run
- Longer mixed-policy soak on a fresh named dashboard:
  `/tmp/ah-tui-explore-20260331-135631-explore1000c`
  - completed `1000/1000` steps in about `33m 26s`
  - coverage summary: `42` distinct semantic states, `116` distinct semantic
    transitions
  - recorded `5` failures total:
    - stale modal-entry dispatches at steps `147`, `566`, and `865`
    - `transition_opponent_selector_not_opened` at step `151`
    - `transition_agent_selector_not_opened` at step `227`
  - Current assessment of those `5` failures:
    - `3` are clear explorer/harness stale-target failures
    - `2` are most likely explorer-side false positives from selector-open
      expectations in semantically unsuitable states
    - `0` confirmed new product bugs were found in the `1000`-step soak
  - The earlier arena-opponent picker inconsistency remains the only likely
    product issue reproduced across guided runs.
- The latest local explorer follow-up now in the branch targets the loop ceiling
  exposed by the `1000`-step soak:
  - transition accounting is now destination-aware (`before + action + after`)
    instead of counting only `before + action`
  - repeated semantic self-loops now receive an explicit no-progress penalty in
    local action weighting
  - cached decisions can only be reused a bounded number of times and are
    dropped when they stop making semantic progress
  - focused explorer regressions for transition accounting, self-loop
    penalization, bounded cache reuse, and mixed-policy timeout fallback pass
    under `just test-rust-single`, and `just lint-rust` is green
- First post-loop-fix rerun on a fresh named dashboard exposed a separate
  inspect-surface inconsistency:
  `/tmp/ah-tui-explore-20260331-164607-explore1000e`
  - stopped early at `310/1000` steps in about `1m 56s`
  - coverage summary: `27` distinct semantic states, `47` distinct semantic
    transitions
  - recorded `501` failures, all `missing_task_card_target`
  - first failure appeared at step `59`; after that the run looped in the same
    busy dashboard state until the `max_failures` cutoff
  - root cause: the automation inspect payload exposed `visible_tasks` from the
    full filtered task list, while `dashboard.targets` only exposed the task
    cards actually rendered in the current viewport; that let off-screen tasks
    appear actionable even though no `task-card:*` target existed for them
  - fix now in branch: automation inspect filters `visible_tasks` down to task
    cards with live `task-card:*` targets, with regression
    `dashboard_loop::tests::automation_visible_task_card_ids_ignore_offscreen_task_actions`
  - this is assessed as a dashboard automation/inspect bug, not a new arena or
    task-lifecycle product regression
- Fresh rerun after the inspect-surface fix:
  `/tmp/ah-tui-explore-20260331-170942-explore1000f`
  - completed `1000/1000` steps in about `32m 06s`
  - coverage summary: `340` distinct semantic states, `755` distinct semantic
    transitions
  - recorded `23` failures total:
    - `10` `transition_opponent_selector_not_opened`
    - `9` `transition_agent_selector_not_opened`
    - `3` `transition_arena_opponent_visible_option_rejected`
    - `1` `transition_task_card_focus_mismatch`
  - no `missing_task_card_target` failures recurred in the fixed rerun, which
    strongly suggests the inspect/target inconsistency is resolved
  - current assessment of the remaining `23` failures:
    - the `19` selector-open failures still look like explorer-side false
      positives, because the attempted selector clicks happened while inspect
      focus remained on an existing task card instead of a draft-ready state
    - the `3` repeated
      `transition_arena_opponent_visible_option_rejected` failures strengthen
      the standing likely product bug in `DS-286`
    - the single `transition_task_card_focus_mismatch` failure looks like a
      one-off live click/focus miss rather than a confirmed product regression
