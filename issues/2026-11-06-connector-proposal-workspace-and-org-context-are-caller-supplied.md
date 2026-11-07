# The workspace and org context of a connector proposal are chosen by the caller

|             |                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------- |
| Status      | open: needs a human decision                                                                      |
| Recorded    | 2026-11-06                                                                                        |
| Observed in | agent-harbor @ templates-saas working tree (Department-SaaS-Connectors M3, uncommitted at filing) |
| Area        | `POST /api/v1/proposals` in `crates/ah-rest-server/src/handlers/proposals.rs`                     |

## Observed

`POST /api/v1/proposals` is called by the connector gateway running in the
agent's sandbox, unauthenticated, and takes `workspace_path` from the request
body (any existing absolute directory). That path decides (a) where the Markdown
artifact is written (`<workspace>/<artifact_dir>/prop_<ULID>.md`, confined to
that directory by a held handle, never overwriting), (b) which merged `[org]`
configuration routes the proposal, and (c) which org context later authorizes a
signed-in approver (the ledger record keeps the path). The `session_id` is
caller-supplied and not checked either.

## Expected

Not specified. Proposed: the server derives the workspace from the session it
already knows (`session_id`), or accepts only workspaces it has registered, so
that a requester cannot choose a laxer org context or write an artifact outside
its own workspace. `specs/Department-SaaS-Connectors.md` §"Approval Proposals"
says the artifact goes to the workspace's `artifact_dir` but not who names the
workspace.

## Evidence

`create_proposal` checks only `workspace.is_absolute() && workspace.is_dir()`.
Mitigation already in place: deciding as the local owner needs the approver
credential (review fix of M3), so the agent still cannot approve; the exposure
is routing/authority selection for signed-in approvers and artifact placement.

## Suggested direction

(a) Resolve the workspace from `session_id` through the session store and refuse
a mismatch; (b) restrict to workspaces registered with the daemon; (c) keep as is
for single-user local daemons where the agent already has write access to its own
workspace, and require (a) or (b) when authenticated approvers exist. (a) needs
the gateway to be given a session id on every launch path.

## Related

Department-SaaS-Connectors M3 scope judgments;
`issues/2026-11-06-connector-proposals-are-not-in-the-durable-operation-effect-log.md`.
