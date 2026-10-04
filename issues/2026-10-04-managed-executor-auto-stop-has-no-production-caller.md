# Managed-executor auto-stop has no production caller

|             |                                                                                         |
| ----------- | --------------------------------------------------------------------------------------- |
| Status      | open                                                                                    |
| Recorded    | 2026-10-04                                                                              |
| Observed in | platform @ dcebd9a (agent-harbor @ 6266dc665)                                           |
| Area        | platform managed-executor orchestrator (`executor_orchestrator.rs`) and its hosted boot |

## Observed

`run_auto_stop` (`platform/crates/ah-platform-api/src/executor_orchestrator.rs`)
stops every running managed executor that has had no open task for
`AUTO_STOP_IDLE_SECS` (30 minutes), through the maintenance scan and per-org
signed writes that Hosted-Tenant-Isolation Batch 10 gave it. Nothing in
production calls it:

```text
$ grep -rn "run_auto_stop" --include=*.rs . | grep -v target
platform/crates/ah-platform-api/src/executor_orchestrator.rs:  pub async fn run_auto_stop(
platform/crates/ah-platform-api/tests/m10_executor_pg.rs:      (four test calls)
```

`boot_prepared_hosted_serving_cell` (`hosted_boot.rs`) spawns three sweepers:
organization deletion, executor accrual and the meter-event drain. There is
no auto-stop sweeper, so an idle managed executor runs, and accrues billable
time, until its organization stops or terminates it.

## Expected

`platform/specs/Platform-Commercial.md`, §"Managed Executor Pricing (usage-based, all tiers except Free)":
"**Auto-stop on idle.** Executors with no active task for 30 minutes are
automatically stopped and billing pauses. The auto-stop can be disabled
per-executor."

## Evidence

The grep above, run on the observed revisions. No per-executor opt-out exists
either: `run_auto_stop` selects every `running` executor.

## Suggested direction

Spawn a cell-owned auto-stop sweeper beside the accrual sweeper (same
maintenance scan, same per-org signed writes, same cancel-on-pool-close
shutdown), and add the per-executor opt-out the spec names. The sweep's
principals are already the reviewed ones; the remaining question is the
cadence and how the opt-out is stored.

## Related

`milestones/Hosted-Tenant-Isolation.milestones.org` M3 (which converged the
sweep's principals) and M9. The Batch 10 review recorded this as open.
