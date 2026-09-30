# REST follow-up delivery cannot resume a session with the Git snapshot provider

|             |                                                         |
| ----------- | ------------------------------------------------------- |
| Status      | open                                                    |
| Recorded    | 2026-09-30                                              |
| Observed in | agent-harbor `e1d9886b80e860a8ac30828775dce1ac7051554e` |
| Area        | REST session delivery, resume machinery, session forker |

## Observed

A locally built `ah server start --no-access-point-loop --no-acp` successfully
creates a native Claude task through `POST /api/v1/tasks`. The first prompt
produces its requested response and completes. The workspace is a local Git
checkout, with `repo.mode=none`, `working_copy_mode=in_place`, and networking enabled.

A subsequent `POST /api/v1/sessions/<id>/prompt` returns HTTP 200 with
`accepted=false`, `deliveryState=uncertain`, and `stopReason=delivery_uncertain`.
The durable delivery operation records:

```text
transport error: session fork failed; durable workspace retained for exact retry:
Snapshot provider error: Provider error: Git branching only supports Worktree mode
```

Later inputs are blocked behind that uncertain ordered input. Reproduced with
the CLI built from the revision above; the only working change was additional
Just build/output-discovery targets, with no Rust modifications.

## Expected

[Session Lifecycle](../specs/Session-Lifecycle.md), the `Dormant` state and unified
delivery contract, requires delivery to materialize a live agent from durable
state when no process is running. A local Git workspace must either resume
successfully or report an unsupported configuration before admitting delivery.

## Reproduction

1. Start the local REST service in its pinned development environment.
2. Create a native Claude task in a Git checkout using `repo.mode=none`,
   `working_copy_mode=in_place`, and a short text prompt.
3. Wait for the first response and terminal status.
4. POST a second text prompt to the session's `/prompt` route.
5. Inspect `accepted`, `deliveryState`, and the operation's `last_error` in
   `session_delivery_operations`.

## Investigation

`SessionForker::fork_session_with_messages` always asks for `CowOverlay`.
`GitSnapshotProvider::branch_from_snapshot` supports only `Worktree`.
In addition, `starting_snapshot_ref` synthesizes an AgentHarborFs reference
with empty metadata rather than a Git snapshot with `shadow_repo` metadata.
Changing the requested mode alone therefore cannot complete the repair.

Open issues and deleted issue history were searched for Git resume, dormant
sessions, and CowOverlay after fetching `origin/agents`; no existing record
was found. Consumers must check `accepted` even on a successful HTTP response.
