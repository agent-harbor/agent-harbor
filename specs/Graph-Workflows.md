# Graph Workflows and `--loop=custom`

<!-- cspell:words fixpoint -->

> **Status:** ◐ Versioned contracts and the shared durable operation API are
> implemented (GW1, `session` operations); script/workflow/integration/wait
> operations, graph authoring, execution, and the WebUI are proposed.

## Overview

The proposed runtime represents `rigid` and `smart` as shipped workflow graphs.
`--loop=custom` asks a Manager to choose, adapt, or author a program using graph
constructors. Its output is a serializable workflow graph executed by Agent
Harbor and rendered in the WebUI. `--loop=program` retains general programmatic
control. All use the same durable operation API, placement, budgets, credentials,
and completion gates. Retain custom and program modes until operational evidence
supports consolidation.

## Goals [status:proposed]

- Let agents author visually understandable workflows containing agent sessions,
  scripts, integrations, branching, waits, and fixpoint loops.
- Share execution primitives with program mode and the existing task DAG scheduler.
- Execute the same versioned definition from CLI, triggers, schedules, or practices.
- Preserve durable progress and external effects across failures and retries.
- Make definition, execution, and publication state inspectable in the WebUI.

## Existing Foundation

| Surface           | Current contract                                                                                                                                                                      |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Workflow commands | `/command` can expand scripts/text; TypeScript routers use `Workflow` to parse flags and emit engine directives.                                                                      |
| `ah exec`         | Resolves a router/script, interprets `@run-script`, `@spawn-script`, and supervisor directives, and supplies task-scoped runtime context.                                             |
| `--loop=program`  | The implementation router prepares SDK packages and ah-lib examples, authors `.ah/program-authoring/task-loop.mjs`, records campaign provenance, then executes through `@run-script`. |
| Task graph        | `putGraph`/`readGraph` persist and schedule session DAGs with typed results, optimistic concurrency, placement, retry policy, and review convergence.                                 |
| Workflow SDK      | `@agent-harbor/workflow-sdk` supplies CLI/template/ledger helpers and shipped examples; it is not a separate scheduler.                                                               |

Code anchors: [program driver](../ah-lib/loops/program/implement.ts),
[authoring workspace](../ah-lib/loops/program/workspace.ts),
[workflow router](../ah-lib/workflows/implement.ts),
[engine](../crates/ah-cli/src/exec_cmd.rs),
[SDK](../js-libs/sdk/src/index.ts), and
[server DAG](../crates/ah-rest-server/src/task_graph.rs).

## Planned Changes

### Loop modes and shipped graphs

| Mode      | Control flow and visualization                                                                                                 |
| --------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `rigid`   | Shipped graph with deterministic transitions, gates, and loop limits.                                                          |
| `smart`   | Shipped graph with explicit Manager decision/heartbeat nodes at the existing decision points.                                  |
| `custom`  | Manager authors a graph the WebUI can render using the SDK and prepared workspace.                                             |
| `program` | Manager authors general orchestration code using the same operation API; unstructured portions appear as opaque program nodes. |
| `agentic` | A live agent drives orchestration; show its session and observed operations without inventing a static control graph.          |

Represent existing rigid/smart phase order, default review strategy, consent,
completion gates, and isolation behavior as versioned shipped graph templates.
A rigid run launches no authoring agent or additional decision agent. Smart
judgment occurs only at its existing decision points. Choice of representation
must not change default behavior or add LLM cost. Expose both high-level graph
and materialized round/instance state in the WebUI.

### Shared operation API

Extend `@agent-harbor/sdk` with durable operations for sessions, scripts, workflow
invocations, integration actions, observations, and waits. `startOperation`,
`readOperation`, `listOperations`, `waitOperation`, `operationEvents`,
`cancelOperation`, and `resumeOperation` are exported by `@agent-harbor/sdk`
and the Python `agent_harbor` wrapper; the server executes the `session` kind
today and refuses the other kinds before recording anything
(`unsupported_operation_kind`). [status:implemented] The script example below
is the GW2 shape:

```typescript
const operation = await sdk.startOperation({
  key: 'verify/round-2',
  kind: 'script',
  asset: 'scripts/verify.mjs',
  input: { revision: cutSha },
  outputSchema: VerificationResult,
});
const result = await sdk.waitOperation(operation.id);
```

- Resolve `key` within the task/run and pinned definition revision. A retry returns
  the same operation; different input under that key is a conflict. The
  operation id is derived from task, `scope.runId`, `scope.definitionRevision`
  and key, and the input digest is SHA-256 over canonical JSON of the
  normalized request minus `contractVersion`. [status:implemented]
- Persist intent, dispatch, attempts, execution ownership, outputs, and external
  receipts. Expose read/wait/cancel/resume with the same task capability checks.
  Intent is recorded exclusively before any effect; each dispatch attempt is
  claimed durably, with a lease, before its session is created, and the
  session carries server-owned `sdk.operation`/`sdk.operationAttempt` labels so
  a dispatch left in doubt by a crash is reconciled by adopting that session
  rather than launching another. A live claim is honoured by every replica;
  a lapsed one is taken over by exactly one. Only the session an operation is
  bound to executes it: a labelled session that lost the race to be recorded
  (its replica's claim lapsed while it was still creating the session, or a
  cancel settled the operation first) is an orphan and is stopped — by the
  losing replica when its own write loses, by every read of the operation on
  any replica whether or not the operation is settled, and by a periodic
  sweep every replica runs (a startup pass, then every
  `operation_orphan_sweep_interval`), so an orphan whose replica stopped right
  after creating it is stopped whichever replicas survive. The sweep is
  background work on every plane: on hosted PostgreSQL it runs as the product
  background login, which reads `task_operations` through one SELECT-only
  policy admitting operations past `pending`, always for the session's own
  organization ([Hosted Tenant Isolation](Hosted-Tenant-Isolation.md)). `blocked`
  (placement) and `deferred` (budget) operations are settled but resumable;
  only `succeeded` carries a result. [status:implemented]
- Share existing session supervision, parentage, resource cleanup, placement,
  role gates, and budgets. Scripts cannot select an executor outside the task's
  envelope or acquire broader credentials.
- Validate input/output schemas at operation boundaries. Failed, skipped,
  deferred, or blocked operations supply no successful result.
- A program may invoke operations imperatively; graph constructors emit operation
  specifications. Both paths reach one admission and execution implementation.
- Keep existing `spawnSession`, `putGraph`, CLI routers, and directive protocols
  compatible. SDK helpers wrap/adopt their existing durable identities rather
  than launching duplicate sessions. Direct arbitrary script control remains
  available; only operations submitted through this API have checkpoint semantics.
  A `session` operation with `adoptSessionId` binds an SDK-spawned session
  (from `spawnSession` or a task-graph node) as its execution; a session bound
  to another operation is `session_not_adoptable`. The binding is recorded in
  the operation's insert, as a column under a unique index, so of two requests
  adopting one session under different keys the database records exactly one.
  `readGraph`/`putGraph` keep their shapes. [status:implemented]

REST operations under `/api/v1/tasks/{taskId}/operations` support create
(`POST`), list (`GET`, `?runId=`/`?status=`), read (`GET /{operationId}`),
wait (`GET /{operationId}/wait?timeoutMs=`, at most 60 s per call, returning
once the operation is settled), events (`GET /{operationId}/events`), and the
explicit lifecycle actions `POST /{operationId}/cancel` and
`POST /{operationId}/resume`. Creation carries the stable operation key and the
`contractVersion` it was written against; a replay returns `200` with
`disposition: "existing"`, conflicting requests return `409`. Creation,
cancel, and resume are gated to `{manager, supervisor}` like `putGraph`; reads
are open to every session of the task. Lifecycle mutations require the
operation's ETag in `If-Match`. Operations are rows of the `task_operations`
relation in the server database ([State Persistence](State-Persistence.md)),
never files in the task workspace, which the task's own agents can write:
creation is a uniqueness-enforced insert on (task, scope, key), every later
change a compare-and-swap on the operation's revision, so the replicas of an
active-active fleet agree on one owner per dispatch attempt. A task holds at
most `limits.operations` operations; the limit is a predicate of the insert,
and on PostgreSQL the inserts of one task serialize on a transaction-scoped
advisory lock, so concurrent creates under READ COMMITTED cannot overshoot it
([Durable Execution State and HA](Durable-Execution-State-and-HA.md)). Hosted
PostgreSQL holds the relation under the forced tenant floor with request
SELECT/INSERT/UPDATE, and the product background login reads settled and
running operations for the orphan sweep and nothing else
([Hosted Tenant Isolation](Hosted-Tenant-Isolation.md)).
[status:implemented]

`GET /sdk` advertises `contracts` — the operation contract versions and
executable kinds, the workflow-graph schema versions, node kinds, and
expression operators, and the registry revision contract versions — and both
SDKs negotiate against it before sending a request. Errors are typed
(`ContractError`: `unsupported_contract_version`, `unsupported_operation_kind`,
`invalid_operation`, `schema_invalid`, `input_schema_violation`,
`output_schema_violation`, `output_missing`, `asset_unavailable`,
`policy_violation`, `role_forbidden`, `operation_key_conflict`,
`operation_not_found`, `precondition_failed`, `invalid_lifecycle_transition`,
`session_not_adoptable`, `placement_unsatisfied`, `budget_exhausted`,
`dispatch_failed`, `execution_failed`, `cancelled`, `operation_limit_exceeded`)
and carry `field`, `supported`, `violations`, `unmet`, `budget`, or the
conflicting digests as data. [status:implemented]

Add a versioned workflow registry with validate/publish/read revisions and
invoke operations; invocation pins a revision, input, and resolved
[Execution Profile](Execution-Profiles.md) before dispatch. The registry
revision wire contract (`WorkflowRevision`: name, revision, definition digest,
definition, separate layout, parent revision, provenance) is defined and
verified against its digest; its routes are GW7. Return typed errors for
schema, asset, placement, policy, and idempotency conflicts. Advertise these
capabilities to both SDKs.

A restarted program reconstructs control flow from durable state and reuses
stable operation keys. Graph execution reconstructs its position from node
instances. Neither an OS process exit nor an LLM assertion proves completion.

### Graph definition and builder

Add typed graph constructors to `@agent-harbor/workflow-sdk`, backed by the
shared SDK. Preserve the existing `Workflow` CLI class. Constructors produce
`WorkflowGraph` data; they do not execute tasks during graph construction.

A versioned definition contains `id`, `schemaVersion`, `inputSchema`,
`outputSchema`, `body`, `assets`, and completion/resource policies. Nodes have
stable `id` and discriminated `kind`; operation nodes carry typed `input`
bindings and output schemas. Control nodes carry named branches/bodies, join
policy, collection/iteration limits, and declared carried state. References name
input, state, or scoped node output; pure expressions use a versioned operator
vocabulary. Asset references include path, digest, interpreter/adapter version,
and required capabilities. Publish generated JSON Schemas and typed constructors
from this one contract; SDK, validator, executor, and WebUI share its node registry.
Separate semantic content from layout coordinates;
layout changes do not change execution identity. The `WorkflowDefinition`
(schema version 1) wire contract — node union, expression vocabulary, assets,
policies, and the separate `WorkflowLayout` — is defined in the contract crate
and mirrored in `@agent-harbor/sdk`; its digest excludes layout.
[status:implemented] JSON is the canonical wire and
stored graph format; a builder program is an authoring source, not a second
runtime authority. Arbitrary closures are not serializable graph expressions.

| Node          | Contract                                                                                                           |
| ------------- | ------------------------------------------------------------------------------------------------------------------ |
| Session       | Invoke an agent role with typed inputs/results. A live agentic supervisor can be one opaque node.                  |
| Script/action | Execute a packaged script or registered integration operation; show its inputs, outputs, and description.          |
| Workflow      | Invoke a pinned reusable graph, program, or existing command/router with typed arguments.                          |
| Condition     | Select one named branch using a pure expression or observation operation returning `true`, `false`, or `unknown`.  |
| Parallel/join | Declare fan-out and explicit all/any/quorum joins; define treatment of failed/skipped inputs.                      |
| For-each      | Instantiate a body for a durable collection with stable item keys and bounded concurrency.                         |
| Wait          | Suspend on a durable deadline, event, operation result, or human response without holding an agent process.        |
| Repeat-until  | Execute a scoped body and test its completion predicate after each round; checkpoint iteration and carried values. |

An illustrative builder shape:

```typescript
export default defineGraph({
  id: 'agents-promotion',
  inputSchema: RepositoryInput,
  body: repeatUntil({
    id: 'promote',
    body: sequence([
      workflow('campaign', 'agents-to-dev', { input: ref('input.repository') }),
      observe('divergence', 'repository.branch-divergence'),
    ]),
    until: eq(ref('divergence.commitsAhead'), 0),
  }),
});
```

Validate unique IDs, reachable nodes, typed references, scoped loop variables,
asset availability, recursion/depth/concurrency limits, and resource policies.
Unknown condition results wait/block; they never select the false branch.
Condition evaluators declare observation-only capabilities and bounded execution.
Scripts with arbitrary internal control flow remain explicit opaque nodes; the
UI does not imply that their internals have been statically understood.

### Lowering and durable execution

Retain the task graph's acyclic contract. Lower structured control into acyclic
rounds and durable controller state; reject free dependency cycles. Session-only
rounds use existing `putGraph`; introduce a versioned node union for other
operation kinds through the same scheduler. Advertise support through SDK
capabilities and reject unsupported kinds before launch. `readGraph` preserves
its legacy shape for legacy graphs; extended projections declare their schema version.

Record logical node ID, graph revision, run ID, loop or nested workflow path, item key,
attempt, operation/session IDs, inputs, results, and events. Instance identities
remain stable across restart; new iterations and items create new instances.
Preserve completed rounds and their evidence when submitting the next round.

- Pin graph and asset revisions for each run. Edits create a draft/new revision;
  a running execution keeps its revision. Explicit migration at a safe checkpoint
  records changed mappings and invalidates affected results.
- Parallelism does not imply filesystem independence. Require isolation or
  declared serial/resource constraints for conflicting writes.
- Default outward actions to no automatic retry. Declare idempotency or a
  reconciliation operation for safe recovery; ambiguous effects block pending
  reconciliation. Script exit alone cannot certify an external effect.
- Preserve command-specific completion gates. Milestone closure still uses its
  integrity checks; review gates count only successful distinct reviewers.
  General automations complete on their declared validated output predicate;
  they do not inherit a software-review gate merely by using the scheduler.
- Enforce iteration, time, cost, and concurrency limits at admission/execution.
  Exhaustion pauses/blocks unfinished obligations and records the reason;
  repeat nodes never claim convergence because their budget ran out.
- Script stdout is data/log output. Engine directives are interpreted only on
  explicitly trusted router channels, not arbitrary node output or trigger data.

### Graph authoring lifecycle

Mirror program mode: choose a shipped example, adapt it, then author if needed.
Prepare `.ah/graph-authoring/` with the same SDK packages, workflow examples,
role assets, and guide references used by program mode. The Manager writes
`author.mjs` and declared script assets; construction yields `workflow.graph.json`.

Run construction without task credentials or external writes in a bounded
sandbox. Validate the resulting graph and resolve its asset bundle before
execution. Record campaign fingerprint, authoring session, definition/asset
versions, and digests beside the artifact. The fingerprint includes the task
contract, selected milestones/goal, and normalized authoring inputs.

Retain program mode's provenance, credential-leak, tracked-run-artifact, and
explicit unverified-import protections. `--allow-unverified-program` covers
unverified graph-authoring artifacts too; it does not bypass schema, policy, or
completion gates. Preserve same-campaign edited-artifact behavior and record
what ran. An invalid graph is returned to the authoring session for bounded
repair, not executed or silently downgraded to another loop mode.

Campaign artifacts remain untracked under `.ah/`. Reusable definitions may be
exported to `.agents/workflows/<name>/` with their assets, then explicitly
registered as immutable revisions. Registration/activation uses ordinary
configuration authority; a repository file alone does not authorize execution.
Bindings pin registered revisions and expose updates as configuration changes.

### Commands and compatibility

`--loop=custom` selects author-then-run graph mode wherever a command advertises
a compatible authoring contract. Keep defaults and current supported modes.

| Command surface                                                       | Delivery plan                                                                                                                                  |
| --------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah implement` / implementation workflow router                       | First custom-mode integration; preserve milestone selectors, guidance, isolation, consent, and integrity gates.                                |
| `ah review`                                                           | Its loop is the ah-lib `review-fan-out` loop, an orchestration-SDK consumer; add graph/program support there; preserve merge-policy semantics. |
| `ah spec refine`, `ah plan refine`, `ah research refine`, `ah design` | Add shared authoring adapters with their existing convergence/output contracts.                                                                |
| Generation and custom `ah exec <workflow>`                            | Registered routers may opt in; reject unsupported modes before authoring or creating resources.                                                |

Publish a capability matrix from the command descriptors; CLI, completion, SDK,
and WebUI must agree. A script-backed workflow can be invoked as a node even
when it has no custom-authoring adapter. `--loop=program` keeps its existing
interface; shared operations are additive before any compatibility migration.

Proposed definition commands:

```text
ah workflow create [OPTIONS] <GOAL>

DESCRIPTION:
  Author a reusable workflow definition.

OPTIONS:
  --loop <program|custom> Authoring mode (default: custom).
  --name <NAME>          Definition name.
  --dry-run              Preview contract and authoring prompt without writes.

ARGUMENTS:
  GOAL                  Workflow behavior and completion requirements.
```

`ah workflow validate <PATH>` validates without execution;
`ah workflow publish <PATH>` registers a revision;
`ah workflow run <NAME> --input <FILE>` invokes a pinned revision as an ordinary task.
Publishing does not activate a trigger. Dry runs perform no materialization,
script construction, registration, scheduling, agent launch, or external action.

### WebUI

Render the stored execution definition, not a graph guessed from JavaScript.
Show triggers/bindings separately from the reusable workflow body. Support:

- Automatic layout, zoom/minimap/search, keyboard navigation and equivalent list
  view; collapse nested bodies and separate compact definitions from expanded instances.
- Draft authoring by an agent, graph/code inspection, validation, revision diff,
  publication, trigger activation, and disable/pause.
- Nodes with typed ports and concise labels; expandable scripts, nested workflows,
  repeat bodies, and effective capabilities/credential references (never secrets).
- Node inspector for inputs/results, script assets, effective execution profile,
  workspace selection, capabilities, configuration origins, and preparation evidence.
- Run overlays showing node/iteration status, wait/block reasons, artifacts,
  session links, attempts, timestamps, and consumed budgets.
- Selecting a historical run displays its exact pinned definition and assets.
  Failed validation highlights the node/field; unavailable nodes remain visible.
- Visual edits update the same graph representation. Agent and UI edits use
  revision/ETag checks. Preserve unknown extension nodes; reject execution when
  their implementation is unavailable.

Start with rendering/inspection and agent-authored revisions; add supported node
editing without promising a lossless JavaScript-to-diagram round trip. Keep
workflow control graphs separate from the existing session-parentage DAG.

## Acceptance Criteria

- Rigid/smart shipped graphs preserve their current behavior and LLM costs;
  custom and program paths share operation admission, effects, results, and recovery.
- Structured loops/joins/waits survive crashes without free DAG cycles or duplicate work.
- Script nodes retain generality with explicit opaque boundaries and task authority.
- Graph/program command adapters preserve their existing quality gates and defaults.
- Agent-created definitions can be validated, inspected, published, bound, and replayed
  using their exact revision in the WebUI.
- Compare authoring success, editability, latency, cost, and operational recovery
  across custom/program modes before deciding whether either should be retired.

## Implementation

GW1 (versioned contracts and the shared durable operation API):

- Wire contracts — operations, `WorkflowDefinition`, `WorkflowRevision`,
  typed `ContractError`, negotiation (`SdkContracts`), canonical JSON, digests
  and operation ids:
  [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs).
- Normalization, settlement, recovery and lifecycle rules:
  [task_operations.rs](../crates/ah-rest-server/src/task_operations.rs).
- Routes, compare-and-swap dispatch through the shared `create_sub_session`
  admission, claim leases, adoption, recovery, orphan stopping and the
  periodic orphan sweep (`sweep_orphaned_sessions`, spawned in
  [server.rs](../crates/ah-rest-server/src/server.rs)):
  [handlers/operations.rs](../crates/ah-rest-server/src/handlers/operations.rs);
  the `task_operations` store (exclusive insert, per-task serialized limit,
  unique session binding, compare-and-swap) in
  [task_operations.rs](../crates/ah-local-db/src/task_operations.rs) with its
  SQLite and PostgreSQL migration `20261010000001_task_operations`, and its
  hosted forced-RLS convergence (request authority plus the background
  login's settled-operations read for the sweep) in
  [ah-migrate](../crates/ah-migrate/src/lib.rs) (`TASK_OPERATIONS_REQUEST_PRIVILEGES`)
  with its real-hosted boot check (`validate_real_hosted_task_operations_posture`);
  discovery, role-filtered capabilities and the shared session observation in
  [handlers/sdk.rs](../crates/ah-rest-server/src/handlers/sdk.rs); the SDK
  route allowlist in [sdk_auth.rs](../crates/ah-rest-server/src/sdk_auth.rs).
- TypeScript SDK: [workflow-contract.ts](../js-libs/sdk/src/workflow-contract.ts)
  and the operation methods in [index.ts](../js-libs/sdk/src/index.ts).
  Python SDK: [sdk.py](../python-libs/agent-harbor-sdk/agent_harbor/sdk.py).

## Key Integration Tests

- [`e2e_gw_operation_contract_and_idempotency`](../crates/ah-rest-server/tests/gw_operations.rs)
  runs real servers over the real database with the TypeScript and Python
  SDKs as separate processes. It verifies discovery and role-filtered
  capabilities; both SDKs negotiating, starting, replaying, detecting key
  conflicts, refusing kinds the server does not execute client-side, and
  waiting for a validated result; typed refusals that record nothing; same-key
  replay across a server restart; recovery of a dispatch left in doubt
  (session created, record not updated) without a duplicate session; a
  claimed-but-unperformed dispatch left alone while its claim is live and run
  exactly once after it lapses; `blocked` placement with `unmet` features, ETag
  preconditions and `resume` onto a newly enrolled executor; `deferred` budget
  refusals resumed once the budget frees; role, cross-task and malformed-id
  authority checks; adoption of a task-graph node's session with `readGraph`
  unchanged; `output_missing`; cancel stopping the session; two replicas
  over one database racing creates of one key (one operation, one session),
  takeovers of a lapsed claim (one dispatch), and adoptions of one session
  under different keys (one binding, the rest `session_not_adoptable`); and,
  with a third replica held at its dispatch's in-doubt points by a
  test-support probe, a claim that lapses while its holder is alive and
  creating the session (the holder stops its session, one live session
  remains), cancels landing before and after the holder's session exists,
  and a holder that stalls past its lease and stops right after creating its
  session once the operation is settled — that orphan stopped by a read of
  the settled operation, or, with nobody reading and the holder gone, by a
  surviving replica's periodic sweep.
- [`test_task_operations_signed_request_role_pg`](../crates/ah-rest-server/tests/support/task_operations_signed_request.rs)
  drives the `task_operations` store through the real hosted request login on
  PostgreSQL under forced RLS: racing inserts of one key yield one row,
  racing claims one winner, the limit holds even when 32 creates race for a
  limit of 5 under READ COMMITTED, racing adoptions of one session bind it
  once, and another organization reads, swaps and plants nothing.
  [`migrator_forces_tenant_isolation_on_task_operations`](../platform/crates/ah-migrate-hosted/tests/migration_pg.rs)
  pins the converged posture and repairs drift, including the background
  login's read (pending operations hidden, no writes);
  [`hosted_server_refuses_drifted_task_operations`](../crates/ah-rest-server/tests/hosted_rls_boot.rs)
  proves the real-hosted boot refuses every drift of it; and
  [`test_task_operations_orphan_sweep_hosted_pg`](../crates/ah-rest-server/tests/support/task_operations_signed_request.rs)
  boots the real hosted server and proves its sweep, as the background
  login, stops exactly the orphan of a settled operation — not the
  execution, not the session of a pending operation, not another
  organization's session naming the same operation id.
- Unit tests in [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs),
  [task_operations.rs](../crates/ah-rest-server/src/task_operations.rs),
  [the store](../crates/ah-local-db/src/task_operations.rs),
  [operations.test.ts](../js-libs/sdk/tests/operations.test.ts) and
  [test_sdk.py](../python-libs/agent-harbor-sdk/tests/test_sdk.py) cover
  canonical digests, id derivation, version/kind negotiation, schema
  publication, status folding, recovery label matching, claim leases, row
  round-trips, exclusive inserts and compare-and-swap, unique session
  bindings, the orphan predicate, typed error discrimination, bounded and
  paced `waitOperation` polling (both SDKs keep to a few requests a second
  against a server that answers waits without holding them, and honour the
  caller's deadline and abort), and client-side negotiation
  against servers that predate the contract (`just test-sdk` runs both SDK
  suites).

## Related Specifications

- [Trigger Bindings](Trigger-Bindings.md)
- [Task-Orchestration SDK](Task-Orchestration-SDK.md)
- [Workflow commands](Workflows.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Enabled Practices](Enabled-Practices.md)
- [Implementation campaign](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)
