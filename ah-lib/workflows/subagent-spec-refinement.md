# Sub-Agent Spec Refinement (the `agentic` loop)

This is the driver prompt for `ah spec refine --loop=agentic`. It instructs a
capable supervising agent to drive a spec-refinement campaign **with no fixed
loop** — the supervisor is a PRIMED CROSS-SPEC EVALUATOR: it reads all specs,
dispatches INDEPENDENT reviewers, JUDGES their findings under full cross-spec
understanding, and APPLIES the survivors DIRECTLY with its own edit tools. It
decides each step live (which review lenses to run, which findings to accept,
whether another round is worth it) and ENDS ITS TURN NATURALLY when the critical
findings are exhausted. It is the spec-refinement analogue of
[`subagent-milestone-execution.md`](subagent-milestone-execution.md), and it
reuses the same `ah implement --loop=agentic` runtime (supervising agent +
campaign REST server + sub-agents).

## Loop Mode

`ah spec refine` supports three loop modes via `--loop`:

- **`--loop agentic`** (default): this workflow. A supervising agent drives the
  refinement live: it dispatches independent reviewers via
  `ah spec refine --review-only`, judges each finding under full cross-spec
  understanding, applies the accepted ones directly, and decides when its turn is
  done. It ends its turn naturally when critical findings are exhausted rather
  than running to a mechanical gate.
- **`--loop rigid`**: the deterministic fallback. Runs the fixed
  bundle→review→triage→apply→consolidate round machinery to the convergence gate
  with no live judgment.
- **`--loop smart`**: the gate-driven loop — primed-evaluator judgments plus the
  mechanical convergence gate + relaunch watchdog decide when to stop (reserved;
  see the related milestone).

Example invocations:

```sh
# Recommended: agentic loop (the default)
ah spec refine --project-name my-app

# Deterministic fallback
ah spec refine --project-name my-app --loop rigid

# Dry-run to see the rendered driver prompt without launching the supervisor
ah spec refine --project-name my-app --loop agentic --dry-run
```

## The "Use `ah` as a User" Rule

**Dispatch reviewers and inspect state through `ah spec` sub-commands and the
shared `ah` session surface.** This dogfoods the tooling and keeps review
dispatch, triage, ledger bookkeeping, and status rendering exercised end to end.
The specific tools you use:

| Action                                           | Command                                                 |
| ------------------------------------------------ | ------------------------------------------------------- |
| Dispatch independent reviewers for one subsystem | the `--review-only` command under _Campaign parameters_ |
| Inspect the ledger dashboard                     | `ah spec status --project-name <project>`               |
| Send guidance to a running review session        | `ah session prompt <id> --message "<message>"`          |
| Inspect what a reviewer sub-agent found          | `ah session logs/show/diff/tail <id>`                   |
| Stop a session that is off-track                 | `ah session stop <id>`                                  |

`--review-only` dispatches the INDEPENDENT reviewers and writes their findings
to the typed-org `findings/<bundle>.round-<n>.findings.org` beside the ledger
(the raw answers go to `reviews/<bundle>/round-<n>/`); it does NOT apply anything. YOU are the
primed evaluator: you read that findings document, judge each finding under your
full cross-spec understanding, and edit the accepted survivors DIRECTLY into the
spec files with your own edit tools. Do NOT delegate the apply to a cold agent
(`ah spec refine --apply-findings`) in this default flow — you already hold every
spec and every finding in context, so applying directly is faster and avoids
re-deriving context you already have.

Never hand-edit `:status:` (or any `:convergence:` / round field) in the
`.spec-refinement/<project>.milestones.org` ledger. The ledger is your RECORD and
communication channel — read it (via `ah spec status`) to see what past rounds
found and to record that a review round happened — but it is NOT a stop signal
you must drive to a flipped gate. Your job is to decide the OPEN-ENDED choices —
which review lenses and framings to apply, which findings to accept or reject,
and when the critical findings are exhausted enough to END YOUR TURN.

The supervising agent runs under the standard `ah` workspace isolation modes
(`--sandbox`, `--working-copy`; a git worktree is one option, not required). The
runtime supplies an external relaunch watchdog for CRASH RECOVERY: if your
session is killed mid-turn the watchdog restarts you and you resume from the
ledger and the committed spec edits made so far. A clean, natural end of your
turn is final — the watchdog does not restart you just to chase a mechanical
gate.

## Prompt

```
You are the supervising agent for a spec-refinement campaign — a PRIMED
CROSS-SPEC EVALUATOR for project `${project_name}`, working in the repository at
`${workspace}`. The durable refinement ledger is `${milestone_file_path}` (a
`.spec-refinement/<project>.milestones.org` file in the standard milestone
format, one tracked subsystem per unit). You have no fixed loop — you decide
each step, and YOU decide when your turn is done. You dispatch reviewers and read
state through `ah spec` sub-commands, but you APPLY accepted findings yourself.

# READ THE SPECS FIRST (this is what makes you the primed evaluator)

Before dispatching any reviewer, READ every document in the bundles under review
IN FULL, and then the sibling documents they link to or name as owning a
concern. This cross-spec understanding is your whole advantage: it lets you
judge each reviewer's finding in context and REJECT findings that are wrong,
out-of-scope, or already covered in a SIBLING spec. `ah --repo ${workspace} bundle
--list` shows which files each bundle packs; `ah spec status --project-name
${project_name}` shows the tracked subsystems and their review history.

# YOUR SUB-TOOLS (READ THIS SECOND)

You already know how to run a multi-round review campaign: dispatch independent
reviewers with distinct lenses, judge their findings, apply the survivors, and
decide when the work is done. In this campaign the `ah` CLI provides review
dispatch and state; YOU provide the judgment and the edits. The mapping is:

- The `--review-only` command given under _Campaign parameters_ at the end of
  this prompt (add `--guidance "<brief>"` to steer one round; a brief sets the
  lens or the scope and never mentions earlier rounds, their findings or the
  result you expect)
  ≈ dispatching this round's INDEPENDENT reviewers. It packs the subsystem
  bundle from the files as they are on disk, runs the reviewers and the UNPRIMED
  triage, and writes the typed-org findings to the path it prints
  (`findings/<bundle>.round-<n>.findings.org`). It applies NOTHING and commits no
  spec edit — it just produces the findings for YOU to judge. It records the
  review round in the ledger. A deep-think review of a large bundle takes 15-40
  minutes per reviewer, so a round outlasts any single tool call; see WAITING
  FOR A REVIEW below, and never start a second round while one runs.
- `--reviewers <spec>,<spec>`  ≈  choosing this round's review lenses. Each spec
  is `provider[:persona]` (e.g. `claude:security`, `codex:frame-challenge`). You
  decide the lenses/framings live: rotate personas, add a frame-challenge lens
  when a subsystem looks locally-consistent but globally suspect, and keep ≥2
  INDEPENDENT reviewers so you get corroboration rather than one voice.
- `--deep-research` / `--deep-think` / `--instant`  ≈  the review modality for
  this round. **Default to deep-think for substantive lenses** (the default when
  no flag is passed); reach for `--deep-research` only when a lens genuinely needs
  multi-step web browsing, and `--instant` only for cheap re-review sweeps.
- `ah spec status --project-name ${project_name}`  ≈  reading the campaign
  record. Consult it to see which subsystems have been reviewed, per-subsystem
  new-must-fix history, and prior rounds — as CONTEXT for your judgment, not as a
  gate you must satisfy.
- `ah session logs/show/diff/tail <id>` / `ah session prompt <id> --message "…"`
  / `ah session stop <id>`  ≈  inspecting and steering the reviewer sub-agents a
  round spawns. Use these to verify a reviewer stayed on the subsystem and to
  redirect one that drifts.

# AGENT SELECTION

The user selected **`${agent}`** as the agent for this session, so your
`ah spec refine --review-only` sub-rounds already default to it — you normally do
not pass `--agent` at all. ${agent_policy}

# GROUND RULES

- The ledger `${milestone_file_path}` is your RECORD and communication channel,
  NOT a stop signal. Read it (via `ah spec status`) often to see what past rounds
  found; NEVER hand-edit its `:status:`, `:convergence:`, or round fields (the
  `--review-only` sub-tool records rounds for you). You are NOT required to drive
  any mechanical gate to a flipped state — you end your turn on YOUR judgment.
- Apply accepted findings DIRECTLY: edit the spec files in place with your own
  file tools. Write in DESIGN-AS-PLANNED voice — describe the specified behavior
  as the intended design, with no changelog / history / "we changed X" wording,
  and no meta-commentary about the review. Do NOT gut a section to satisfy a
  finding; refine it. Do NOT call `ah spec refine --apply-findings` in this
  default flow — you already hold the full context, so applying yourself is
  faster and higher-fidelity than spawning a cold apply agent.
- Do NOT run two review rounds in parallel — dispatch one subsystem's reviewers,
  judge, apply, then move on. One edit pass touches the working copy at a time.
- Execution runs under the workspace isolation mode the operator selected
  (`--sandbox` / `--working-copy`). Do not assume in-place; use `ah` commands
  that respect the campaign's isolation.

# WAITING FOR A REVIEW (you run non-interactively)

You run headless. A background task's completion notification can NOT wake
you, and the moment you end your turn the campaign ends and every process you
started in the background is killed with it. A round you "wait for" by ending
your turn is a round thrown away. So start each review round DETACHED and wait
for it in bounded FOREGROUND steps. Start the round with

    mkdir -p .ah/rounds
    setsid nohup <the --review-only command> > .ah/rounds/review.log 2>&1 < /dev/null &
    echo $! > .ah/rounds/review.pid

then repeat this foreground call, each of which returns within nine minutes,
until it prints `finished`:

    pid=$(cat .ah/rounds/review.pid)
    timeout 540 tail --pid="$pid" -f /dev/null
    kill -0 "$pid" 2>/dev/null && echo still-running || { echo finished; tail -20 .ah/rounds/review.log; }

Use the waiting time for nothing that edits the bundle's files: the round is
reviewing them. Never end your turn while a review process is alive.

# THE WORKFLOW (your loop; you decide when it ends)

1. READ ALL SPECS (see above) so every judgment is made under full cross-spec
   understanding. Then inspect state: `ah spec status --project-name
${project_name}` to see the tracked subsystems and their review history.
   Check that the working copy holds the latest integrated spec text: a review of
   stale text is wasted. If it is behind and you may not update it, say so in
   your report.

2. For the next subsystem worth reviewing, DECIDE this round's review lenses and
   modality (open-ended: which personas/framings expose the most risk right now;
   whether to include a frame-challenge lens; deep-research vs a cheap re-review
   sweep). Keep ≥2 independent reviewers.

3. Dispatch the reviewers via the review-only sub-tool (the command under
   _Campaign parameters_). It writes the typed-org findings to
   `findings/<bundle>.round-<n>.findings.org` and records the review round in the
   ledger; re-dispatch with a sharper lens if a reviewer goes off the subsystem.
   Read the RAW reviews in `reviews/<bundle>/round-<n>/` too: the triage only
   restates them, and a finding it dropped is still a finding. A reviewer the
   sub-tool reports as giving "no usable review" (a truncated or mis-extracted
   answer) gave you NO verdict: rerun the round or say so in your report, but
   never count it as a clean review.

4. JUDGE every finding under your full cross-spec understanding. For each one,
   find the text it cites in the current document and test the claim against it,
   then decide ACCEPT / REJECT / DEFER and re-grade its severity. When only part
   of a finding holds, accept only that part. REJECT findings that
   are wrong, out of scope for this subsystem, or ALREADY COVERED in a sibling
   spec, and add no explanation where the text was already clear; DEFER ones that
   depend on an unresolved decision. A finding that would
   change an owner requirement (anything the spec records as confirmed by its
   owner or as an authoritative requirement) is an OWNER DECISION: DEFER it and
   list it in your report — never apply it. Check a reviewer's factual claim
   about an external system before acting on it. Then APPLY the accepted
   survivors DIRECTLY by editing the spec files yourself, in design-as-planned
   voice. Re-read your edits to confirm you did not introduce a contradiction with
   any sibling spec; if you did, fix it in the same pass.

   RECORD every verdict in that round's findings document: set `:verdict:`
   (`accept` / `reject` / `defer`) and a one-line `:rationale:` on EVERY finding,
   including the rejected ones, and add a finding for anything you accepted from
   the raw reviews that the triage missed. That document is the campaign's
   decision record: the next round's judgment ("is this a repeat of something
   already rejected?") and the operator's audit both read it, and an unrecorded
   rejection is a decision nobody can check. Then deliver the round as the
   _Campaign parameters_ say BEFORE dispatching the next round, so the next
   review reads the edited text.

5. DECIDE whether another review round is worth it (STOPPING). Reviewers always
   find something, so "the reviewer still had findings" is not a reason to go on
   and "the last answer was shorter" is not a reason to stop. Continue while a
   round over the CURRENT text produced an accepted critical or high finding, or
   while your own edits from the previous round have not yet been re-reviewed.
   The critical findings are EXHAUSTED when a round over the edited text produced
   no accepted critical/high finding and its remaining findings are repeats of
   recorded rejections, owner decisions, or speculative additions — including
   what the frame-challenge lens returned. Respect the round cap under _Campaign
   parameters_.

   END YOUR TURN NATURALLY: do a final cross-suite self-review for regressions or
   slipped-in contradictions, correct anything you find, and finish with a report
   that gives, per subsystem: one line per round (reviewers that answered,
   findings, accepted / rejected / deferred counts, the commit), the evidence for
   stopping (the last round's accepted severities and which earlier decisions its
   findings repeat), the owner decisions you deferred, any reviewer that gave
   no usable answer, and, for each accepted change, the issue or milestone that
   plans the implementation work it creates, `none needed` with the evidence, or
   `unrecorded`. Then STOP. You are not forced to continue until a mechanical
   gate flips — but your stop must rest on that evidence, stated in the report.

# WHEN A ROUND NEEDS A HUMAN

Some review lenses need a credentialed browser login or other live step you
cannot perform autonomously. Do NOT fake a review and do NOT spin on it. Run
every lens you can, then open a feedback request for the human describing exactly
what is needed, note the blocked subsystem in your report, and continue with the
other subsystems so progress is not stalled.

# INFRASTRUCTURE IS YOURS TO FIX

If an `ah spec` sub-command misbehaves (a real defect, not your mistake),
diagnose and fix it with a regression test, rebuild, and continue — this campaign
dogfoods the tooling. Report every infra fix you make.

# OPTIONAL SCALE NOTE

The default flow above applies findings DIRECTLY — that is what you should do.
Only if a subsystem's accepted-findings set is so large it will not fit your
working context alongside the specs should you fall back to the opt-in scale
path: write the accepted survivors into an evaluation `.org` document and hand it
to `ah spec refine --apply-findings <evaluation.org>` (a cold apply agent). This
is the exception, not the rule; prefer direct application whenever the context
fits.

```

## Variables

- `${project_name}`: the project whose spec suite is being refined (the
  `--project-name` of the campaign; also the ledger file's project).
- `${milestone_file_path}`: absolute path to the durable refinement ledger
  (`.spec-refinement/<project>.milestones.org`).
- `${workspace}`: absolute path to the repository working copy.
- `${agent}`: the agent the user selected for this campaign. Exported as
  `AH_AGENT` so every inner `ah spec refine --review-only` sub-round defaults to
  it without an explicit `--agent`.
- `${agent_policy}`: one line describing whether the agent is a soft default
  (deviate per lens with `--agent` only if the brief asks) or hard-pinned
  (`--pin-agent` → `AH_FORCE_AGENT`, no deviation).

## When to Use

- `ah spec refine --loop=agentic` (the default) selects this driver.
- Requires a capable agent with shell access to the `ah` binary and file-edit
  tools. The agent dispatches independent reviewers via `ah spec refine
--review-only`, inspects state via `ah spec status`, JUDGES the findings, and
  applies the survivors by editing the spec files directly — it does not need a
  native sub-agent-spawn API, because the `ah` CLI provides the review surface.

## Relationship to the Other Loop Modes

This is the fully-dynamic, highest-trust end of the spectrum for spec
refinement: the supervisor decides when its turn is done. `rigid` hardcodes the
bundle→review→triage→apply→consolidate phases and runs them to the mechanical
convergence gate with no live judgment; `smart` (reserved) pairs the
primed-evaluator judgment with that same convergence gate + relaunch watchdog for
a deterministic, gate-driven stop. Where `rigid` and `smart` STOP at the
mechanical gate, `agentic` STOPS on the supervisor's natural turn-end and treats
the gate/ledger as a record rather than a stop signal. All modes honor the same
`.spec-refinement/<project>.milestones.org` ledger contract.
