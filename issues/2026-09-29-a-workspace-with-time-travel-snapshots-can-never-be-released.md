# A review workspace that took time-travel snapshots can never be released, and every recovery path fails silently

|             |                                                                                    |
| ----------- | ---------------------------------------------------------------------------------- |
| Status      | open                                                                               |
| Recorded    | 2026-09-29                                                                         |
| Observed in | agent-harbor @ 0ed84e0b36                                                          |
| Area        | `crates/ah-fs-snapshots` ZFS teardown; `ah branch delete`; `ah review` run outcome |

## Observed

A two-reviewer ZFS cow-overlay review finished with both reviewers passing. Teardown
then failed for **both** workspaces:

```
Error: security-injection workspace cleanup failed: Cleanup failed for token
  zfs:cow-v2:86:…@ah_snapshot_branch-7631c79b…
  Snapshot cleanup failed: failed to delete ZFS target
  rpool/AH_test_zfs/test_dataset-ah_branch_branch-7631c79b-…:
  Daemon error: cannot destroy '…-ah_branch_branch-7631c79b-…':
  filesystem has children
```

The children are the session's own **retained time-travel snapshots**, taken inside
the workspace while the reviewer worked:

```sh
$ zfs list -H -o name -t snapshot -r <clone> | wc -l
68      # security-injection
52      # security-secrets
```

They are named `@ah_snapshot_retained-snapshot-ah_<pid>_<ts>_0` — one per agent
action.

**The snapshots themselves cost almost nothing**, measured on the stranded clones
afterwards: 120 snapshots hold **4.6 MiB** of unique data (means of 52.6 KiB and
21.5 KiB per clone) against a 288 MiB working tree, and the two clones hold 33.7 MiB
unique between them where full copies would have been ~576 MiB. So this is not a
capacity problem and the snapshot count is not the defect — CoW is behaving. The
defect is purely that teardown cannot destroy a dataset while they exist. `zfs destroy` on a dataset holding snapshots fails unless the snapshots go
first, so any session that used time travel strands its clone.

Every route out of that state also fails:

- **The run reported success.** `session.finished` published
  `"review 0c08ea9c-… succeeded: 2 reviewers, 2 passed, 0 failed after 59m55s"`
  while both cleanups had failed. Workspace cleanup is not folded into the run's
  outcome (collection, merge and post-completion are).
- **`ah branch delete <branch-id>` exits 1 without reaching the local ledger.**
  _(Correction: an earlier revision of this issue said it printed nothing on either
  stream. That was a measurement error on my part — I filtered stdout and did not read
  stderr. It does print `Error: REST command requires --api-base-url, --remote-server,
AH_API_BASE_URL, AH_REMOTE_SERVER, AH_REST_BASE_URL, or configured remote-server`.
  The defect was real but different: `list`, `show` and `delete` routed
  unconditionally to REST and never consulted the local ledger. Fixed separately.)_
- **`ah gc zfs-snapshots --min-age-hours 0` declines**, correctly:
  `protected: active AH lease has not expired`. That is the right fail-safe, but it
  means nothing reclaims the clone while the lease stands.
- **`ah branch list` did not show the stranded clones**, while `ah branch resources`
  listed every one of them. Root cause: the three read/delete verbs routed
  unconditionally to REST. Now fixed — `list` reports each stranded clone _and_ its
  `terminating` state, so a failed teardown is visible in the listing:
  `[zfs] terminating rpool/AH_test_zfs/test_dataset-ah_branch_branch-7631c79b-…`.
  Note also that `--fs-snapshots` is not a `list` flag, so the invocation recorded
  here was additionally a clap error.
- An unprivileged operator cannot finish the job by hand: `zfs destroy -r <clone>`
  gives `cannot destroy snapshots: permission denied`, because the clone and its
  snapshots belong to the privileged daemon.

Net effect: two clones and two source snapshots persisted with no supported way to
remove them.

## Expected

`specs/Task-Resource-Management.md` § "Summary" states the guarantee this breaks, in
terms that name both halves of what happened:

> This document defines the **abstract, substrate-independent model** that
> guarantees AH does not leak resources and **does not silently strand a user's
> branch**: every resource AH creates is either **durably tracked** or
> **re-discoverable from the substrate itself**, **deletion is retried until it
> succeeds**, and anything unresolved is **surfaced to a human**.

Three of those four clauses fail here. Deletion is not retried until it succeeds — it
fails once and the run moves on. Nothing is surfaced to a human: the notification says
`succeeded`. And the branch is silently stranded, which is the failure mode the
sentence singles out.

§ 6 "Branch lifetime and user-facing management" is also explicit that GC surfaces
**"destroy children before parents"**. The ZFS teardown path does not: it attempts the
clone directly while its snapshots still exist. The rule is stated for the GC
surfaces; the run's own teardown needs it too, and that is the gap.

**Where the specification is incomplete.** The model says deletion is retried until it
succeeds but does not say _by whom_ when the failing actor is a run that is about to
exit. The reconciler owns retries for abandoned resources, yet this resource is not
abandoned — it has a live lease and a recorded intent, so the reaper correctly leaves
it alone, and the only actor that knew the deletion failed has gone. **Proposed**: a
teardown failure marks the intent so the reconciler adopts the retry, and the run's
terminal state reports it; a resource whose deletion failed is neither healthy nor
abandoned, and nothing currently represents that state.

## Evidence

```sh
# the snapshots that block the destroy
zfs list -H -o name -t snapshot -r rpool/AH_test_zfs/test_dataset-ah_branch_branch-7631c79b-… | wc -l   # 68

# the documented recovery path, silent
ah branch delete branch-7631c79b-5ad3-4453-8652-304874f49ee9 >out 2>err; echo $?   # 1, both files empty

# gc, correctly protective
ah gc zfs-snapshots --min-age-hours 0 | grep 7631c79b
#   protected: active AH lease has not expired

# and by hand
zfs destroy -r rpool/AH_test_zfs/test_dataset-ah_branch_branch-7631c79b-…
#   cannot destroy snapshots: permission denied
```

The retained snapshots also correct a related assumption: AHR recordings report
`Snapshots: 0` for every session, and it is tempting to read that as "snapshots are
never taken". They are — 120 of them in this run. What is missing is the correlation
between them and the recording, not the capture.

Not established: whether btrfs and AgentHarborFS teardown have the same ordering
problem. The mechanism (destroy a workspace that has its own snapshots) is not
ZFS-specific, but I only exercised ZFS.

## Suggested direction (optional)

Teardown should destroy the workspace's own snapshots before the workspace, which is
the ordering § 6 already requires of the GC surfaces — the provider's `destroy` is
the natural place, so every caller inherits it.

The silent `ah branch delete` is worth fixing independently and is probably cheap; a
recovery command that exits non-zero without a word is worse than one that fails
loudly, because it reads as a no-op.

Folding cleanup into the run's outcome is the same one-line-shaped change already
made for collection and merge, and would have surfaced this on the first run rather
than on inspection.

## Related

- `specs/Task-Resource-Management.md` § "Summary", § 6 "Branch lifetime and user-facing management"
- `issues/2026-09-28-session-finished-reports-success-when-the-coordinator-merge-failed.md` — the same outcome-reporting gap, one step further in
