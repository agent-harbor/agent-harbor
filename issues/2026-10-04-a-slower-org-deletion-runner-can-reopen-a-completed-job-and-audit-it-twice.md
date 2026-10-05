# A slower org-deletion runner can reopen a completed job and audit it twice

|             |                                                                                             |
| ----------- | ------------------------------------------------------------------------------------------- |
| Status      | open                                                                                        |
| Recorded    | 2026-10-04                                                                                  |
| Observed in | platform @ ce82275 (agent-harbor @ 792599faf)                                               |
| Area        | platform organization-deletion saga (`platform/crates/ah-platform-api/src/org_deletion.rs`) |

## Observed

`concurrent_runners_complete_and_audit_a_deletion_once_pg`
(`platform/crates/ah-platform-api/tests/m13_org_settings_pg.rs`) is flaky on
the unmodified tree: in 16 isolated runs on `ce82275` it failed 3 times, every
time with

```text
assertion `left == right` failed: the completion of org …'s deletion is audited once
  left: 2
 right: 1
```

`finish` completes a job with a conditional `UPDATE … WHERE state <>
'completed'` and audits only when that update matched, so two runners racing
on the last step cannot both audit. But `set_state` advances the job with an
unconditional `UPDATE org_deletion_jobs SET state = $1 … WHERE id = $3 AND
org_id = $4`. A runner that read the job before another runner completed it
can still execute an earlier step's `set_state` afterwards, moving a
`completed` job back to `purging`; its own `finish` then matches again and
writes a second `org_delete_completed` entry.

## Expected

`platform/specs/Platform-Commercial.md`, "Organization deletion is a saga":
the completion is recorded once, whichever runner finishes it; the saga only
moves forward.

## Evidence

Interleaved A/B on the same machine (Hosted-Tenant-Isolation Batch 9 review):
`ce82275` 3 failures in 16 runs, Batch 9 3 in 16; Batch 9 does not touch the
saga. Each run was one fresh ephemeral cluster, from the product root:

```sh
AH_TEST_MIN_FREE_DISK_GB=2 bash scripts/run-test-suite.sh \
  bash scripts/with-ephemeral-postgres.sh -- bash -c \
  "cargo nextest run --manifest-path platform/Cargo.toml \
     --config-file .config/nextest-platform.toml --profile platform-single \
     -p ah-platform-api --test m13_org_settings_pg --no-fail-fast \
     -E 'test(=concurrent_runners_complete_and_audit_a_deletion_once_pg)'"
```

Every failure is the assertion quoted above (two `org_delete_completed`
entries); no run failed any other way.

## Suggested direction

Make every state transition forward-only and conditional (`WHERE state =
$expected`, or at least `state <> 'completed'`), and treat a transition that
matches no row as "another runner moved the job; re-read and resume".

## Related

`milestones/Hosted-Tenant-Isolation.milestones.org` M4 (Batch 13), which added
the test.
