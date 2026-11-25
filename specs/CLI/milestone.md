# AH CLI: Milestone Management and Verification

[← Back to CLI Overview](README.md)

---

## 16) Milestone Files (`ah milestone`)

Commands for creating `.milestones.org` files. Validation is handled by `ah lint`. See [Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md).

### ah milestone create

```text
ah milestone create [OPTIONS] <NAME>

DESCRIPTION
  Create a new milestone file with the standard structure (Document, Introduction,
  Milestones sections). The file is created in specs/ by default.

OPTIONS
  --dir <PATH>               Directory to create the file in (default: specs/)
  --milestones <N>           Number of initial milestone stubs (default: 3)
```

EXAMPLES:

```bash
# Create a new milestone file
ah milestone create My-Feature

# Create with custom location and milestone count
ah milestone create --dir specs/AgentHarborFS --milestones 5 Branch-Support
```

## 23) Milestone Verification (`ah milestone`)

Extended milestone management with automated verification gates.

### ah milestone create

```text
ah milestone create <NAME> [OPTIONS]

DESCRIPTION
  Create a new milestone file with standard structure.

OPTIONS
  --dir <PATH>          Directory to create the file in (default: specs/Public)
  --milestones <N>      Number of initial milestone stubs (default: 3)
```

### ah milestone check

```text
ah milestone check [FILE] [OPTIONS]

DESCRIPTION
  Verify milestone file integrity and completion gates. Runs four automated
  checks in sequence:
  1. Structural lint (delegates to `ah lint`; its `spec-changes.record`
     warnings are not printed, because gate 4 judges those records)
  2. Completed milestones have every deliverable row addressed (ticked
     `[x]`), with every `addressed:` line well formed. Rows addressed
     without being implemented (`finding`, `not-applicable`) are listed per
     milestone as "addressed, not implemented: N", each with its status,
     decider, date and reason, whether the gate passes or fails. See
     Milestones-Files.md "Deliverable Rows"
  3. Verification criteria for completed milestones are met
  4. Completed milestones satisfy the per-entry specification approval policy

  Auto-discovers the milestone file if FILE is omitted (searches for
  *.milestones.org in the repository).

OPTIONS
  --run-tests           Also run tests referenced by verification criteria

                        NOT IMPLEMENTED: `--diff-base <REV>` (compare the
                        milestone's review record with `git diff <REV>..HEAD`;
                        see Milestones-Files.md "What the gates enforce"). It
                        is planned (☐); the per-entry approval gate does not
                        depend on it.

EXIT CODES
  0   All gates pass
  1   One or more gates failed

EXAMPLES
  ah milestone check
  ah milestone check specs/MVP.milestones.org --run-tests
```

The approval policy comes from the normal layered configuration, including the
explicit global `--config` file. The per-entry contract in
[Milestones-Files.md](../../ah-lib/specs/Milestones-Files.md#review-record)
applies to completed milestones during `check`; pending entries in planned or
in-progress milestones remain legal.

### ah milestone complete

```text
ah milestone complete <ID> [FILE] [OPTIONS]

DESCRIPTION
  Close a milestone through the enforced integrity + completion gate. This is a
  check-then-close operation: it runs `ah lint` plus the same gates as
  `ah milestone check` (structural integrity, all deliverables `[x]`,
  verification criteria and per-entry specification approval satisfied) and
  ONLY if every gate passes does it flip the
  milestone's `:status:` to `completed`. If any gate fails it exits non-zero,
  prints the failing gate, and leaves `:status:` unchanged.

  A ticked row that carries an `addressed:` line (a `finding` or
  `not-applicable` row, decided by a named human) satisfies the deliverable
  gate. The gate prints every such row of the target, and the closing message
  gives their count. Nothing more is required for them.

  Use this as the boundary gate in every orchestrator instead of trusting an
  agent to hand-edit `:status:`, because agents given only prompt instructions
  routinely forget to update the milestone file correctly. Complements
  `ah milestone check`, which only checks and never writes.

  For indexed milestone wikis the status is written to both the root execution
  index and the selected detail page; for split-only directories it is written
  to the detail page.

  Auto-discovers the milestone file if FILE is omitted (searches for
  *.milestones.org in the repository).

OPTIONS
  --run-tests           Also run tests referenced by verification criteria before
                        closing (recommended in CI / autonomous runs)

                        NOT IMPLEMENTED: `--diff-base <REV>` (also require the
                        milestone's review record to match
                        `git diff <REV>..HEAD`). It is planned (☐); every loop
                        will pass the base recorded with `milestone_started`.
                        Per-entry approval is enforced without it.

EXIT CODES
  0   All gates passed; milestone status set to `completed`
  1   One or more gates failed; status left unchanged

EXAMPLES
  ah milestone complete M2
  ah milestone complete M2 specs/MVP.milestones.org --run-tests
```

Completion checks the target milestone's records, including an already completed
target. It uses the same layered approval policy as `check` and
`ah review milestone`; other milestones' pending entries and M0/FM0 checkboxes do
not approve or block the target's specification changes.

When the gate flips the status it also announces the milestone boundary on the agent
notification channel: one `workflow.milestone_landed` into the queue of the session that
launched the workflow (resolved like every producer's recipient — `AH_NOTIFY_SESSION_ID`
(deprecated alias `AH_SUPERVISOR_SESSION_ID`), then `AH_SESSION_ID`, then a detached run's own session), naming the milestone id, the
plan file's name and `ah milestone status <plan>` as its `follow_up`. A refused gate, a
milestone that was already completed, and a run with no session to tell publish nothing.
`ah review milestone` is the same gate and announces the same way
([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § "2. Progress from
sessions this agent spawned").

### ah milestone announce

```text
ah milestone announce <ID> [FILE]

DESCRIPTION
  Announce a milestone the file records as completed on the agent notification
  channel (`workflow.milestone_landed`). `ah milestone complete` and
  `ah review milestone` announce the milestone they close by themselves; this is
  for a workflow that records a milestone's completion without that gate — the
  native loop driver's planning strategy runs it for every milestone its
  supervisor accepts. Refused, naming the recorded status, for a milestone the
  file does not record as completed: nothing landed. A completed milestone with
  no session to tell is not an error, and says so.

EXIT CODES
  0   Announced, or completed with nobody to tell
  1   The milestone is not recorded as completed, or not found
```

### ah milestone record

☐ Proposed (2026-10-31, Graph-Workflows GW5; pending the operator's approval).

```text
ah milestone record <ID> --type <TYPE> [--payload <JSON>]

DESCRIPTION
  Append one typed entry to milestone <ID>'s log in the plan of the current
  workspace — the plan file that names the milestone, found the way the SDK's
  `appendMilestoneEntry` finds it — with the same writer and format (an
  `*** SDK Entry` under the milestone's section). For a program that holds no
  SDK credential: the step script of `ah implement --graph`'s shipped graph
  templates runs as a script node, which is given none, and records
  `milestone_started`, `supervisor_decision` and `milestone_completed` with it
  at the points the script loop records them through the SDK
  ([Graph-Workflows.md](../Graph-Workflows.md#loop-modes-and-shipped-graphs)).

OPTIONS
  --type <TYPE>       milestone_started | milestone_completed |
                      supervisor_decision | deliverable_marked_done |
                      manager_note
  --payload <JSON>    The entry's payload, a JSON value (default: {})

EXIT CODES
  0   Recorded
  1   Unknown type, a payload that is not JSON, or no plan names the milestone
```

### ah milestone list

```text
ah milestone list [FILE]

DESCRIPTION
  List milestones and their status in a table format. Shows milestone ID,
  title, status, and deliverable progress (completed/total).

EXAMPLES
  ah milestone list
  ah milestone list specs/MVP.milestones.org
```

### ah milestone status

```text
ah milestone status [FILE]

DESCRIPTION
  Show current milestone progress. Displays the current milestone (from
  Document properties), overall completion, and deliverable details for the
  active milestone.

EXAMPLES
  ah milestone status
```

---

[← Back to CLI Overview](README.md)
