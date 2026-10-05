# The accrual sweep test times its second sweep from the wrong instant

|             |                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                              |
| Recorded    | 2026-10-05                                                                                        |
| Observed in | platform @ ce82275 (agent-harbor @ 792599faf)                                                     |
| Area        | `platform/crates/ah-platform-api/tests/m10_executor_pg.rs` (`test_accrual_sweep_is_exactly_once`) |

## Observed

The test fails under machine load with

```text
re-run must not re-accrue the interval already below the watermark: sum grew
5399 -> 5403 (4 s) but only 1s of wall clock elapsed across the second sweep
```

The second sweep legitimately accrues `NOW() - accrued_through_at`: the
seconds since the first sweep wrote its watermark. The test bounds that delta
by `before_second_sweep.elapsed()`, but starts the stopwatch only after three
more statements have run since the first sweep returned (`ledger_sum`, the
watermark check and the pending-outbox count). When those statements are slow,
the real elapsed time exceeds the measured bound and the assertion fires even
though nothing was accrued twice.

## Expected

The test's own comment: the second sweep "accrues at most the whole seconds
that actually elapsed" since the watermark. A bound that starts before the
first sweep returns is still thousands of seconds below a re-accrual of the
closed ~5400 s interval, which is the failure the assertion exists to catch.

## Evidence

Hosted-Tenant-Isolation Batch 9 review, interleaved A/B with each run on a
fresh ephemeral cluster: `ce82275` and Batch 9 both passed 12 of 12 on a quiet
machine. During the implementer's loaded runs Batch 9 failed 2 of 17, and the
one captured failure is the message above, with the test taking 17.8 s
against a usual 0.5 to 2 s. Batch 9 changes nothing the sweep or the test
executes.

## Suggested direction

Take the `Instant` before the first sweep's call, so the bound covers every
second between the watermark write and the second sweep.

## Related

`milestones/Hosted-Tenant-Isolation.milestones.org` M3 (Batch 10), which
converged the sweep's principals.
