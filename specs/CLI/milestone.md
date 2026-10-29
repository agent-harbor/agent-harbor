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
  Verify milestone file integrity and completion gates. Runs three automated
  checks in sequence:
  1. Structural lint (delegates to `ah lint`)
  2. Completed milestones have all deliverable checkboxes checked
  3. Verification criteria for completed milestones are met

  Auto-discovers the milestone file if FILE is omitted (searches for
  *.milestones.org in the repository).

OPTIONS
  --run-tests           Also run tests referenced by verification criteria
  --diff-base <REV>     ☐ Also check each milestone's review record (Spec
                        Changes, test files, Key Source Files, Implementation
                        Details) against `git diff <REV>..HEAD`; see
                        Milestones-Files.md "What the gates enforce"

EXIT CODES
  0   All gates pass
  1   One or more gates failed

EXAMPLES
  ah milestone check
  ah milestone check specs/MVP.milestones.org --run-tests
  ah milestone check milestones/MVP.milestones.org --diff-base 4e1a9c2
```

### ah milestone complete

```text
ah milestone complete <ID> [FILE] [OPTIONS]

DESCRIPTION
  Close a milestone through the enforced integrity + completion gate. This is a
  check-then-close operation: it runs `ah lint` plus the same gates as
  `ah milestone check` (structural integrity, all deliverables `[x]`,
  verification criteria satisfied) and ONLY if every gate passes does it flip the
  milestone's `:status:` to `completed`. If any gate fails it exits non-zero,
  prints the failing gate, and leaves `:status:` unchanged.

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
  --diff-base <REV>     ☐ Also require the milestone's review record to match
                        `git diff <REV>..HEAD`, and refuse a `pending` spec
                        approval when `[milestones] spec-approval = "required"`.
                        Every loop passes the base recorded with
                        `milestone_started`

EXIT CODES
  0   All gates passed; milestone status set to `completed`
  1   One or more gates failed; status left unchanged

EXAMPLES
  ah milestone complete M2
  ah milestone complete M2 specs/MVP.milestones.org --run-tests
```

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
