# `ah review` never collects reviewer branches from an isolated workspace, so cow-overlay fixes are destroyed instead of merged

|             |                                                                           |
| ----------- | ------------------------------------------------------------------------- |
| Status      | open                                                                      |
| Recorded    | 2026-09-28                                                                |
| Observed in | agent-harbor @ f4c7b86a55                                                 |
| Area        | `crates/ah-cli/src/review.rs`; compare `ah-lib/loops/review-isolation.ts` |

## Observed

A two-reviewer security review with `--working-copy cow-overlay --fs-snapshots zfs`
finished with both reviewers reporting `pass`, and one of them had committed a real
security fix. The fix was destroyed.

Measured while the run was live:

```
security-secrets: commits_on_branch=1  in_clone=True  in_caller=False
clone  git dir: /tmp/ah-zfs-clones/<clone>/agent-harbor/.git
caller git dir: /rpool/AH_test_zfs/test_dataset/agent-harbor/.git
```

The task branch `ah-review-security-secrets-f5082bd8` existed only inside the ZFS
clone, checked out as its `HEAD`. The coordinator then failed:

```
Error: coordinator merge into ah-review/<run-id> failed:
  `git diff --raw 5c7d6087bb ah-review-security-injection-7a7d9073` failed
  fatal: bad revision 'ah-review-security-injection-7a7d9073'
```

After the run: `0` `ah_branch` clones, `0` `ah_snapshot` snapshots, and
`git branch --list 'ah-review*'` empty in the caller. The commit was unrecoverable; it
survives only because it was extracted by hand with `git format-patch` from the clone
before teardown, and is now landed as `e6108d5a51`.

Two things made the loss quiet rather than loud:

- The JSON verdict **did** come back, because `archive_review_reports` copies it out by
  path before teardown. So the run produced a description of a fix without the fix.
- `session.finished` reported `"succeeded: 2 reviewers, 2 passed, 0 failed"`, because the
  outcome is rolled up from reviewer verdicts and never consults the merge.

## Expected

`specs/Code-Review-Agents/Code-Review-Agents-Overview.md` § "Supervisor Policy" states
what must happen to a reviewer's fix:

> - **Fixed Issues**: Automatically merged if verification tests pass.

The reviewer fixed an issue, its verification tests passed, and its verdict was
`pass`. The fix was not merged. That is the specified behaviour not happening.

The project already has the step that makes it happen, and it is the strongest
evidence of intent: `ah-lib/loops/review-isolation.ts` → `collectReviewerBranches`
fetches each reviewer's work out of its workspace into the caller's repository before
merging:

```ts
git(round.workspace, [
  'fetch',
  '--no-tags',
  '--force',
  workspace.execPath,
  `HEAD:refs/heads/${workspace.taskBranch}`,
]);
```

Its own documentation shows the author understood precisely this hazard:

> A reviewer that committed nothing fetches its own base commit, so its branch exists
> and merges as a no-op. That is better than omitting the entry: a manifest that lists
> only the reviewers who happened to commit makes "no fixes" and "the fetch failed" the
> same observation.

So this is not an unsolved design question. It is a solved one that **one of two
reviewer-driving paths performs**, and the asymmetry has a structural cause worth
stating, because it decides what the fix is.

`milestones/ah-workflow-commands.milestones.org` records that M8–M11 "moved their loop
bodies out of Rust into overridable ah-lib TypeScript", and names the commands in
scope: `ah research`, `ah spec`, `ah plan`, `ah implement`. **`ah review` was not in
that scope.** Its loop body is still `crates/ah-cli/src/review.rs`; its use of `ah-lib`
is asset resolution only — `ah_lib_for_repo`, `ah-lib-overlay/review-agents/fragments/`
— for reviewer prompts. Its only `git fetch` calls concern submodules.

Meanwhile the migrated side reaches reviewers through
`ah-lib/loops/milestone-execution.ts`, which calls `collectReviewerBranches`. So
`ah implement` collects reviewer work and `ah review` does not, for the same reviewers
over the same isolated workspaces.

`specs/Long-Horizon-Task-Execution.md` treats this shape as one that must exist in the
shipped loop set: the examples "must span the intended space (single-shot,
curated-backlog, **review-fan-out**, research-first)". The review-fan-out loop exists
and is correct. The Rust command reimplements the same shape without the step that
makes it safe on a separate object store.

**The exclusion has no principled basis.** Every argument the specifications give for
moving the other commands' loop bodies into `ah-lib` applies to `ah review` unchanged:

- _Overridability._ The others' loops are "overridable ah-lib TypeScript". `ah review`
  already honours `--ah-lib` and `.ah/ah-lib-overlay` — but only for reviewer prompts
  and fragments, so a project can change what reviewers are told and not how the
  fan-out behaves.
- _No drift from the SDK surface._ `specs/Long-Horizon-Task-Execution.md`: "`ah-lib`'s
  loops **are** SDK consumers, so they cannot drift from the surface they demonstrate".
  A Rust loop body has no such constraint, and this issue is drift: the Rust path lost
  a step the TypeScript path has.
- _They are the loops the matrix tests._ The same section stresses they are "the
  shipped loops the loop-mode matrix tests, not documentation samples".
  `ah-workflow-commands.milestones.org` records that the loop-mode matrix "reviews IN
  PLACE — the scenario names no `--working-copy`", so the Rust command's isolated path
  is tested by neither the matrix nor
  `ah-lib/tests/milestone-review-isolation.test.ts`, which covers the TypeScript loop.
  That is why a missing fetch could ship unnoticed.
- _The example set is the design._ "a shape absent from `ah-lib/loops/` is a shape the
  authored loop will almost never have" — and review-fan-out is deliberately in the
  set. Keeping a second, divergent implementation of a shape that is already an
  example inverts the argument the example set rests on.

**This is planned nowhere.** The only `ah-lib` work scheduled for `ah review` is
prompt/fragment loading (`milestones/AH-Lib-and-Packaging.milestones.org`: "ah review
loads reviewer prompts from ah-lib, not hardcoded paths"; "includes project review
fragments from `.ah/ah-lib-overlay`"). Moving its loop body has no milestone, which is
why this is filed rather than linked.

In `worktree` mode the omission is invisible, because a `git worktree` shares the
parent's object store and the branch is simply already present. Cow-overlay presents
the same interface over a separate object store, so the same code silently stops
working.

**Where the specification is incomplete.** The overview is `status: Draft` and
describes reviewers as producing verdicts and fixes without saying anything about
_where a reviewer's commits live_ or what must happen for them to reach the caller. The
requirement exists only as behaviour in a TypeScript helper and as a comment inside it.
Nothing states that an isolated workspace may be a distinct git object store, that
collecting branches is a mandatory step before merging, or that a run must not report
success when collection or merging failed. **Proposed**: the overview states that a
reviewer's fixes are collected from its workspace into the caller's repository before
the supervisor policy is applied, and that a run whose collection or merge failed is
not a successful run.

## Evidence

```sh
# While the run was live, from the plan's own workspace/taskBranch entries:
git -C "$workspace" rev-parse --verify --quiet "$taskBranch"   # present
git -C "$caller"    rev-parse --verify --quiet "$taskBranch"   # absent
git -C "$workspace" rev-list --count 5c7d6087b.."$taskBranch"  # 1

# After the run:
zfs list -H -o name -t all | grep -cE 'ah_branch|ah_snapshot'   # 0
git -C "$caller" branch --list 'ah-review*'                     # empty
```

`review.rs` forces `keep_workspaces` when a merge fails, commented "The unmerged
reviewer commits would otherwise be unrecoverable" — so the hazard is known and
guarded. The guard did not hold: it preserves git worktrees, and the ZFS clones were
destroyed anyway. Whether that is a second defect or the same one depends on which fix
is chosen, so it is recorded here rather than filed separately.

Not established: whether btrfs and AgentHarborFS cow-overlay workspaces share the
separate-object-store property. They plausibly do, since the mechanism is a filesystem
clone rather than a git worktree, but I only exercised ZFS.

## Suggested direction (optional)

The narrow fix is to port `collectReviewerBranches` into the Rust path and call it
before the coordinator merge, keeping its "fetch even when nothing was committed"
behaviour so that "no fixes" and "the fetch failed" stay distinguishable.

The structural fix is to finish the migration M8–M11 began: `ah review`'s loop body is
the last reviewer-driving path still implemented in Rust, and the review-fan-out loop it
duplicates already exists in `ah-lib/loops/`. Moving it there makes the collection step
inherited rather than copied, and removes the class of divergence this issue is an
instance of — two implementations of one shape, one of them missing a step.

Porting the single function is worth doing regardless, because it stops the data loss
today; but it leaves the duplication that produced the loss in place.

Independently of the fix, the run should not have reported success. Rolling the merge
outcome into the run's terminal state would have turned a silent loss into a visible
failure even with the collection step missing.

## Related

- `specs/Code-Review-Agents/Code-Review-Agents-Overview.md` § "Supervisor Policy"
- `ah-lib/loops/review-isolation.ts` — `collectReviewerBranches`, the reference implementation
- `milestones/ah-workflow-commands.milestones.org` — records that the loop-mode matrix "reviews IN PLACE", so the branch path is exercised only through the TypeScript driver
- `issues/2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay.md` — why cow-overlay is hard to reach at all
