# A run reports `succeeded` while printing a teardown error and leaving its own session non-terminal

|             |                                                                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open — **narrowed** by M7 of `milestones/2026-10-01-agentic-ux-improvements.milestones.org`, which closed the two halves originally recorded here |
| Recorded    | 2026-09-30                                                                                                                                        |
| Narrowed    | 2026-10-04                                                                                                                                        |
| Observed in | agent-harbor @ c04d8ea398; re-measured at 2424814000                                                                                              |
| Area        | `crates/ah-cli/src/review.rs` — `ReviewInvocation::run`'s recording-daemon guard, and `finish_review_invocation`                                  |

## What this file is now about

The original defect was a detached three-reviewer run
(`88759081-48a8-4518-8bdd-6fd7c18b9aa5`) that published `succeeded` while its last
printed line was an error and its own session row read `stopping` with no `ended_at`.
Two of its three parts are closed:

- **The report and the published event now agree with the exit status.** A run's
  outcome is the conjunction of its workers' verdicts _and of every phase the run
  itself owns_, and the reviewer phase — which is what errored on that run, with all
  three reviewer reports passing on disk — is one of those phases. Closed by M7's
  phase ledger (`ReviewPhase`, `ReviewRunProgress`), with `specs/Agent-Notification-Channel.md`
  § "What a run's terminal state is derived from, and what the report states" amended
  to say so.
- **A run whose resources were not released says so in the report.** The disposition
  (`released` / `kept` / `held`) is a field of the stored report, is rendered in the
  verdict line when it is not `released`, is printed by `ah session show` as a
  `Resources:` line, and changes the next action from `next: nothing` to one that
  names what is still allocated. That is the § "Expected" ask of this file, and the
  spec amendment above carries the reasoning.

What survives is the **same defect at a site M7 does not reach**, plus one
unestablished detail of the original observation. Both are measured below.

## Observed — the surviving defect

`ah review`'s private recording daemon is shut down **after** the run has published
its `session.finished`, written its finished report and marked its session terminal.
The shutdown is not one of the run's phases, it takes real time, and it can fail.

Measured on a scripted single-reviewer run at `2424814000` (the
`fake-claude-reviewer` shim behind `AH_CLAUDE_BINARY`, so the timings are the
substrate's and not an agent's), sampling the stored report every 10ms:

```text
  running   phase=reviewers              first=+2919ms  last=+16647ms  (158 samples)
  running   phase=merge                        +16725ms               (1 sample)
  running   phase=disposition            first=+16810ms last=+16885ms  (2 samples)
  finished  outcome=failed released      first=+16950ms last=+26986ms  (122 samples)
                                                        # the process exits at +26986ms
```

The report, the published event and the `sessions` row are all terminal for the last
**ten seconds of a twenty-seven-second run**. The code that runs in that window is
`ReviewRecordingDaemonGuard::cleanup()`, called from `ReviewInvocation::run` after
`run_prepared_reviewers` has returned — and `finish_review_invocation` folds its
failure into the process's exit status:

```rust
(Ok(()), Err(cleanup_error)) => Err(cleanup_error)
    .context("review completed but private recording-daemon cleanup failed"),
```

So a run whose recording-daemon cleanup fails exits non-zero having already published
`succeeded`, which is this file's original title restated at a different site.

**Also unestablished, as in the original report.** When a run's resources are _held_,
the report now says `resources held` but does not say **which child's**. The run logs
it (`tracing::warn!` over `fan_out.children_not_released()`) and nothing a reader
fetches carries it, so "the `stopping` row does not say, which is itself part of the
gap" still holds one level in.

## Expected

`specs/Agent-Notification-Channel.md` § "What a run's terminal state is derived from,
and what the report states" now states the rule this violates in so many words: "A
run is not finished while any phase of it is pending, and it may not publish
`session.finished`, write a finished report, or mark its session terminal until every
one has." The recording daemon is a resource the run allocated and the run's own
process is what releases it, so its shutdown is such a phase.

`specs/Task-Resource-Management.md` § "Summary" is the same ground the closed half
stood on: anything unresolved is surfaced to a human, and a recording daemon that
would not shut down is unresolved.

## Evidence

- The sampled transcript above, from a hand-driven run of the same shape the M7
  cells use, polled every 10ms. The same sequence is collected at 25ms by
  `tests/e2e-tests/review-harness/src/review_run.rs::run_scripted_review`, whose
  `report_samples` field every M7 cell carries and prints on failure; no cell
  asserts on the ten-second window, because closing it is what this issue asks for.
  Reproduce with:

  ```sh
  ah review codebase --agent claude --reviewers security --jobs 1 \
    --working-copy worktree --no-sandbox --no-detach --path src \
    --output-dir <run-dir>
  # with AH_CLAUDE_BINARY pointing at `fake-claude-reviewer` and
  # FAKE_CLAUDE_BEHAVIOR=missing-commit, polling
  # <AH_HOME>/session-reports/<run-id>.json while it runs.
  ```

- `finish_review_invocation` quoted above, in `crates/ah-cli/src/review.rs`.
- The held-children gap is read off the source: `ReportProgress::disposition` is a
  single word and `fan_out.children_not_released()` reaches only the log.

## Suggested direction (optional)

The hard part is not the predicate, it is **where the settlement lives**. The report,
the event and the session row are written at the end of `run_prepared_reviewers`,
which is where the fan-out's data is; the recording-daemon guard is owned by
`ReviewInvocation::run`, one level up, because the reviewers need the daemon alive
while they work. Two options, with their costs:

1. **Move the settlement up into `run`.** Honest and complete — every phase the
   process owns would be inside the ledger — but it means threading the fan-out's
   verdicts, workspaces and loop resolution out of `run_prepared_reviewers`, and
   that function's tail currently holds M2's and M3's ordering invariants. A
   refactor of the control flow those invariants are expressed in.
2. **Shut the daemon down inside the phase, before the settlement.** The reviewers
   have finished by then, so nothing needs it; the guard would have to be handed to
   `run_prepared_reviewers` or its cleanup invoked through a seam. Smaller, and it
   changes the lifetime of a resource other paths (an in-place run, a setup failure)
   also depend on.

Not proposed: publishing twice. `session.finished` is coalesced by `correlation_id`
and M6 added retraction, so a correction is expressible — but a parent that already
acted on `succeeded` has acted, and the channel's own rule is one line per unit of
work.

## Related

- `specs/Agent-Notification-Channel.md` § "What a run's terminal state is derived from, and what the report states" — the rule this violates, added by the fix for the closed half
- `specs/Task-Resource-Management.md` § "Summary" — "anything unresolved is surfaced to a human"
- `issues/2026-09-29-a-workspace-with-time-travel-snapshots-can-never-be-released.md` — teardown missing from the outcome, from the other end
- `issues/2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live.md` — the vocabulary that made `stopping` expressible as an outcome
