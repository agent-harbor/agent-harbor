# How to Run Implementation Dogfooding Campaign Loops

This runbook is for using Agent Harbor itself to implement Agent Harbor
milestones. The campaign is a long-horizon `ah implement` run whose inner agent
repeats the implementation-agent workflow — read the next incomplete milestone,
implement its deliverables, run its verification, update its status — until an
entire milestone phase is complete. The outer supervising agent validates that
Agent Harbor classified and surfaced that work correctly through the loop
driver, REST API, `ah session` commands, WebUI, and `ah browser`.

It is the implementation counterpart to
`docs/contributors/how-to-run-issue-fixing-dogfooding-campaign-loops.md`: that
guide drives `ah task` to fix failing tests; this one drives `ah implement` to
build the next milestones from a plan file.

If a user says "read this file and run an implementation campaign", treat this
document as the operating procedure. Unless the user names a different plan, the
campaign target is:

```
milestones/Browser-Automation/Session-Acquisition.milestones.org
```

whose first shippable slice is **Phase 1 (Linux), milestones M2–M7**.

## Ground Rules

- Follow `specs/Implementation-Agent.md` and
  `specs/Long-Horizon-Task-Execution.md`.
- Follow `specs/Milestones-Files.md` for the milestone-file format
  (statuses, deliverable checkboxes, verification blocks).
- Follow `docs/contributors/Designing-Automated-Tests.md` for every test the
  milestones require.
- The `.milestones.org` file **is** the loop's persistent state and its
  communication channel. Deliverables are checked `[x]` and milestone
  `:status:` moves to `completed` only when the deliverables are done **and**
  their verification passes. Never mark a milestone complete without its
  verification.
- A milestone's Verification block lists real tests. Those tests are part of the
  deliverables — write them (at the lowest meaningful layer plus higher-layer
  coverage) and make them pass. Never disable, skip, or weaken a test to move a
  milestone forward.
- Respect `:depends_on:`. Do not implement a milestone before its dependencies
  are `completed`.
- If a blocking technical challenge cannot be resolved, document it in the
  milestone file as a concrete open item (failing command + evidence) and
  proceed with what can be completed — do not fake completion.
- **Use the codex agent as the implementer** (`--agent codex`). This campaign
  dogfoods `ah implement` driving codex over the plan.
- **In-place, no-sandbox execution is mandatory — and it MUST be set explicitly,
  not relied on as a default.** The campaign runs with `--no-sandbox` and
  `--working-copy in-place`. The point is to validate `ah implement`'s prompt
  engineering and loop orchestration, not workspace isolation — a sandbox or a
  worktree/overlay would hide the very behavior under test.
  - **Prerequisite infra fix:** at time of writing `ah implement` exposes **no**
    execution-mode flag (it shells out to the loop driver with no
    sandbox/working-copy option), so the outer agent's _first_ task is to add
    explicit `--no-sandbox` and `--working-copy <auto|cow-overlay|worktree|in-place>`
    to `ah implement` and thread them through the loop driver to session creation,
    with tests. The `WorkingCopyMode` enum and `--no-sandbox` already exist in
    `crates/ah-cli/src/common_agent_flags.rs`; this is a wiring job.
  - **Verify, don't assume:** after launch, confirm via `ah session show` / the
    REST session record that each implementation/review session is actually
    running **in-place, no sandbox**. If a session is sandboxed or in a worktree,
    that is a defect to fix (add a regression test), not a default to accept.
- **The inner implementation agent receives _nothing but the milestones file_.**
  Its entire input is the Implementation-Agent prompt ("read the milestone file
  and implement the next incomplete milestone") — see
  `specs/Implementation-Agent.md`. It is deliberately not told about REST,
  the WebUI, `ah browser`, or that a campaign is running. Everything the inner
  agent needs to know must live in the `.milestones.org` file itself.
- **The outer supervising agent — the one reading this guide — owns all of the
  Agent Harbor infrastructure validation.** Its job is to prove that the loop
  driver, `ah implement`, the REST API, `ah session`, the WebUI, and `ah browser`
  all work as expected while codex does the milestone work, and to fix any
  infrastructure defect it uncovers (with regression coverage) so the campaign
  reaches its end.

## What The Campaign Must Prove

The campaign is successful only if the outer supervising agent validates all of
these surfaces while the inner implementation agent drives the milestone work:

- Plan resolution: `ah implement --dry-run` extracts the correct ordered
  execution list from the `* Milestones` stubs and honors `:depends_on:` (M2
  before M3/M4/M6; M4 after M2+M3; etc.).
- Milestone selection: a range like `M2-M7`, or omitting the range, drives the
  intended set and skips already-`completed` milestones.
- State persistence: milestone `:status:` transitions and deliverable `[x]`
  check boxes are written back into the `.milestones.org` file (not a hidden DB),
  and survive a supervisor/dispatcher restart.
- Iteration behavior: each milestone is implemented as understand → deliverables
  → verification → status, with logical commits along the way.
- Review at boundaries: `ah implement` runs `ah review` automatically at each
  milestone boundary, and review findings are visible and acted on.
- REST visibility: tasks, sessions, timeline/events, logs, snapshots, and status
  changes are visible through the REST API.
- CLI visibility: `ah task get`, `ah task sessions`, `ah session show`,
  `ah session logs`, `ah session timeline`, `ah session files`,
  `ah session diff`, and `ah session snapshots` can follow the campaign.
- WebUI visibility: the Task Details page shows the expected session graph, live
  agents, activity timeline, header health chips, files/diff panel, feedback
  surfaces, and live SSE updates described in `specs/WebUI-PRD.md`.
- Browser automation: `ah browser` can inspect and capture the WebUI so the
  monitoring validation is automated, not visual hand-waving.

Do not put the REST, `ah session`, WebUI, or `ah browser` monitoring duties into
the milestone file or the implementation agent's prompt. Those duties belong to
the outer supervising agent that launched `ah implement`.

## Preflight

Run these before launching the loop:

```bash
echo "$IN_NIX_SHELL"
just --version
cargo-nextest --version
yarn --version
node --version
prek --version
target/debug/ah implement --help
target/debug/ah review --help
target/debug/ah session --help
target/debug/ah browser --help
```

The outer supervising agent must also read the relevant orchestration and UI
specs before launch:

- `specs/Implementation-Agent.md`
- `specs/Long-Horizon-Task-Execution.md`
- `specs/Milestones-Files.md`
- `specs/WebUI-PRD.md`
- `specs/Browser-Automation/Browser-Command.md`

Establish a clean baseline so milestone verification is measured against a known
state, not stale output:

```bash
just test-rust
just test-results
python3 scripts/parse-test-results.py failed
```

Do not launch the campaign with a red baseline of unrelated failures — you will
not be able to attribute a milestone's verification result.

## Choose The Plan And Target Milestones

Read the plan and confirm what is already done vs. pending:

```bash
PLAN=milestones/Browser-Automation/Session-Acquisition.milestones.org

grep -nE "^\*\* M[0-9]+:|:status:|:depends_on:" "$PLAN"
```

For the first campaign, target the **Linux vertical slice, M2–M7** (M1 is already
`completed`; macOS/Windows phases come later and depend on this slice). The
loop resolves order from `:depends_on:`, so `M2-M7` is a valid single campaign.

## Seed The Outer Monitoring Log

The milestone file is the inner loop's state, so there is no separate backlog to
seed. Create only the outer-agent monitoring log:

```bash
mkdir -p .ah target/implementation-campaign
cat > .ah/implementation-campaign-monitoring.md <<'MON'
# Implementation Campaign Monitoring

Plan: milestones/Browser-Automation/Session-Acquisition.milestones.org
Target: Phase 1 (Linux) M2–M7

## Log
MON
```

The outer supervising agent appends to it after each check:

- timestamp
- task id and active session ids
- REST commands and outcomes
- `ah task` / `ah session` commands and outcomes
- WebUI URL checked
- `ah browser` artifacts written under `target/implementation-campaign/`
- milestone `:status:` transitions observed in the plan file
- any monitoring-layer or `ah implement` defect discovered

## Dry-Run First

Always preview the execution list before the real run. This validates plan
resolution and dependency ordering, and is itself one of the surfaces the
campaign must prove:

```bash
target/debug/ah implement M2-M7 --file "$PLAN" --dry-run
```

Expected: an ordered list starting with M2 (no deps), then M3 (deps M2), with
M4 after M2+M3, M5 after M3, M6 after M2, M7 independent — and M1 excluded as
already completed. If ordering ignores `:depends_on:`, that is a candidate bug to
test and fix, not something to work around.

## Launch Command

`ah implement` is itself the milestone-execution loop (it orchestrates
implementation → review → supervisor), so the launch command is `ah implement`
directly — that is the command under test.

```bash
target/debug/ah implement M2-M7 \
  --file "$PLAN" \
  --agent codex \
  --no-sandbox \
  --working-copy in-place \
  --mode opaque \
  --max-retries 3
```

Notes:

- **`--agent codex`** is required for this campaign (the implementer under test).
- **`--no-sandbox --working-copy in-place` are mandatory and explicit** (see
  Ground Rules). Do not rely on the loop driver's default — state the mode. If the
  binary rejects these flags, that is the prerequisite infra fix to land first
  (thread them through `ah implement` → loop driver → session creation, with
  tests), before the campaign proper begins.
- Use only flags the current binary documents (`ah implement --help`,
  [`specs/CLI/ai-workflow.md`](../../specs/CLI/ai-workflow.md)). Do **not**
  invent conveniences such as `--follow` for `ah implement`; if a needed
  convenience is missing, that is a candidate issue to file and fix, exactly as in
  the issue-fixing runbook. Milestones run one at a time: every phase of a
  milestone shares the one in-place working copy.
- `--mode transparent` copies the loop driver for editing when you are
  dogfooding changes to the driver itself; default `opaque` uses the installed
  driver.
- If the run does not auto-start a local REST server for monitoring, start one
  and pass `--remote-server` so the outer agent shares the same server.

## Outer Monitoring With REST And CLI

After launch, identify the task id from command output, WebUI URL, or REST task
list. Then run:

```bash
TASK_ID=<task-id>
BASE=http://127.0.0.1:<port>

target/debug/ah task get "$TASK_ID" --remote-server "$BASE"
target/debug/ah task sessions "$TASK_ID" --remote-server "$BASE"
```

For each active session (implementation and review sessions both appear as the
loop crosses milestone boundaries):

```bash
SESSION_ID=<session-id>

target/debug/ah session show "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session logs "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session timeline "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session files "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session diff "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session snapshots "$SESSION_ID" --remote-server "$BASE"
```

Also exercise raw REST endpoints with `curl` when debugging contract issues:

```bash
curl -fsS "$BASE/api/v1/tasks/$TASK_ID"
curl -fsS "$BASE/api/v1/tasks/$TASK_ID/sessions"
curl -fsS "$BASE/api/v1/sessions/$SESSION_ID/events"
curl -fsS "$BASE/api/v1/sessions/$SESSION_ID/timeline"
```

Expected signals:

- task status reflects the campaign lifecycle across milestones
- implementation and review sessions are distinguishable by role
- each milestone produces visible session/timeline/log evidence and commits
- the milestone file's `:status:` moves to `completed` only after that
  milestone's verification passes
- failures (a milestone stuck after `--max-retries`) are visible as errors, not
  silent stalls

Append each check and result to `.ah/implementation-campaign-monitoring.md`, and
cross-check that the plain-text `.milestones.org` status matches what REST/WebUI
report.

## Outer Monitoring With WebUI And `ah browser`

The `ah browser` validation is a product-quality gate, not a screenshot
formality. The outer supervising agent uses it to verify that the WebUI strictly
matches the relevant specs and remains usable with realistic implementation
content: long deliverable lists, multi-file diffs per milestone, review findings,
changing milestone state, and parent/child implementation→review session graphs.
The page should make the campaign understandable without reading the terminal.

Start WebUI if the run did not already hand off to it:

```bash
target/debug/ah webui --host 127.0.0.1 --port 3001
WEBUI=http://127.0.0.1:3001
```

Use `ah browser` to validate the Task Details page:

```bash
target/debug/ah browser screenshot \
  --profile default \
  --new \
  --url "$WEBUI/tasks/$TASK_ID" \
  --wait-for "[data-testid='task-details']" \
  --output "target/implementation-campaign/task-details.png"

target/debug/ah browser dom \
  --profile default \
  --url "$WEBUI/tasks/$TASK_ID" \
  --accessibility \
  --output "target/implementation-campaign/task-details.a11y.txt"

target/debug/ah browser eval \
  --profile default \
  --url "$WEBUI/tasks/$TASK_ID" \
  --json \
  --js '({
    title: document.title,
    text: document.body.innerText,
    hasTaskDetails: !!document.querySelector("[data-testid=task-details]"),
    hasSessionNavigator: document.body.innerText.includes("Sessions"),
    mentionsMilestone: /\bM[0-9]+\b/.test(document.body.innerText),
    hasChangesChip: document.body.innerText.includes("changes recorded")
  })'
```

The WebUI must show the content required by `specs/WebUI-PRD.md`:

- route-linked Task Details page
- header with task status, session count, elapsed time, pending feedback
- health chips (e.g. `changes recorded`)
- session breadcrumbs / navigator for the implementation→review session DAG
- live agents row for actionable sessions
- center activity timeline with SSE-powered updates
- files/diff or snapshot surfaces for the code each milestone produced
- feedback request/response UI when the loop asks for human input

Judge usability while validating: milestone diffs and review findings must remain
readable, live updates understandable without manual refresh, and a milestone
stuck on retries visible as actionable state rather than hidden in logs.

If a selector is missing because the implementation uses a different stable test
id, update the validation script to the local convention. If the content itself
is absent, write a WebUI unit/scenario/E2E test at the layer specified in
`Designing-Automated-Tests.md`, then fix the product.

Append the screenshot path, DOM artifact path, eval JSON, and any defect to
`.ah/implementation-campaign-monitoring.md`.

## Inner Milestone Iteration Algorithm

The inner implementation agent's per-milestone pass must do this, in order (this
mirrors `specs/Implementation-Agent.md`):

1. Read the plan file; select the next incomplete milestone whose `:depends_on:`
   are all `completed`. Read its description, deliverables, and verification.
2. Read the specs the milestone points at (for M2–M7 that is
   `Browser-Automation/README.md` §Session Acquisition and
   `Agent-Browsers/Agent-Browser-Profiles.md` §Login Acquisition Workflow).
3. Implement each unchecked deliverable; commit logical units; check the box
   `[x]` as each is done.
4. Write the milestone's verification tests at the lowest meaningful layer plus
   the required higher-layer coverage (the Verification blocks name them).
5. Run each verification command; debug until it passes. Never weaken a test to
   pass.
6. When all deliverables are checked and verification passes, signal readiness.
   Do not edit `:status:`: `ah implement` runs the boundary review and closes
   the milestone through its gate, which sets `:status:` and `:review:` together
   ([`specs/Implementation-Agent.md` § Milestone Closure](../../specs/Implementation-Agent.md#milestone-closure)).
7. Address the review's findings; the milestone stays open until the gate passes.
8. If blocked, record a concrete open item (failing command + evidence) in the
   plan and move on to any unblocked milestone.

## Outer Monitoring Cadence

After each visible inner milestone (or at each review boundary), the outer
supervising agent validates at least one monitoring surface for the live
campaign. Rotate through REST, `ah session`, WebUI, and `ah browser`. Do not ask
the inner implementation agent to perform these checks unless the defect being
fixed is specifically in one of those surfaces.

## When A Layer Fails During Dogfooding

Treat dogfooding failures as first-class bugs:

- `ah implement` mis-resolves the plan or ignores `:depends_on:`: add
  execution-list/ordering tests, then fix resolution.
- Status/checkbox writeback is lost: add loop-driver tests proving milestone
  status + deliverable marks are written to the `.milestones.org` and survive a
  dispatcher restart.
- Boundary `ah review` does not run or its findings are dropped: add
  implement↔review orchestration coverage.
- REST misses state: add handler/unit tests plus `tests/unified-e2e` or
  `acp-client-runs-scenario` coverage.
- `ah session` cannot inspect a session: add CLI request-builder/unit coverage
  plus an integration test against the REST server.
- WebUI omits required content: add ViewModel/component/scenario coverage and a
  Playwright or `ah browser` E2E check.
- `ah browser` cannot inspect the WebUI: add browser command tests or a scripted
  E2E repro under the existing browser automation harness.

Do not work around a broken layer by switching to manual observation. Fix the
layer or record a concrete blocked item with the failing command and evidence.

## Completion Criteria

The campaign (for the targeted phase) is complete when:

- Every targeted milestone in the plan has `:status: completed` with all
  deliverables checked `[x]`.
- Each milestone's Verification tests exist and pass (status `passing`), at the
  documented layers, with no new skips or weakened assertions. "Pass" means
  executed: the full-suite report of the completing commit
  (`just test-results --profile default`) lists each of them by name as passed.
  A verification test that returned early (`skip_in_ci!` with `CI` set, or a
  missing prerequisite) has not passed; run it where it executes, or with
  `AH_RUN_CI_SKIPPED_TESTS=1` so that it fails instead of skipping.
- The boundary `ah review` for each milestone ran and its findings were resolved
  or recorded as real follow-up items.
- `just test-rust` (and any package suites the milestones touched — Electron,
  WebUI, lint, `prek`) are green.
- REST, `ah session`, WebUI, and `ah browser` evidence for the campaign is
  recorded under `.ah/implementation-campaign-monitoring.md` or
  `target/implementation-campaign/`.
- Any remaining limitation is documented as a real open item in the plan with a
  failing command, not hidden by a skip, a faked checkbox, or a premature
  `completed` status.

When Phase 1 (Linux, M2–M7) is complete and green, repeat the campaign for
Phase 2 (macOS, M8–M9), then Phase 3 (Windows, M10–M11), then Phase 4 (M12) —
each depends on the prior phase's core.
