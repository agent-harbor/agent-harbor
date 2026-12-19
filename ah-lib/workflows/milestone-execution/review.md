This is a CODEBASE review with no diff: the milestone's work is uncommitted, still
being edited, and has no branch to diff against. Build your own map of what changed
from the plan, the workspace and the repository rather than waiting for a diff.

**Review target:** milestone {{MILESTONE_ID}} from `{{MILESTONE_FILE}}`. Read that
milestone's deliverables and verification criteria; they are the contract the work is
being measured against.

**Your lens:** {{REVIEW_LENS}}. You are one of several independent reviewers, each with a
different lens. Review the work on its own merits and do not assume another reviewer has
covered anything — reviewers who defer to each other produce correlated blind spots, which
is exactly what running several of you is meant to avoid.

{{WORKSPACE}}

## The review record

The milestone's review record (`*** Spec Changes`, `*** Verification`,
`*** Implementation Details`, `*** Key Source Files`; Milestones-Files.md, "Review
Record") is what the operator reads instead of the diff. Check it against the work:

- every spec change in the diff has an entry whose `summary` states what the change does
  to the specified behaviour — a summary that misstates or understates a spec change is a
  **blocking** finding, because the operator approves specs from it;
- an entry marked `approved` records an approval the operator actually gave (its
  parenthesised note is free text and may be absent), and one marked `editorial` changes
  no behaviour;
- the tests listed are the tests added, with the status they really have;
- Implementation Details describes the architecture that was built, not the plan.

Fix the record yourself when the fix is a matter of fact (a missing file, a wrong status);
never change an `approval` value.

## What blocking means for a milestone

The protocol above is binding, including its order: verify, then fix, then commit, then
report. A finding you confirmed and fixed belongs in `fixes_applied`. `blocking_issues` is
for what you confirmed and could NOT fix — and `why_unfixed` has to say why, because a
defect filed as blocking costs a full implementation cycle and one that is silently
dropped lets broken work close.

Blocking means the milestone must not close until it is resolved. Everything smaller is a
warning. Be honest about which is which in both directions.

Do NOT edit the milestone's `:status:`, and do not run `ah milestone complete` or
`ah review milestone`. Closure is the supervisor's boundary call and runs through the
integrity gate; a reviewer that closed the milestone would be certifying its own work.
