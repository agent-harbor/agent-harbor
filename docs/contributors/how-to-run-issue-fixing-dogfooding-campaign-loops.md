# How to Run Issue-Fixing Dogfooding Campaign Loops

This runbook is for using Agent Harbor itself to fix Agent Harbor test
failures. The campaign is a long-horizon `ah task` run whose inner agent repeats
the contributor test-fixing workflow until the failing suites are green. The
outer supervising agent validates that Agent Harbor classified and surfaced that
work correctly through the loop driver, REST API, `ah session` commands, WebUI,
and `ah browser`.

If a user says "read this file and execute a campaign", treat this document as
the operating procedure.

## Ground Rules

- Follow `docs/contributors/how-to-run-all-test-suites-to-fix-issues.md`.
- Follow `docs/contributors/Designing-Automated-Tests.md`.
- Never disable, ignore, delete, or weaken a failing test to get green output.
- Every confirmed product or harness bug gets an automated regression test at
  the lowest meaningful layer plus the relevant higher-layer coverage.
- Establish the Rust failure baseline with one `just test-rust` run before
  launching the campaign.
- Use the documented `just test-*` targets for focused iteration.
- Use in-place working copy mode and no sandbox for this dogfooding campaign.
  The point is to validate prompt engineering and loop orchestration, not
  workspace isolation.

## What The Campaign Must Prove

The campaign is successful only if the outer supervising agent validates all of
these surfaces while the inner task agent drives the issue-fixing work:

- Loop selection: a natural loop-like `ah task` prompt, without naming the
  long-horizon spec or forcing a strategy label, causes the Start-Up Agent to
  select a repeated curated-backlog style strategy.
- Loop persistence: loop state is stored in files such as `.ah/backlog.md` and
  `.ah/loop-state/*.json`, not in the Rust database.
- Iteration behavior: each iteration picks a focused issue, reproduces it,
  fixes root cause, adds/updates tests, verifies the fix, records the outcome,
  and then continues.
- REST visibility: tasks, sessions, timeline/events, logs, snapshots, and
  status changes are visible through the REST API.
- CLI visibility: `ah task get`, `ah task sessions`, `ah session show`,
  `ah session logs`, `ah session timeline`, `ah session files`,
  `ah session diff`, and `ah session snapshots` can follow the campaign.
- WebUI visibility: the Task Details page shows the expected session graph,
  live agents, activity timeline, header health chips, files/diff panel,
  feedback surfaces, and live SSE updates described in
  `specs/Public/WebUI-PRD.md`.
- Browser automation: `ah browser` can inspect and capture the WebUI so the
  monitoring validation is automated, not visual hand-waving.

Do not put the REST, `ah session`, WebUI, or `ah browser` monitoring duties in
the prompt sent to the inner agent. Those duties belong to the outer supervising
agent that launched the task.

## Preflight

Run these before launching the loop:

```bash
echo "$IN_NIX_SHELL"
just --version
cargo-nextest --version
yarn --version
node --version
prek --version
target/debug/ah task create --help
target/debug/ah session --help
target/debug/ah browser --help
```

The outer supervising agent must also read the relevant orchestration and UI
specs before launch:

- `specs/Public/Long-Horizon-Task-Execution.md`
- `specs/Public/WebUI-PRD.md`
- `specs/Public/Browser-Automation/Browser-Command.md`

Capture the current failure baseline. Start with one Rust workspace run so the
failed-results listing is fresh:

```bash
just test-rust
just test-results
just test-results-failures
python3 scripts/parse-test-results.py failed
python3 scripts/parse-test-results.py rerun-filter
```

Do not launch the campaign from stale or guessed failures.

## Seed The Backlog

Create `.ah/backlog.md` before launch if it does not exist. It is the shared
memory for the loop and should be append-only except for moving open items to
done.

Minimum structure:

```markdown
# Mission

STATUS: Drive the current failing test baseline to green without weakening tests.
STATUS: Add regression coverage for every confirmed issue.

# Iterations

No completed iterations yet.

# Test Status

- Baseline command: `just test-rust`
- Baseline failed tests: <count and timestamp>
- Current failed tests: <count and timestamp>
- Skips: <count and source>

# Open Items

1. high - Triage the failed JUnit list into clusters; identify one root cause
   that can close multiple failures.
2. high - Fix the first cluster with the smallest focused regression test.
```

As each iteration completes, append an entry under `# Iterations` with:

- iteration number
- selected open item
- root cause
- changed files
- tests run
- remaining failures
- commit SHA if a commit was made

Create a separate outer-agent monitoring log at
`.ah/issue-fixing-campaign-monitoring.md`. The inner task agent does not need to
write this file. The outer supervising agent should append:

- timestamp
- task id and active session ids
- REST commands and outcomes
- `ah task` / `ah session` commands and outcomes
- WebUI URL checked
- `ah browser` artifacts written under `target/issue-fixing-campaign/`
- any monitoring-layer defect discovered

## Seed The Inner Loop Context

Create `.ah/issue-fixing-campaign-context.md` before launch. This file is for
the inner task agent. It carries the ground rules without putting outer
monitoring duties into the task prompt.

```bash
cat > .ah/issue-fixing-campaign-context.md <<'CONTEXT'
# Issue-Fixing Campaign Context

You are running an Agent Harbor issue-fixing campaign in repeated focused
passes. This is not a one-shot task.

Ground rules:
- Follow docs/contributors/how-to-run-all-test-suites-to-fix-issues.md.
- Follow docs/contributors/Designing-Automated-Tests.md.
- Never disable, ignore, delete, skip, or weaken a failing test to get green
  output.
- Every confirmed product or harness bug needs automated regression coverage at
  the lowest meaningful layer plus relevant higher-layer coverage.
- Use `just test-rust` for the Rust workspace baseline when a fresh baseline is
  required.
- Use focused `just test-*` targets while iterating.
- Prefer automated tests over manual process choreography.
- Use in-place working copy mode and no sandbox for this campaign.

Working state:
- `.ah/backlog.md` is the campaign backlog and iteration log.
- Each pass should choose one high-leverage cluster, reproduce it, fix root
  cause, add/update tests, verify, and update the backlog.
- If a blocker prevents progress, record the exact failing command and evidence
  in `.ah/backlog.md`.
CONTEXT
```

## Launch Command

The user-facing shorthand "run `ah task`" maps to the current CLI subcommand
`ah task create`.

Use a prompt file so the exact activation prompt is recorded:

```bash
mkdir -p .ah
cat > .ah/issue-fixing-campaign-prompt.md <<'PROMPT'
You are running an Agent Harbor issue-fixing dogfooding campaign.

This is not a one-shot fix. Keep working in repeated focused passes until the
current failing test baseline is green or a real blocker is recorded with a
failing command and enough evidence for the next pass.

Mission:
1. Read `.ah/issue-fixing-campaign-context.md`.
2. Read docs/contributors/how-to-run-all-test-suites-to-fix-issues.md.
3. Read docs/contributors/Designing-Automated-Tests.md.
4. Inspect the current failing Rust test baseline with:
   - just test-results
   - just test-results-failures
   - python3 scripts/parse-test-results.py failed
5. Maintain `.ah/backlog.md` as the campaign state:
   - keep the open issues prioritized
   - record each completed pass with root cause, changed files, tests run, and
     remaining failures
   - add newly discovered failures instead of losing them
6. Repeat focused issue-fixing passes until all failures are fixed:
   - choose one high-leverage cluster from `.ah/backlog.md`
   - reproduce it with the narrowest documented `just test-*` target
   - find root cause
   - add or update automated regression coverage at the right layer
   - fix product or harness code without weakening tests
   - rerun focused tests
   - update `.ah/backlog.md`

Campaign constraints:
- Use in-place working copy mode.
- Disable sandboxing.
- Never disable tests, add ignores, add skips, or weaken assertions.
- Prefer focused automated tests over manual process choreography.
- Keep `.ah/backlog.md` current after every iteration.
PROMPT

target/debug/ah task create issue-fixing-dogfooding-loop \
  --prompt-file .ah/issue-fixing-campaign-prompt.md \
  --agent codex \
  --model gpt-5.5 \
  --agent-ui-style ah \
  --sandbox none \
  --working-copy in-place \
  --starting-point dirty \
  --push-to-remote false \
  --yes
```

When launching against an already-running campaign REST server instead of the
default local server, set the base URL explicitly:

```bash
BASE=http://127.0.0.1:<port>

target/debug/ah task create issue-fixing-dogfooding-loop \
  --remote-server "$BASE" \
  --prompt-file .ah/issue-fixing-campaign-prompt.md \
  --agent codex \
  --model gpt-5.5 \
  --agent-ui-style ah \
  --sandbox none \
  --working-copy in-place \
  --starting-point dirty \
  --push-to-remote false \
  --yes
```

Use a Codex model accepted by the local account. In this campaign,
`gpt-5.5` is the known-good model; if another workstation uses different
Codex account entitlements, replace the `--model` value rather than relying on
`default`.

Do not use `--follow` when an outer supervising agent is responsible for REST,
CLI, WebUI, and `ah browser` monitoring. Launch detached so the supervisor can
continue running checks. A human operator may add `--follow` when they want
Agent Harbor to hand off immediately to an interactive monitor.

If the current binary exposes `--task-executor agent-harbor` on the task path,
include it. If it is only exposed on `ah agent start`, do not invent the flag
for `ah task create`; the Start-Up Agent prompt is the activation mechanism for
this campaign and the missing CLI exposure is itself a candidate issue to test
and fix.

Operational details that matter in in-place dogfooding runs:

- Always pass an explicit branch name to `ah task create`; non-interactive
  launches should not rely on prompt-time branch selection.
- Use `--starting-point dirty` when the shared working tree already contains
  campaign state or another agent's edits that must be preserved.
- Use `--push-to-remote false` unless the local remote configuration has been
  checked and the campaign really should push task branches.
- If the context file says a fresh post-rebase `just test-rust` baseline already
  exists, the inner agent may use that baseline and move to focused iteration.
  The outer agent should not duplicate the workspace-wide baseline unless the
  baseline is stale.

## Outer Monitoring With REST And CLI

After launch, identify the task id from command output, WebUI URL, or REST task
list. Then run:

```bash
TASK_ID=<task-id>
BASE=http://127.0.0.1:<port>

target/debug/ah task get "$TASK_ID" --remote-server "$BASE"
target/debug/ah task sessions "$TASK_ID" --remote-server "$BASE"
```

For each active session:

```bash
SESSION_ID=<session-id>

target/debug/ah session show "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session logs "$SESSION_ID" --remote-server "$BASE"
target/debug/ah session recording "$SESSION_ID" --remote-server "$BASE"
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
curl -fsS "$BASE/api/v1/sessions/$SESSION_ID/fs-snapshots"
```

Expected signals:

- task status reflects campaign lifecycle
- sessions are grouped by role when role metadata exists
- loop iterations create visible session/timeline/log evidence
- session recordings and timelines contain content from the current iteration,
  not stale native Codex/Claude/Goose transcript events from an older session
- status/log/tool/file/LLM request events appear without requiring direct DB
  inspection
- failures are visible as errors, not silent stalls

Append each check and result to `.ah/issue-fixing-campaign-monitoring.md`.

## Outer Monitoring With WebUI And `ah browser`

The `ah browser` validation is a product-quality gate, not a screenshot
formality. The outer supervising agent uses it to verify that the WebUI strictly
matches the relevant specs and remains usable with realistic agent-generated
content: long prompts, verbose logs, nested session graphs, failed commands,
large diffs, changing task state, feedback requests, and partially complete loop
iterations. The page should make the campaign understandable without requiring
database inspection, terminal-only context, or prior knowledge of the inner
agent's exact actions.

Start WebUI if `--follow` did not already hand off to it:

```bash
target/debug/ah webui --host 127.0.0.1 --port 3001
WEBUI=http://127.0.0.1:3001
```

Use `ah browser` to validate the Task Details page:

```bash
# Reuse a running profile when one exists; `--new --profile default` fails if
# the default profile already has a live instance.
target/debug/ah browser instance list --json
BROWSER_INSTANCE=<instance-id>

target/debug/ah browser screenshot \
  --instance "$BROWSER_INSTANCE" \
  --url "$WEBUI/tasks/$TASK_ID" \
  --wait-for "text=Session Timeline" \
  --output "target/issue-fixing-campaign/task-details.png"

target/debug/ah browser dom \
  --instance "$BROWSER_INSTANCE" \
  --url "$WEBUI/tasks/$TASK_ID" \
  --wait-for "text=Session Timeline" \
  --accessibility \
  --output "target/issue-fixing-campaign/task-details.a11y.txt"

target/debug/ah browser eval \
  --instance "$BROWSER_INSTANCE" \
  --url "$WEBUI/tasks/$TASK_ID" \
  --wait-for "text=Session Timeline" \
  --json \
  --js '({
    title: document.title,
    text: document.body.innerText,
    hasTaskDetails: !!document.querySelector("[data-testid=task-details]"),
    hasSessionNavigator: document.body.innerText.includes("Sessions"),
    hasHaltsChip: document.body.innerText.includes("halts prevented"),
    hasChangesChip: document.body.innerText.includes("changes recorded")
  })'
```

The WebUI must show the content required by `specs/Public/WebUI-PRD.md`:

- route-linked Task Details page
- header with task status, session count, elapsed time, pending feedback
- `halts prevented` and `changes recorded` health chips
- session breadcrumbs / navigator for the task session DAG
- live agents row for actionable sessions
- center activity timeline with SSE-powered updates
- files/diff or snapshot management surfaces for recorded changes
- feedback request and response UI when the loop asks for human input

Judge usability while validating these requirements:

- realistic agent messages remain readable and do not overflow or obscure other
  controls
- live updates are understandable without manual refresh
- one live session does not create surprising duplicate SSE subscriptions or
  noisy repeated connection churn in browser console events
- failed or stalled sessions are visible as actionable state, not hidden in logs
- session navigation makes parent/child loop work clear
- file, diff, snapshot, and feedback surfaces are discoverable from the task
  details view
- dense activity from many iterations still scans cleanly

If any selector is missing because the implementation uses a different stable
test id, update the validation script to the local convention. If the content
itself is absent, write a WebUI unit/scenario/E2E test at the layer specified in
`Designing-Automated-Tests.md`, then fix the product.

Append the screenshot path, DOM artifact path, eval JSON, and any defect found
to `.ah/issue-fixing-campaign-monitoring.md`.

## Inner Iteration Algorithm

The inner task agent's repeated issue-fixing passes must do this, in order:

1. Read `.ah/backlog.md`, recent failures, and the specs relevant to the chosen
   product or test area.
2. Pick one focused item. Prefer the highest leverage cluster, not the easiest
   isolated test.
3. Reproduce with a narrow command such as:
   - `just test-rust-single <test_name>`
   - `just test-rust-package <crate>`
   - package-specific WebUI/Electron/IDE targets from the contributor guide
4. Determine root cause. Classify it as product, harness, fixture, environment,
   stale golden output, or spec/test mismatch.
5. Add or update the regression test first when practical. Use the lowest
   meaningful layer and the required higher-layer coverage.
6. Fix the code, fixture, or golden data. Golden updates are allowed only when
   the new output is explicitly spec-correct.
7. Rerun the narrow test until it passes.
8. Rerun the affected package or suite.
9. Update `.ah/backlog.md` with the result and remaining work.

## Outer Monitoring Cadence

After each visible inner-agent pass, the outer supervising agent validates at
least one monitoring surface for the live campaign. Rotate through REST, `ah
session`, WebUI, and `ah browser`. Do not ask the inner task agent to perform
these checks unless the defect being fixed is specifically in one of those
surfaces.

## When A Layer Fails During Dogfooding

Treat dogfooding failures as first-class bugs:

- Loop does not activate: add CLI/startup strategy tests proving the prompt
  selects `CUSTOM LOOP` / curated backlog, then fix activation.
- Loop loses state: add loop-driver tests proving backlog and loop-state files
  survive dispatcher restarts.
- REST misses state: add handler/unit tests plus `tests/unified-e2e` or
  `acp-client-runs-scenario` coverage.
- `ah session` cannot inspect a session: add CLI request-builder/unit coverage
  plus an integration test against the REST server.
- Session recordings show stale or cross-workspace native agent transcript
  content: add recorder/session-watcher regression coverage that launches or
  synthesizes same-workspace loop iterations and proves only the current
  session is replayed.
- WebUI omits required content: add ViewModel/component/scenario coverage and a
  Playwright or `ah browser` E2E check.
- `ah browser` cannot inspect the WebUI: add browser command tests or a scripted
  E2E repro under the existing browser automation harness.

Do not work around a broken layer by switching to manual observation. Fix the
layer or record a concrete blocked item with the failing command and evidence.

## Completion Criteria

The campaign is complete when:

- `.ah/backlog.md` has no open test-fixing items.
- `just test-rust` is green.
- Required WebUI, Electron, benchmark, lint, and `prek` targets from
  `how-to-run-all-test-suites-to-fix-issues.md` are green.
- No new skips were introduced.
- Every confirmed bug has regression coverage.
- REST, `ah session`, WebUI, and `ah browser` evidence for the campaign is
  recorded under `.ah/issue-fixing-campaign-monitoring.md` or
  `target/issue-fixing-campaign/`.
- Any remaining limitation is documented as a real open item with a failing
  command, not hidden by a skip or manual exception.
