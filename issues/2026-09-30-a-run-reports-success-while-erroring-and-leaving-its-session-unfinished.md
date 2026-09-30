# A run reports `succeeded` while printing a teardown error and leaving its own session non-terminal

|             |                                                    |
| ----------- | -------------------------------------------------- |
| Status      | open                                               |
| Recorded    | 2026-09-30                                         |
| Observed in | agent-harbor @ c04d8ea398 |
| Area        | `crates/ah-cli/src/review.rs`; `crates/ah-cli/src/review_session.rs` — `finish_run` |

## Observed

A detached three-reviewer run (`88759081-48a8-4518-8bdd-6fd7c18b9aa5`) ended with
three views of itself that do not agree. In the order a reader meets them:

```
$ ah session report 88759081-…
review 88759081-… succeeded: 3 reviewers, 3 passed, 0 failed after 2h21m;
loop smart resolved a reviewer merge conflict in 4 file(s) …
next: nothing — every reviewer passed
```

…while the last line the run itself printed is an error:

```
Error: security-injection: failed to deliver schema-validation nudge to reviewer
session (attempt 1): security-injection reviewer cancelled through review session
status stopped
```

…and the run's own session never reached a terminal state:

```sh
$ sqlite3 …/daemon.sqlite "select status,ended_at from sessions where id='88759081-…'"
stopping|            # no ended_at
```

All three reviewers genuinely passed and the conflict resolution genuinely landed
(commit `58a97bad`, 202 insertions over 4 files, authored
`Agent Harbor review loop <review-loop@agent-harbor.invalid>`), so `succeeded` is not
a lie about the review. It is silent about two things that a reader following the
advertised interface — `ah session report` is the *single* advertised interface, by
design — cannot discover from it.

`stopping` is not a bug on its own: `finish_run` deliberately leaves the parent
non-terminal when not every child's resources were released, "because a parent marked
done over an unreleased child resource is exactly how that resource becomes an orphan
nothing can reach". The defect is that this state is invisible where a reader looks.

## Expected

`specs/Agent-Notification-Channel.md` § "The final report" makes `ah session report`
the one place a reader has to look: "A finished session advertises exactly one
command… That is the whole retrieval interface". A retrieval interface that is the
only one must therefore carry everything the reader needs, and a run whose resources
were not released is exactly such a fact — it is the difference between "done" and
"done, and something of yours is still allocated".

`specs/Task-Resource-Management.md` § "Summary" is the stronger ground: it promises
"anything unresolved is **surfaced to a human**". A parent left `stopping` over an
unreleased child resource is the canonical unresolved thing, and it is surfaced
nowhere — not in the report, not as a notification, only as a row an operator would
have to know to query.

**Where the specification is incomplete.** § "The final report" says a run's terminal
state is derived from its workers and the steps the run owns (collection, merge,
post-completion). Teardown is not in that list — this issue's sibling
(`2026-09-29-a-workspace-with-time-travel-snapshots-can-never-be-released`) records
the same omission from the other end. **Proposed**: the report states the run's
resource disposition as well as its verdict, and a run left non-terminal says so in
the one interface a reader is told to use. "Succeeded, and every resource released"
and "succeeded, and three workspaces are still held" are different outcomes for the
reader even when the review itself is identical.

## Evidence

Quoted above, all from the same run. The three views are produced by: `SessionReport`
(`session report`), the run's stderr, and the `sessions` row via `finish_run`.

The error itself is worth a second look and is *not* claimed as a defect here: the
nudge failed because the reviewer's session was already `stopped`, which is the
child-row batching recorded in
`issues/2026-09-30-a-parent-cannot-see-that-its-session-fanned-out.md`. Whether a
schema-validation nudge should be attempted against a child the run has already marked
terminal is a separate question from whether the run should report success while it
failed.

Not established: which child's resources were not released, or whether they were
released and the parent simply was not updated. The `stopping` row does not say, which
is itself part of the gap.

## Suggested direction (optional)

The report already carries `run_steps` for collection, merge and post-completion; the
disposition is another such step, and `finish_run` already computes exactly the
predicate it needs (`children_released`). So the wiring is small; the judgement is
what the reader is told. "Succeeded with resources held" should probably not read as a
failure — the review did succeed — but it must not read as an unqualified success
either.

## Related

- `specs/Agent-Notification-Channel.md` § "The final report"
- `specs/Task-Resource-Management.md` § "Summary" — "anything unresolved is surfaced to a human"
- `issues/2026-09-29-a-workspace-with-time-travel-snapshots-can-never-be-released.md` — teardown missing from the outcome, from the other end
- `issues/2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live.md` — the vocabulary that would make `stopping` expressible as an outcome
