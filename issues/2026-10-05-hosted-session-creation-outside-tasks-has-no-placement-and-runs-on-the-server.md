# Hosted session creation outside `POST /tasks` has no placement and runs on the server

|             |                                                           |
| ----------- | --------------------------------------------------------- |
| Status      | open                                                      |
| Recorded    | 2026-10-05                                                |
| Observed in | agent-harbor @ 72f9e357d with Batch R1 applied            |
| Area        | ah-rest-server session creation, hosted multi-tenant mode |

## Observed

In a hosted multi-tenant deployment with the BYO gate on
(`DeploymentMode::MultiTenant`, `platform.enabled`,
`platform.byo_executor_enabled`), `create_task`
(`crates/ah-rest-server/src/handlers/tasks.rs`) places every native session on
a BYO executor and says so: "There is deliberately no local/managed-capacity
fallback when the BYO gate is enabled."

Two other handlers create `queued` sessions with no such placement:

- `create_session` (`POST /api/v1/sessions`,
  `crates/ah-rest-server/src/handlers/sessions.rs`). In multi-tenant mode it
  rejects only a tenant-supplied ACP launch command
  (`validate_create_session_acp_launch_command`).
- `create_sub_session` (`crates/ah-rest-server/src/handlers/sdk.rs`).

A `queued` session without a hosted-executor placement is exactly what the
server's local executor claims (`TaskExecutor::claimable_queued_sessions`,
`crates/ah-rest-server/src/executor.rs`). Measured for `POST /api/v1/sessions`:
the hosted server's local executor claims the session and launches the
tenant's agent process on the hosted server itself. The session moved
`queued → provisioning → running → failed` within about four seconds, and its
events record the local launch:

```text
create session status=200 OK body={"session_id":"f1f5db70-…","status":"queued",…}
session f1f5db70-… statuses=["queued", "provisioning", "running", "failed"]
{"type":"log","level":"error","message":"Agent process failed: agent process exited unsuccessfully: exit code: 1 (exit code 1)",…}
{"type":"log","level":"error","message":"Agent process output:\nstderr tail (last 8192 bytes):\nError: prepare isolated native session-file watcher\n\nCaused by:\n    canonicalize native-session workspace /tmp/workspace: The system cannot find the file specified. (os error 2)",…}
```

The run failed only because the default workspace path did not exist on the
test host. That is the same class of defect as the O18 race that Batch R1
fixed for BYO sessions, but with no placement at all, so the R1 fix (which
skips sessions placed on a hosted executor) does not cover it.

The SDK sub-session path (`create_sub_session`) was not measured. It is
inferred from the code to behave the same way.

## Expected

Not specified. Proposed: in a hosted deployment no session-creating path
falls back to local execution. Each path either places the session on a
hosted executor (as `create_task` does) or refuses, and the local executor
claims nothing there.

## Evidence

Measured during the Batch R1 review with a scratch test (not committed). It
mirrors `real_hosted_byo_task_command_roundtrip_uses_restricted_roles`
(`crates/ah-rest-server/tests/hosted_boot_pg.rs`):

1. Use the same real-hosted `ServerConfig`: restricted request, worker and
   maintenance logins, and `byo_executor_enabled: true`.
2. Create a user, org and team, then `POST /api/v1/sessions` with that org's
   bearer, `X-AH-Tenant` and `X-AH-Team`, and the body
   `{"prompt": "...", "agent": {"agent": {"software": "Codex", "version": "latest"}, "model": "m", "count": 1, "settings": {}}}`.
3. Poll `SELECT status FROM public.sessions WHERE id = $1` every 50 ms for
   8 seconds.

Run it on `scripts/with-ephemeral-postgres.sh` (PostgreSQL 16.14) with
`cargo nextest run -p ah-rest-server --profile single --test hosted_boot_pg`.
The status left `queued` on the first run.

## Related

Batch R1 (Hosted-Tenant-Isolation M9, the O18 race), which found this while
fixing the BYO case. `milestones/Org-Team.milestones.org` records the O18
hosted-BYO failure boundary.
