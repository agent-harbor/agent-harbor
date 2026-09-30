# `immediate_auto_approval_claim_prevents_concurrent_duplicate_delivery` times out under load

|             |                                                                     |
| ----------- | ------------------------------------------------------------------- |
| Status      | open                                                                |
| Recorded    | 2026-09-30                                                          |
| Observed in | agent-harbor @ e3726eb6a                                            |
| Area        | Session sharing, moderated driving (Session-Lifecycle verification) |

## Observed

`immediate_auto_approval_claim_prevents_concurrent_duplicate_delivery`
(`crates/ah-rest-server/tests/session_sharing_moderated_m9.rs`) is recorded as
passing in `milestones/Session-Lifecycle.milestones.org`. It times out
intermittently when it runs alongside other suites, as in the full sharing
selection or other test binaries running at once. Run alone, it passes.

## Expected

Not specified. Proposed: the test proves an exclusive auto-approval claim within
a deadline that holds on a loaded host (the 5 s bound on `first_started` is the
likely culprit).

## Evidence

1. Run the sharing selection used in the RLS batch reviews concurrently with
   another heavy nextest binary, for example
   `cargo nextest run -p ah-rest-server --profile single --test session_sharing_moderated_m9 --test session_sharing_grants_m6 …`.
2. Repeat. Some runs time out in this test.

The test waits on an explicit signal, `controller.first_started.notified()`,
bounded by a 5-second `tokio::time::timeout` that panics with
`automatic delivery did not reach the structured transport`. Which of that
panic or the nextest slow-timeout the observed failures were was not recorded,
and the failure rate has not been measured.

## Related

Seen during the Batch 11b review, which found no connection to that batch's
change: the test touches neither command claiming nor the executor inventory.
Tracked in Hosted-Tenant-Isolation.milestones.org M9. The only other mention is
the passing verification entry in Session-Lifecycle.milestones.org.
