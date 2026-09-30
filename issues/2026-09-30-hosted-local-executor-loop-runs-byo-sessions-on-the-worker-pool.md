# The server's local executor loop picks up hosted BYO sessions and fails on the worker pool

|             |                                                     |
| ----------- | --------------------------------------------------- |
| Status      | open                                                |
| Recorded    | 2026-09-30                                          |
| Observed in | agent-harbor @ e3726eb6a (also at the Batch 6 base) |
| Area        | ah-rest-server local executor, hosted BYO placement |

## Observed

`hosted_boot_pg::real_hosted_byo_task_command_roundtrip_uses_restricted_roles`
flakes under load. In the Batch 11b A/B runs it failed about 35% of the time,
both on the base and with the change applied. The log shows
`permission denied for table event_append_log`, and occasionally the test
times out.

The server's local executor loop (`process_queued_tasks`,
`crates/ah-rest-server/src/executor.rs`) lists queued sessions. It can pick up
a hosted BYO session while that session is still `queued`, before placement
hands it to the BYO executor. It then spawns a local agent. In real-hosted
mode the `TaskExecutor` is built on `background_db`
(`build_default_task_executor`, `crates/ah-rest-server/src/dependencies.rs`),
the `AH_WORKER_DATABASE_URL` login `ah_session_delivery_worker`. So the
agent's event-spool calls (`append`, `max_producer_epoch`) run as the delivery
worker, which holds no privilege on `event_append_log`, and the local run
fails. The race is between that failure and the real BYO delivery the test
waits for.

## Expected

Not specified. Proposed: in real-hosted mode the local executor loop never
claims a session placed for a BYO or managed executor. Only sessions that are
explicitly local are processed, and any durable write it does make runs as a
principal granted to write it.

## Evidence

1. `scripts/with-ephemeral-postgres.sh` with PostgreSQL 16.
2. Run the test alone in a loop, for example 20 iterations:
   `cargo nextest run -p ah-rest-server --profile single --test hosted_boot_pg -E 'test(=real_hosted_byo_task_command_roundtrip_uses_restricted_roles)'`.
   Run it under parallel load (other nextest binaries running) to raise the
   rate.
3. Failing iterations log `permission denied for table event_append_log` from
   the local agent's append.

## Related

First seen in the Batch 6 review, and reproduced on that batch's base. This is
the "O18" race named in the program notes. It is pre-existing and independent
of the RLS batches, which only made the unsigned write fail loudly. Tracked in
Hosted-Tenant-Isolation.milestones.org M9. `milestones/Org-Team.milestones.org`
has an O18 regression item for the hosted-BYO failure boundary, but it does not
record this race.
