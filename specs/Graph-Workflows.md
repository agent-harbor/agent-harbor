# Graph Workflows and `--loop=custom`

<!-- cspell:words fixpoint preorder Kleene -->

> **Status:** ◐ Versioned contracts and the shared durable operation API are
> implemented (GW1, `session` operations), and so are `script`, `workflow`,
> `integration` and `wait` operations with their receipts, reconciliation and
> wait-event buffer (GW2), the typed graph builders of both SDKs with the
> server-authoritative graph validator and canonical serialization (GW3), and
> durable graph execution — runs lowered round by round into the task graph
> scheduler's versioned node union over those operations, with run-time
> budgets, completion gates and a nested-workflow depth bound (GW4);
> authoring workspaces, the registry and the WebUI are proposed.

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

### Which scripts run

A workflow runs this ah's own scripts. The scripts of the repository it runs
in never run unless the person names them. Workflow names, and the relative
paths the routers yield to (`@run-script ah-lib/dist/loops/rigid/plan.js`),
resolve under one root, this ah's ah-lib:

1. the ah-lib the person gave it: `--ah-lib <dir>`, or `ah-lib.path` from the
   person's own settings, by its absolute path; never from a repository's or
   workspace's configuration
   ([Configuration.md § "`[ah-lib]` Section"](Configuration.md#ah-lib-section));
2. otherwise, the copy packaged with this ah (`AH_LIB_DIR`, `AH_RUNTIME_ROOT`, or
   beside the executable, as the package launchers set it);
3. otherwise, and only in a development build (build channel `dev`,
   [Local-State-Channels](Local-State-Channels.md#build-channels)), the checkout
   the binary was compiled from. On Unix, that directory must belong to the
   person running it. A release build carries a path from its build host, which
   somebody else could create on the person's machine. So a release build
   without its packaged copy has no workflows of its own and runs none.

The working directory is never a root. A checkout's
`ah-lib/dist/workflows/<name>.js`, or a loop under the path a router names, does
not run in place of the shipped one, and does not run for a name the shipped
copy lacks. To run a checkout's own scripts, name its ah-lib:
`ah --ah-lib <checkout>/ah-lib exec <name>`. An ah with no root (a release build
without its packaged copy) refuses a relative path a running script yields to,
naming it; it does not hand the path on as it stands, where the interpreter
would look for it in the working directory.

The loop driver follows the same rule. `ah implement` runs it when it keeps
its native campaign (`--mode transparent`, or the backlog strategy), and
`ah manager heartbeat --remote-server` runs it as well. It is the directory the
person's own environment names in `AH_LOOP_DRIVER_DIR` (by its absolute path;
a relative one is refused, an empty one is unset), or else this ah's own:
`packages/loop-driver` beside the ah-lib above (in the directory that holds
it). A `packages/loop-driver` in the working directory or in a directory above
it does not run. `--mode transparent` copies this ah's own driver into a new
directory of the run's own, readable by the person only, in their local data
directory (`agent-harbor/workspace-driver/task-…`), never into the checkout;
the copy loads the packages installed beside the driver it was copied from,
not a `node_modules` of the checkout. An ah without a driver of its own says
so and runs none. The driver reads the Manager's prompt templates from this
ah's ah-lib, which `ah` names to it in `AH_LIB_DIR`, else from the ah-lib
installed beside it; never from the working directory.

A loop script finds its prompts, playbooks and the packages it installs the
same way: in the overlay the person named (`AH_LIB_OVERLAY_DIR`, which `ah
exec` exports), then in the ah-lib the script belongs to, then in
`AH_LIB_DIR`. A checkout's `.ah/ah-lib-overlay`, `.ah/program-authoring`,
`ah-lib/` or `node_modules` is not consulted. The agentic and smart
refinement campaigns render their supervisor's prompt from this ah's ah-lib
in the same way (the one it was given, else the copy built into the binary).

The command line can name a file instead of a workflow. Only something written
as a path counts as one: absolute, or containing a separator (`./x.js`,
`dir/x.js`). A bare name (`loop`, `x.js`) is always a workflow name, even when
a file of that name lies in the working directory. A workflow that runs over a
tree the person did not write (`ah review`) takes absolute paths only. A nested
script given by an absolute path is the running script's own choice: the
program loop hands back its authored `.ah/program-authoring/task-loop.mjs` this
way.

The screen names every script that runs, by its full path, and where it came
from: "shipped with this ah", "from the ah-lib given to this ah, `<dir>`",
"named on the command line", or "named by the running script". When the
checkout holds its own copy of a workflow that does not run, the screen names
that copy and the `--ah-lib` that would run it.

No sandbox applies to the script itself. It runs as the person, in place in
their working tree, with the run's REST address, SDK credential and `AH_BIN`
in its environment. Only the sub-sessions it starts carry the launcher's
sandbox. This is why the scripts that run are chosen by the person and not by
the tree.

## Planned Changes

### Loop modes and shipped graphs

| Mode      | Control flow and visualization                                                                                                                                   |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rigid`   | Shipped graph with deterministic transitions, gates, and loop limits.                                                                                            |
| `smart`   | Shipped graph with explicit decision/heartbeat nodes. Each is today's decision session; a later template version decides in a Manager fork instead (`FM-REQ25`). |
| `custom`  | Manager authors a graph the WebUI can render using the SDK and prepared workspace.                                                                               |
| `program` | Manager authors general orchestration code using the same operation API; unstructured portions appear as opaque program nodes.                                   |
| `agentic` | A live agent drives orchestration; show its session and observed operations without inventing a static control graph.                                            |

Represent existing rigid/smart phase order, default review strategy, consent,
completion gates, and isolation behavior as versioned shipped graph templates.
A rigid run launches no authoring agent or additional decision agent. Smart
judgment occurs only at its existing decision points. Choice of representation
must not change default behavior or add LLM cost. Expose both high-level graph
and materialized round/instance state in the WebUI.

#### The shipped loop graphs

- **Scope.** GW5 ships the loops of `ah implement`, its first integration
  ([Commands and compatibility](#commands-and-compatibility)): `rigid` and `smart`. The other
  commands' rigid loops (plan, research, spec, design) and the smart conflict resolver of
  `ah review merge` follow the same pattern after it.
- **Where they live.** Each template is a builder program under `ah-lib/workflows/graphs/`, named
  `<mode>-<command>` (for example `rigid-implement`). Its emitted `workflow.graph.json` and
  `workflow.layout.json` are committed beside it and shipped in the embedded `ah-lib`. A template's
  id carries its version, `ah/rigid-implement@1`, and a test pins each version's canonical digest,
  so a change to a template is a new version. A run is started with the definition inline
  ([Workflow runs](#workflow-runs)), so no registry is needed. When the registry exists (GW7), it
  lists the shipped versions as read-only revisions.
- **Prompts.** A Session node's `prompt` may be an expression. The vocabulary gains `format`: a
  template string, with `{{name}}` placeholders, and a map from each name to an expression; it
  yields the string with each placeholder replaced. It is a pure operator, like the others, and
  adding it bumps the operator vocabulary's version, so a server that does not read `format`
  refuses the graph at negotiation. The shipped templates use the prompt files the loops use
  today, so each session's prompt text is the same byte for byte.
- **Control flow.**
  - Milestone selection is a script node that reads the milestone file, followed by a serial
    `forEach`.
  - The iterations of one milestone are a `repeatUntil`, at most `maxIterations` (default 5). Its
    body runs the implementation session, the Auditor session and the review rounds, then the
    supervisor session, whose output schema carries its action. After that comes the closure check
    of `ah review milestone`: a `workflow` node that invokes the registered `milestone-integrity`
    command inside the loop, because a refused closure continues the loop.
  - The review rounds are a `repeatUntil` of at most 3. Each round is one `workflow` node that
    invokes a registered `review-round` command, which runs today's reviewer strategy (the
    snapshot, a branch per reviewer, merging their fixes) as an opaque node.
- **Smart's decision points.** `smart` adds a decision node at each point where today's smart loop
  decides. That node is a Session with the role and the heartbeat prompt the loop uses today, so
  `smart` keeps its present behavior and cost.
- **Roles.** The Auditor's sessions keep the `coordinator` label until the rename of
  [Coordinator-Agent.md](Coordinator-Agent.md) is made in the legacy loop and in the graph
  together.
- **Choosing the engine.** `ah implement --loop rigid|smart` is unchanged. A configuration key,
  `implement.loop-engine` (`legacy` or `graph`, default `legacy`), chooses between the legacy loop
  and the shipped graph. A small `ah-lib` adapter starts the graph as a workflow run of the
  command's own task, under the supervisor role. The default becomes `graph` in a separate change
  once `e2e_gw_rigid_smart_behavioral_parity` passes. The legacy loops stay until then.
- **Parity.** Both engines run the same fixtures. The parity test compares these per milestone:
  - the ordered session launches, with their role, phase and prompt text;
  - the gate and closure decisions;
  - the milestone file and status they leave;
  - the number of decision sessions.

  Console wording and timing are not compared.

- **What "visual" means here.** GW5 ships each template's layout, and its test checks that the
  stored definition and layout render every node. The WebUI views are GW10's.

_Approved 2026-12-27 by the principles council (GW5 shipped loop graphs)._

### Shared operation API

Extend `@agent-harbor/sdk` with durable operations for sessions, scripts, workflow
invocations, integration actions, observations, and waits. `startOperation`,
`readOperation`, `listOperations`, `waitOperation`, `operationEvents`,
`cancelOperation`, `resumeOperation` and `reconcileOperation`, with
`deliverWaitEvent` and `listWaitEvents` for the wait-event buffer, are exported
by `@agent-harbor/sdk` and the Python `agent_harbor` wrapper. The server
executes `session`, `script`, `workflow`, `integration` and `wait`
operations, and advertises in `contracts.operations.kinds` the ones it can
run:

- `script` and `workflow` need an executor that can run an operation's
  pinned program, so a read-only replay server does not advertise them. A
  hosted deployment runs every session on one of the organization's own
  executors, never on the server
  ([Hosted session placement](Hosted-Tenant-Isolation.md#hosted-session-placement)),
  and offers the two kinds for a task only while placement can reach an
  executor of the task's fleet that advertises `operations.program`
  ([Operation executions on an organization's executor](#operation-executions-on-an-organizations-executor));
  otherwise they are refused before anything is recorded.
- `integration` is offered only by single-tenant (local, single-operator)
  servers; see the `integration` bullet below for why multi-tenant
  deployments refuse it.
- Any kind a server does not advertise — `observation` everywhere, until
  custom observation workflows arrive with trigger bindings — is refused
  before anything is recorded (`unsupported_operation_kind`).

[status:implemented] A script
operation, as both SDKs accept it (the SDK reads `scripts/verify.mjs`, pins
its bytes by digest and sends them):

```typescript
const { operation } = await sdk.startOperation({
  key: 'verify/round-2',
  kind: 'script',
  asset: 'scripts/verify.mjs',
  input: { revision: cutSha },
  outputSchema: VerificationResult,
});
const result = await sdk.waitOperation(operation);
```

- Resolve `key` within the task/run and pinned definition revision. A retry returns
  the same operation; different input under that key is a conflict. The
  operation id is derived from task, `scope.runId`, `scope.definitionRevision`
  and key, and the input digest is SHA-256 over canonical JSON of the
  normalized request minus `contractVersion`. A `scope.runId` that is a
  workflow run's id is reserved to that run's own node operations (GW4,
  [Workflow runs](#workflow-runs)). [status:implemented]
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
  policy admitting operations past `pending` — only their identifying, status
  and bound-session columns, never the document — always for the session's
  own organization ([Hosted Tenant Isolation](Hosted-Tenant-Isolation.md)). `blocked`
  (placement) and `deferred` (budget) operations are settled but resumable;
  only `succeeded` carries a result. [status:implemented]
- Share existing session supervision, parentage, resource cleanup, placement,
  role gates, and budgets. Scripts cannot select an executor outside the task's
  envelope or acquire broader credentials.
- Validate input/output schemas at operation boundaries. Failed, skipped,
  deferred, or blocked operations supply no successful result.
- A `script` operation carries its asset's bytes, interpreter (`node`,
  `python`, `bash`, `sh`) and `sha256:` digest; a digest that does not match
  the bytes is `asset_unavailable` before anything is recorded, and the bytes
  are part of the operation's identity. A `workflow` operation names a
  command registered in the server configuration
  (`[operations.workflow-commands]`: program, interpreter, fixed arguments,
  input/output schemas, `idempotent`) — on a hosted deployment, in its
  organization's executors' own configuration
  ([below](#operation-executions-on-an-organizations-executor)); the command's
  **registration digest** — the `sha256:` of its canonical registration:
  program digest, interpreter, fixed arguments, input/output schemas,
  `idempotent` and `timeoutSeconds` — is pinned when the operation is created
  (`OperationRecord.pinned`), and a registration changed since in any of these
  is `asset_unavailable` at execution. Both run as EXECUTION sessions of the
  task (server-owned `sdk.execution` label, roles `script`/`workflow` that no
  SDK route can mint, no model-token reservation), admitted through
  `create_sub_session` like any sub-session and claimed by the task executor
  with a compare-and-swap on the session row, so two executors over one
  database run each attempt once. A session's row and its launch parameters
  (the prompt and labels that decide how it runs) commit in one transaction,
  and an executor treats a queued session as runnable only once its launch
  parameters are durable and routes it by them, so no replica — whatever its
  cache holds — can see an execution session without its label and start an
  agent for it; the agent path claims by the same compare-and-swap and refuses
  a session the database binds as a `script`/`workflow` operation's
  execution. The executor plans from the operation's
  durable record, never from the workspace; runs the program contained in the
  task's workspace with an environment built from nothing (no provider key,
  SDK token or server variable — except that a registered workflow command's
  execution gets the SDK token bound to its own operation, GW4, so a graph it
  starts — directly or through operations it creates, which inherit its
  nested-workflow path — is bounded by the run that invoked it; what that
  token can do is in [Workflow runs](#workflow-runs)), under the sandbox the task's agents run
  under: through `ah sandbox`, with the run's private directory writable (the
  command's status is recorded beside that directory, by the launcher, once
  every process in the sandbox's cgroup has ended) and
  the user session's `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` given to
  the launcher (it takes its delegated cgroup scope from the user's service
  manager), and refused when that is impossible. A sandboxed run is refused too, before
  anything is prepared, on a server whose settings sign it in to a hub by itself with a key
  file: for one `[servers.<name>]`, any layer the server loads says `enroll = true` or
  `join_vault = true` and any layer names `api-key-file`. It is refused as well when the
  settings do not load. The reason names the settings and their files. A task with no
  sandbox request runs its
  agents under the launcher's default profile, `local`, and so its operations;
  only a task asking for none (`sandbox.profile = "disabled"`, or a launch
  envelope with the sandbox off) runs them on the host (_Approved 2026-12-02
  by ZK (align operation_execution with the agent's sandbox in SBP-M4?)._).
  Of the task's `sandbox` settings, the network, container, VM and KVM grants
  reach the program's sandbox. ☐ Proposed (pending the operator's review): a
  task that sets `blacklist-paths`, `overlay-paths`, `ro-paths`, `rw-paths`,
  `read-only-workspace` or `mode = "static"` runs no `script` or `workflow`
  operation: the operation fails, without a retry, before its program starts,
  with an answer naming every such setting. The executor passes input as `AH_OPERATION_INPUT`, takes the result only from the
  JSON file `AH_OPERATION_OUTPUT` names, and enforces `timeoutSeconds`. Exiting 0 is not
  success on its own: the result is a regular file of the run's private
  directory that no link leads to, opened without following one and read as
  the file opened, and it is checked at the boundary (missing:
  `output_missing`, invalid: `output_schema_violation`). While the program
  runs the executor renews a lease on the operation's row
  (`operation_execution_lease`); a run whose lease lapses before it reports was
  interrupted. One that never started, or is declared `idempotent`, is
  attempted again (at most three times); any other is `blocked` with
  `effect_ambiguous`. An executor that finds its lease taken stops its program.
  [status:implemented]
- An `integration` operation names an action registered in the server
  configuration (`[operations.integration-actions]`: HTTP URL and method,
  static headers, the environment variable holding its bearer token, the
  header carrying the operation's idempotency key, whether the receiver is
  `idempotent`, a `reconcile-url` lookup, timeout and response limit); the
  request supplies only `input`, so a payload cannot choose a target or a
  credential. Each send is claimed first; a `2xx` answer is recorded as an
  `effect_performed` receipt; any other answer is `execution_failed`, never
  retried, except `502`, `503` and `504`, which are a gateway's or proxy's
  and do not show whether the receiver acted, so they are a lost answer; a
  request that never connected is `dispatch_failed`. An effect whose answer
  was lost — the sender timed out, stopped holding the claim, or got a
  gateway answer — is recovered only as the registration declares: re-sent
  under the same key to an idempotent receiver, or looked up through a
  `reconcile-url` (`200` performed, `404` not performed and sent once more).
  The registration declares a lookup only for a receiver whose `404` is
  final: it answers from the store the write commits to, and no write under
  that key can still commit after it answers. Otherwise the operation is
  `blocked` with `effect_ambiguous`. `POST /{operationId}/reconcile` (`performed` with a
  validated result, or `notPerformed` to attempt again) resolves it and is
  recorded as a receipt naming the role; `resume` refuses it. Redirects are
  never followed. [status:implemented]

  The registry is the OPERATOR's: its actions are the operator's endpoints and
  its bearer tokens come from the server's environment. That is sound only
  where every task belongs to that operator, so only single-tenant servers
  perform integrations. A multi-tenant deployment neither advertises nor
  accepts the kind, and refuses to start with
  `[operations.integration-actions]` configured: per-organization actions need
  organization-scoped credentials released through the credential system
  ([Trigger Bindings](Trigger-Bindings.md#authority-revisions-and-replay):
  "Resolve source credentials through the credential system") by the
  execution-profile `credential-refs` of
  [Execution Profiles](Execution-Profiles.md), and the operator's registry
  carries none. The hosted vault cannot stand in for them: it is
  zero-knowledge ([Platform Login and Credential Sync](Platform-Login-and-Credential-Sync.md)),
  so the server cannot read an organization's secrets to send them.
  [status:implemented]

  The same effect path performs the **approved write-gated tool calls** of the
  Department SaaS connectors ([Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals),
  `crates/ah-rest-server/src/handlers/proposals.rs`): approving a proposal sends
  its held call (an MCP `tools/call`) with `operation_effects::send` to the
  action registered under the tool's name, with the proposal id as its idempotency
  key, and classifies answers and recovers a lost one by exactly the rules
  above. A proposal is not a task `integration` operation, because a direct
  launch has no task; its durable record, and its effect's, is the proposal
  store (`connector_proposals` and the effect log `connector_proposal_effects`,
  [Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals)),
  where each claim and each outcome is a compare-and-swap as `task_operations`
  dispatch claims are.

  A proposal may also execute against a **stdio connector** (Department SaaS
  Connectors M7e, operator decision I; this paragraph approved 2026-11-21 by
  operator, relayed by fm-mgr). When no action is registered under the tool's
  name, a
  third effect function beside `send` and `lookup`,
  `operation_effects::call_stdio_connector`, starts the stdio MCP server the
  server's own Extension store declares for the proposal's connector, in a new
  sandbox with the requesting session's sandbox profile, its credentials only
  through a broker bound to the connector's executor credentials, and performs
  `initialize` and the one `tools/call` with the proposal id as idempotency
  key. Its outcome is classified like `send`'s: a server that never answered
  `initialize` sent nothing (retryable), a tool result is answered, and a
  server that exited or went quiet after the call was written is ambiguous. A
  stdio server has no reconciliation lookup, so an ambiguous call is re-sent
  only when the connector declares the tool `idempotent`
  ([Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals),
  "The stdio executor").

- A `wait` operation suspends on a deadline, a wait event, another
  operation of the task (which must already exist, so waits form no cycle), or
  a person's answer, holding no agent process. Events are delivered to
  `POST /api/v1/tasks/{taskId}/wait-events` (`event`, `eventId`, optional
  `correlation`, `payload`) and buffered in `task_wait_events`: the same
  `eventId` is recognised (`200`), with other content refused (`409`), a full
  buffer (`[operations] wait-event-buffer`) is a retryable `429
event_buffer_full`, and events older than `wait-event-retention-seconds` are
  purged. An event wait's registration — the event it matches, when it
  registered, its timeout horizon — is written by the operation's insert, so
  it is durable before any buffered event is examined. Every event goes to the
  EARLIEST-registered wait that can take it, enforced by the consuming
  statement itself: a wait consumes the oldest matching event only when no
  wait registered before it (unsettled, holding no event, matching that
  event's name and correlation, and whose horizon admits it) could take it
  instead, so which replica evaluates which wait first changes nothing. A
  wait consumes at most one event and an event serves at most one wait (a
  unique index), and a consumed-but-unrecorded event is the one recovery
  records. `timeoutSeconds` (at most a year) fails a wait with
  `wait_timed_out` and ignores events received after it. A human-response
  wait raises a feedback request on the task's channel, stamped with a nonce
  recorded with its claim so a takeover finds it rather than raising another;
  with a timeout, the request carries the wait's expiry (`expiresAt`, and the
  timeout as its `timeout`), so the person sees how long the question is open
  and an answer after it is refused as an answer to an expired request
  (`409`, decided by the feedback store's own write, so an answer whose
  request expires, is withdrawn or is answered after the endpoint's checks is
  still a `409` — or a `200` replay when the identical answer is the one
  recorded — never a server error). A wait that times out
  withdraws its open question BEFORE it gives up: the withdrawal is
  conditional on the request still being pending, so either it lands first
  (the question leaves its channel, a later answer is a `409`, the wait times
  out) or the answer did (and is the wait's result, by the request's own
  `answered_at`, never `updated_at`). A cancelled wait withdraws its question
  too. [status:implemented]
- Operations progress whether or not anyone reads them. Reading an operation
  brings it up to date, and so does the **operation progress driver** every
  replica runs: a startup pass and then one every
  `operation_progress_interval` (default 5 s; `[operations]
progress-interval-millis`) that brings every unsettled operation of every
  organization as far forward as a read would. Deadlines and timeouts fire,
  buffered events reach the wait registered first, timed-out questions are
  withdrawn, a dispatch claim a stopped replica left is taken over (its
  session found by label, or the attempt dispatched again once its lease
  lapsed), an unraised question is raised, an execution whose executor
  stopped renewing its lease is retried or blocked, and an effect whose
  answer was lost is reconciled as its registration declares — within one
  interval of becoming due, with no client polling. There is no leader: every
  write a pass makes is the compare-and-swap a request makes, every effect it
  performs is claimed first with a lease, an event is consumed by one
  conditional update and a question is withdrawn only while pending, so
  passes on several replicas (and requests racing them) converge and never
  act twice. A pass has two halves with two authorities, as the hosted
  organization-deletion sweeper does
  ([Hosted Tenant Isolation](Hosted-Tenant-Isolation.md), `org_deletion_jobs`):
  a read-only scan lists the unsettled operations of every organization on
  the background database — on a real-hosted deployment the product
  background login (`ah_session_delivery_worker`), through one SELECT-only
  policy over unsettled `task_operations` rows that `ah-migrate` converges,
  reading only their organization, task, id, status and creation time —
  and then each operation is advanced with request authority, on the request
  database in transactions signed for that operation's own organization,
  exactly as a request of that organization reading it would advance it. The
  background login therefore holds no write authority on operations and none
  at all on wait events, and the driver's writes stay under the forced tenant
  floor. [status:implemented]
- An event goes to the earliest-registered wait that can take it, so a later
  wait can find the event it waits for held back for an earlier wait nobody
  has evaluated since the event arrived. Reading the later wait still brings
  it up to date: the read first brings forward the earlier wait holding the
  event (the earliest-registered one that could take it; a bounded number per
  read, to a bounded depth), which takes its event or settles, and then
  consumes the next one for the wait being read — whichever wait is read, and
  in whatever order the waits were registered. A wait that has claimed a
  matching event but not yet recorded it (another replica is between the
  claim and the record, or stopped there) is brought forward the same way —
  a read-back of its own claim, never a second consumption — so a read that
  returns has seen the event served. [status:implemented]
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
explicit lifecycle actions `POST /{operationId}/cancel`,
`POST /{operationId}/resume` and `POST /{operationId}/reconcile`. Creation
carries the stable operation key and the `contractVersion` it was written
against; a replay returns `200` with `disposition: "existing"`, conflicting
requests return `409`. Creation, cancel, resume, reconcile and wait-event
delivery are gated to `{manager, supervisor}` like `putGraph`; reads (and the
wait-event list, `GET /api/v1/tasks/{taskId}/wait-events`) are open to every
session of the task. Lifecycle mutations require the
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
SELECT/INSERT/UPDATE. The product background login reads, across
organizations, only what the orphan sweep (operations past `pending`) and the
progress driver's scan (unsettled operations) decide on: a column-level
SELECT of the identifying, status and timestamp columns
(`HOSTED_BACKGROUND_OPERATION_COLUMNS`: organization, task, operation id,
status, bound session, creation time), never the operation document, its
claims, leases or wait registration. Everything else about an operation is
read and written only inside a transaction signed for its own organization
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
`dispatch_failed`, `execution_failed`, `cancelled`, `operation_limit_exceeded`,
`effect_ambiguous`, `wait_timed_out`, `event_buffer_full`, `not_registered`,
and for workflow runs (GW4) `run_not_found`, `condition_unknown` and
`completion_gate_unmet`) and carry `field`, `supported`, `violations`,
`unmet`, `budget`, or the conflicting digests as data. [status:implemented]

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

#### Registry revisions

- **Numbering.** The server numbers a definition's revisions 1, 2, 3 and so on. A publish names
  the current head as its parent, or is refused with `412`. Publishing an identical graph again
  returns the existing revision. Names starting with `ah/` are reserved for the shipped templates.
- **Script assets.** A revision carries its script assets inside it, checked against their
  digests, so it is self-contained. This bumps the registry contract's version.
- **One name space.** A name cannot be both a configured command and a registry graph. A
  `sha256:` revision is always a command. A graph revision runs as a nested run with its own
  budget and cancellation.
- **What a publish checks.** A publish checks graph references fully. It refuses a command
  reference only when no executor advertises the command. Run admission checks everything again.

_Approved 2026-12-27 by the principles council (GW7 registry revisions)._

### Operation executions on an organization's executor

[status:implemented] A hosted deployment runs a `script` or `workflow`
operation's execution session on one of the organization's executors, with
the same containment, lease and ambiguity rules as a server's own executor.

- **Capability.** An executor that can run an operation's pinned program
  advertises the `operations.program` feature (version `1.0.0`) in its `Hello`
  ([Executor Enrollment §6.8](Executor-Enrollment.md#68-capability-advertisement)).
  Its attributes carry the workflow commands the executor's own configuration
  registers (`workflowCommands`: per name the program's `sha256:` digest, its
  interpreter, fixed arguments, `idempotent`, `timeoutSeconds` and schemas),
  one `workflowPins` entry `<name>@<registration digest>` per command, and the script
  interpreters on the `PATH` its executions run with (`interpreters`, GW4;
  `[operations] execution-path` of its `operations-config`, else its own
  `PATH`): a `script` execution is placed only on an executor listing its
  pinned interpreter. An executor that does
  not advertise the feature is never handed an execution: placement requires
  it, so a fleet mixing old and new executors places executions only on the
  new ones. `GET /sdk` offers `script` and `workflow` for a task only while
  placement can reach such an executor in the task's fleet (its team, its
  owner's admitted executors, its `requires`); otherwise a request for either
  kind is `unsupported_operation_kind` before anything is recorded. That
  check applies to a NEW operation only: a retry of an operation already
  recorded under its key is answered from its record (`200`, `existing`)
  whichever executors are connected, as the idempotency contract requires.
  Another organization's executors never count: they are not in the task's
  fleet, so they neither make a kind offered nor register a command for it.
- **Registered workflow commands resolve per organization.** A hosted
  server's own `[operations.workflow-commands]` names programs on the server,
  which runs no tenant work, and is the operator's, not an organization's: a
  hosted deployment refuses to start with one configured. A `workflow`
  operation names a command the organization's executors register in their
  own configuration (`operations-config` of the enrollment, the same TOML
  section) and advertise; its pin is the advertised registration digest, read in the
  organization's signed transaction from the executor the task already runs
  on, else from another executor of the fleet that registers it. A command no
  reachable executor registers is `not_registered`, and the operation's
  execution is placed only on an executor whose `workflowPins` contains
  exactly the pinned `<name>@<registration digest>`.
- **The command.** Placement records an `ExecuteOperation` command for the
  chosen executor ([Executor Enrollment §6.3](Executor-Enrollment.md#executeoperation--canceloperation-server--executor)):
  the session, task, operation id, key and attempt, the program — a script's
  bytes with its interpreter and pinned digest, or a registered command's name,
  pinned digest and request arguments — the input, the task workspace as the
  working directory, the timeout and the sandbox the task's sessions run under.
  A script's execution carries no credential. A registered command's carries
  the SDK token bound to its operation (GW4, [Workflow runs](#workflow-runs),
  which also says what that token can do and how what it creates inherits
  its path):
  the dispatching replica mints it, the router seals it into the command's
  credential grant exactly as an `ExecuteAgent`'s credentials, so the durable
  command holds only the grant's single-use reference, and the executor
  redeems it over its own connection when the run starts and puts it in the
  program's environment. The executor re-verifies the pin (script bytes
  against the digest; its own registration's program against the pinned
  digest), and runs the program exactly as a server's executor does: a fresh
  environment, a private home and run directory, `AH_OPERATION_INPUT` and
  `AH_OPERATION_OUTPUT`, `ah sandbox` under the sandbox the task's agents
  run under (the host only for a task asking for none) and refused when it
  cannot be, the timeout enforced. ☐ Proposed (pending the operator's review):
  the dispatching replica refuses, before it places anything, an operation whose task sets a sandbox setting the program
  would run without, by the same rule as a server's own executor. It answers with the outcome
  (`exited` with the parsed result, `failed`, `timed_out`, `output_invalid`,
  `asset_mismatch`, `not_started`, or `cancelled`) and the tails of stdout and
  stderr, which are recorded on the session as log data only. The command is
  recorded in the executor's command journal like `ExecuteAgent`: a redelivery after a crash
  answers `outcome_unknown` and never runs the program twice.
- **Lease and report.** The replica that dispatches the command holds the
  operation's execution lease for the run while the executor holds its live
  gateway lease, renewing it every third of `operation_execution_lease` with
  request authority signed for the operation's organization. The run counts as
  started once a gateway has claimed the command for delivery. The executor's
  answer is the run's report, written to the operation's row by the same
  compare-and-swap (`record_report`) and settled with the same boundary checks.
  If the executor disconnects, or the dispatching replica stops, the renewals
  stop and the lease lapses: the progress driver then retries a run that never
  started or is declared idempotent and blocks any other with
  `effect_ambiguous`, as for a crashed local executor. An `outcome_unknown` or
  undeliverable command reports nothing and lets the lease lapse the same way.
  A replica that finds the lease taken (the operation settled, was cancelled,
  or moved to another attempt) withdraws the command if it was not delivered
  and otherwise sends `CancelOperation`, which stops the program (and keeps a
  not-yet-started one from running). A report arriving after that is dropped.

### Graph definition and builder

[status:implemented] Typed graph constructors live in `@agent-harbor/workflow-sdk`
(`graph.ts`), backed by the shared SDK, and in the Python `agent_harbor.graph`
module with the same constructors. The existing `Workflow` CLI class is
unchanged. Constructors produce `WorkflowDefinition` data; they do not execute
tasks during graph construction.

A versioned definition contains `id`, `schemaVersion`, `inputSchema`,
`outputSchema`, `body`, `output`, `assets`, and completion/resource policies.
`output` is an optional pure expression, evaluated when `body` completes, over
what the body exports; it is the workflow's result. Nodes have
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

A builder program (TypeScript; the Python program is the same with
`snake_case` names, options as keyword arguments, `define_graph(id, body, ...)`,
`and_`/`or_`/`not_`, and `for_each(..., binding=...)`):

```typescript
import {
  defineGraph,
  eq,
  inputRef,
  observe,
  repeatUntil,
  sequence,
  stateRef,
  workflow,
  writeGraph,
} from '@agent-harbor/workflow-sdk';

const divergence = observe('divergence', 'repository.branch-divergence', {
  input: { repository: inputRef('repository') },
  outputSchema: { type: 'object', properties: { commitsAhead: { type: 'integer' } } },
});
const graph = await defineGraph({
  id: 'agents-promotion',
  inputSchema: RepositoryInput,
  body: repeatUntil('promote', {
    maxIterations: 5,
    carried: [{ name: 'rounds', initial: 0, next: stateRef('rounds') }],
    body: sequence('round', [
      workflow('campaign', 'agents-to-dev@rev-1', {
        input: { repository: inputRef('repository') },
      }),
      divergence,
    ]),
    until: eq(divergence.out('commitsAhead'), 0),
  }),
});
await writeGraph(graph, '.ah/graph-authoring', await sdk.negotiateWorkflowGraph());
```

- Every node has a caller-chosen stable `id`; constructors take it first.
  Operation constructors (`session`, `script`, `workflow`, `action`,
  `observe`) take typed `input` bindings and an `outputSchema`; control
  constructors (`sequence`, `condition`, `parallel` with an `all`/`any`/`quorum`
  join, `forEach`, `repeatUntil` with `carried` state) take named bodies;
  `waitForDeadline`/`waitForEvent`/`waitForNode`/`waitForHuman` build waits;
  `extension` preserves an unknown kind. A node's `position` (and a
  container's `collapsed`) go to the layout, never the definition.
- **Typed ports.** A node declared with an `outputSchema` carries the
  TypeScript type that schema describes, so `node.out('commitsAhead')` is
  checked at compile time against the schema; `waitForNode` returns the
  waited node's type and a `forEach` body builder receives a typed loop
  variable. The validator checks the same paths against the same schemas.
- **Closures are refused.** Expression slots take expressions built by `ref`,
  `eq`, `and`, … or JSON values (literals). A closure — or anything else JSON
  cannot carry: a symbol, a bigint, a set, bytes, a class instance, a
  non-finite number, a cycle — is an `unserializable` diagnostic naming its
  node and field, and `defineGraph`/`define_graph` refuses to emit a graph
  that would silently drop it. The one callback accepted, a `forEach` body
  builder, runs once at construction.
- **Assets.** `script(id, path)` assets are pinned when the graph is defined
  (so `defineGraph` is asynchronous in TypeScript): read from the graph's
  `assetRoot` by the SDK's `readScriptAsset`/`read_script_asset` — the reader
  `pinScriptAsset`/`pin_script_asset` use — which resolves symlinks and
  refuses any path that leads outside the root, digested, and listed in
  `assets` with an explicit `interpreter` only when it differs from the one the
  extension implies. The pinned bytes are the asset bundle the graph is
  validated against.
- **Serialization.** `compileGraph`/`WorkflowGraph.compile` validate and then
  serialize the canonical semantic graph — byte for byte what the server's
  `WorkflowDefinition::canonical_json` produces ([Graph validation](#graph-validation)),
  so the SDK's `sha256:` digest is the definition's execution identity — and
  the layout as a separate
  canonical document; `writeGraph`/`write` put them in `workflow.graph.json`
  and `workflow.layout.json`. `negotiateWorkflowGraph()` (Python
  `negotiate_workflow_graph()`) refuses a server that does not read the
  builder's `schemaVersion` and returns the server's validation context: the
  node kinds and operators it reads and its `graphNodes`/`graphDepth` limits.

Scripts with arbitrary internal control flow remain explicit opaque nodes; the
UI does not imply that their internals have been statically understood.
Condition evaluators declare observation-only capabilities and bounded
execution (GW9, with custom observation workflows).

### Graph validation

[status:implemented] One validator decides whether a document is a definition
the server will run: `ah_rest_api_contract::workflow_graph`, used by the
server through `ah_rest_server::workflow_graph` with the server's JSON Schema
compiler and advertised contract and limits. Both SDKs carry ports of it
(`js-libs/sdk/src/workflow-graph.ts`, `agent_harbor/workflow_graph.py`) so an
author sees the same diagnostics before sending anything; shared golden
fixtures (`crates/ah-rest-api-contract/tests/fixtures/workflow-graphs/`) hold
all three to one answer — diagnostics, canonical bytes and digest — per
document. The one deliberate asymmetry: the SDKs check that a declared schema
is an object or a boolean, and only the server compiles it, because the server
owns the dialect. The TypeScript port imports no Node built-in (it digests with
the SDK's own synchronous SHA-256), so a browser bundle such as the WebUI's can
load it; only `readScriptAsset`/`pinScriptAsset` reach the filesystem, through
dynamic imports.

Validate unique IDs, reachable nodes, typed references, scoped loop variables,
asset availability, recursion/depth/concurrency limits, and resource policies.
Everything a definition alone decides is checked at definition time, by all
three validators, with the diagnostics below; what depends on the registry or
on a running execution is checked there, by the milestone named:

| Requirement           | At definition time (GW3: server and both SDKs)                                                                                                                               | With the registry or at run time                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Unique IDs            | `duplicate_id`; `invalid_identifier` for the alphabet, reserved roots and shadowing loop variables or carried names.                                                         | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Reachable nodes       | The definition is a tree from `body`, so every node is reachable unless a constant closes the way: a literal test or a for-each over a literal empty list (`constant_test`). | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Typed references      | `unknown_reference`, `reference_out_of_scope`, `dependency_cycle`, `unknown_port`, `type_mismatch`, `unknown_coerced` (phase 2).                                             | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Scoped loop variables | A loop variable or carried value is visible only inside its loop (`reference_out_of_scope`) and may not shadow a node or an enclosing one (`invalid_identifier`).            | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Asset availability    | `asset_invalid`/`asset_unavailable`: every `script` names a listed asset with a runnable interpreter, and — given the bundle — the bytes match the pinned digest.            | Placement on an executor that runs the pinned interpreter (its advertised `interpreters` — what is on the `PATH` its executions run with, `operations.execution-path` — or, locally, this server's) and has the asset's `requiredCapabilities` — GW4, implemented: the run's bundle is validated against the digests at admission and pinned with the run.                                                                                                                                                                                                                                                                    |
| Recursion limits      | Nodes nest at most `graphDepth` deep (narrowed by `maxDepth`), expressions at most 32 (`limit_exceeded`).                                                                    | A `workflow` node names a registry revision, so only the registry knows what it invokes: validate/publish resolves pinned references transitively and refuses an unknown revision, an invocation cycle, or a chain deeper than `graphDepth` (GW7); the runtime bounds a run's nested-workflow path, including graphs started through commands and routers — GW4, implemented: derived from the authenticated originator (the operation-bound SDK token of the command's or router's execution, whose operation records the path, as does every operation that token creates), refused past `graphDepth` (`policy_violation`). |
| Depth limits          | As above, and at most `graphNodes` nodes (`limit_exceeded`).                                                                                                                 | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Concurrency limits    | A parallel's branch count and a for-each's `maxConcurrency` at most the definition's `maxConcurrency` (`limit_exceeded`).                                                    | The run-wide number of concurrently running operations across nested fan-outs and items — GW4, implemented: the scheduler's in-flight limit (blocked and deferred operations keep their slots), further admissions pause at `maxConcurrency`; concurrent workspace writers need isolation or a serial for-each.                                                                                                                                                                                                                                                                                                               |
| Resource policies     | Shape and ranges of `policies`; a repeat's `maxIterations` at most the definition's; `maxDepth` narrows nesting.                                                             | `maxDurationSeconds`, `maxCostTokens` and the run's iteration and concurrency budgets at admission and execution; exhaustion pauses or blocks and is never convergence — GW4, implemented (`budget_exhausted` blockers naming their unit).                                                                                                                                                                                                                                                                                                                                                                                    |

Unknown condition results wait or block; they never select the false branch
(statically, `unknown_coerced` below; at run time, GW4: three-valued
evaluation, an unknown test blocks with `condition_unknown`).

A diagnostic is `{code, field, node, message}`: `field` is a path into the
document (`body.steps[1].input.repository`, `""` for the document), `node` the
innermost node it belongs to; lists are sorted by field, then code. A refusal
travels as one `ContractError` whose `violations` list them all. The codes:
`unsupported_schema_version`, `unsupported_node_kind`, `unsupported_operator`
(outside schema version 1, or not in the negotiated contract),
`malformed`, `invalid_identifier`, `duplicate_id`, `schema_invalid`,
`asset_invalid`, `asset_unavailable`, `limit_exceeded`, `unknown_reference`,
`reference_out_of_scope`, `dependency_cycle`, `unknown_port`,
`type_mismatch`, `constant_test`, `unknown_coerced`, `unserializable`
(builders only) and `layout_invalid`.

Validation has three phases; each runs only when the one before it is clean.

0. **Numbers.** A definition is an I-JSON document
   ([RFC 7493 §2.2](https://www.rfc-editor.org/rfc/rfc7493#section-2.2)):
   every number is the IEEE-754 double it denotes, and an integer beyond
   ±(2^53 − 1) — every double at or beyond 2^53 is one, so `1e21` too — is
   `malformed` at its field, because JavaScript reads `9007199254740993` as
   `9007199254740992` and the three implementations would otherwise validate
   and digest different documents. Those are the only diagnostics (the rest
   may not be what the author wrote). Every other number is taken as its
   double: `12.0`, `1E2` and `-0` are the integers `12`, `100` and `0`, so
   `5.0` is a count. The server parses JSON with serde_json's
   `float_roundtrip`, so a decimal is the nearest double, as JavaScript and
   Python read it. A literal that overflows a double (`1e400`) is not JSON
   serde_json reads, so no request carrying one reaches the server's
   validator; the SDK validators refuse the infinity their readers make of it
   as `malformed`.
1. **Structure.** A `schemaVersion` the validator cannot read is the only
   diagnostic (the rest might mean something else). Then: node kinds and
   operators against the negotiated contract; required and unknown fields;
   types and ranges (counts are integers of at least 1, 64-bit counts at most
   2^53 - 1 so every SDK reads them exactly, wait timeouts at most 366 days);
   identifiers (node ids, loop variables and carried names are
   `[A-Za-z][A-Za-z0-9_-]*`, at most 64, never `input` or `state`; ids unique,
   the first in preorder wins); session roles; registered names; feature
   requirements, whose `versionReq` is in the canonical form
   `semver::VersionReq` prints so the digest is stable; schemas; assets (path,
   digest, interpreter, no duplicates, every `script` naming a listed asset
   with a runnable interpreter, and — given the bundle — each asset present,
   UTF-8, at most 128 KiB, and hashing to its digest); and limits: at most
   `graphNodes` nodes, nesting at most `graphDepth` (narrowed by the
   definition's `maxDepth`) without reading below the limit, expressions at
   most 32 deep, and the definition's own `maxIterations` and
   `maxConcurrency` over each repeat, for-each and parallel fan-out.
2. **Semantics.** A reference (`ref`, `exists`) names `input`, `state.<name>`
   of an enclosing repeat, a loop variable in scope, or a node whose result is
   GUARANTEED to exist where it is read: an earlier step of an enclosing
   sequence, the branches of an `all`-join that fails on a failed branch, the
   last round of a completed repeat body (from after the repeat, and from its
   `until` and `next`). A conditional branch, a for-each body (from outside),
   a concurrent branch or a partial join is `reference_out_of_scope`; a node
   that can only run after the reading point — a later step, or a node inside
   the node whose test or items read it — is a free `dependency_cycle`, as is a
   wait on itself, on a later step, or a set of waits across branches that
   closes a loop with the branches' own order. A wait on another node may
   reach into a concurrent branch only for a node that runs exactly once
   there. Control nodes have no result (`unknown_port`). **Typed ports:** a
   path into a result follows the declared schema — the declared `properties`
   of an object ARE its port unless `additionalProperties` admits more, an
   array is indexed by number, a scalar has no fields — and a wait on a node
   has that node's result type, a loop variable its items' type. **Types:** a
   condition's test, a repeat's `until` and a completion predicate are
   boolean, a for-each's items an array, a deadline a string, a correlation
   key a string or number, ordered comparisons compare numbers or strings,
   logical operands are boolean and `length` takes an array, string or
   object. A literal test is a `constant_test` (an unreachable branch, or a
   loop that never repeats or never converges), and so is a for-each over a
   literal empty list (an unreachable body). **Unknown observations:** an
   observation's result may be unknown, and an unknown condition waits or
   blocks — it never selects the false branch — so `exists()` over an
   observation, which would turn an unknown into a definite `false`, is
   `unknown_coerced`.

A layout (`{nodes: {<id>: {x, y}}, collapsed: [<id>]}`) is validated apart
from its definition: it may name only the definition's nodes and collapse only
nodes with a body. The canonical semantic serialization
(`WorkflowDefinition::canonical_json`, `canonical_graph_json`) is the typed
definition with serde's defaults applied, object keys in code-point order,
strings escaped as serde_json escapes them, no whitespace, and every number in
ECMAScript's `Number::toString` form
([RFC 8785 §3.2.2.3](https://www.rfc-editor.org/rfc/rfc8785#section-3.2.2.3)):
`12`, `0`, `0.5`, `0.000001`, `1e-7`, `5e-324`. That is the native form in
TypeScript and the one the server (`ecmascript_number`) and Python
(`format_number`) implement, and the fixtures pin it; together with phase 0 it
makes the bytes depend only on the values, never on which language parsed
them. Layout is never an input to it; a layout's own canonical form
(`WorkflowLayout::canonical_json`) writes its `f64` coordinates the same way.
(Operation input digests keep serde_json's number format; they are not graph
documents.)

### Lowering and durable execution

Retain the task graph's acyclic contract. Lower structured control into acyclic
rounds and durable controller state; reject free dependency cycles. Session-only
rounds use existing `putGraph`; introduce a versioned node union for other
operation kinds through the same scheduler. Advertise support through SDK
capabilities and reject unsupported kinds before launch. `readGraph` preserves
its legacy shape for legacy graphs; extended projections declare their schema version.

[status:implemented] (GW4) The task graph's scheduler (`crate::task_graph`,
the one that schedules `putGraph`) carries the versioned node union: graph
schema version 1 is the legacy session node, the only kind `putGraph`
accepts (a submitted node naming `extended` is refused before anything
launches, `graph_unsupported_node_kind`), so `readGraph` of a submitted graph
keeps its legacy shape; version 2 adds `operation` nodes (a durable
`session`, `script`, `workflow`, `integration` or `wait` operation of the
task, admitted by recording its derived operation id before the operation
exists and settled by what that operation reports), `router` nodes (decide
when admitted; an unknown input BLOCKS them) and `join` nodes (`all`, `any`,
`quorum`, each with `onFailed: fail | exclude`). One `reconcile` decides for
both versions which node is ready (its `dependsOn`, a router guard, and the
document's in-flight limit), how a join resolves, what a resolved join or a
stopped run no longer needs (cancelled: a live operation through its
lifecycle, one admitted but never seen preempted, one never admitted
skipped), and what is owed to the operations; a node behind a dependency that
did not succeed never runs (skipped), and only a join decides what a failed
or skipped branch means.

A workflow RUN ([Workflow runs](#workflow-runs), below) is the
durable controller state: it pins its definition and LOWERS it into a version
2 document of that scheduler (`crate::workflow_run`) — a sequence chains its
steps under an `all` join, a condition is a router whose decision guards its
branches (the branch not taken is skipped, never run), a parallel is its
branches under its own join, a for-each is a router recording its items and a
join the run fills with one body per item (each item's body after the body
`maxConcurrency` places before it), and a repeat-until is a router fixing the
carried state and a join the run fills ROUND by round: an iteration's body
and an `until` router deciding the predicate and the next carried state, the
next round materialized only once that router decided to go on. Iteration is a
new round of new nodes depending on the previous one, never a cycle; the run
layer only materializes rounds and keeps run-level records (rounds, budgets,
depth, completion), and admits, joins and cancels nothing itself. A run's
projection (`readWorkflowRun`, its start and wait) declares
`graphSchemaVersion: 2`, and `GET /sdk` advertises `contracts.workflowRuns`;
an operation kind the server cannot execute for the task now is refused
before the run is recorded (`unsupported_operation_kind`, naming the node).

Record logical node ID, graph revision, run ID, loop or nested workflow path, item key,
attempt, operation/session IDs, inputs, results, and events. Instance identities
remain stable across restart; new iterations and items create new instances.
Preserve completed rounds and their evidence when submitting the next round.

[status:implemented] (GW4) Every scheduler node of a run is a row of
`workflow_node_instances` holding the node, its scheduler state and the run's
record of it (logical node, loop frames, readable path, parent, round,
iteration, item key, evaluated input; attempt, operation and session ids,
result, typed error and decision in the state), its identity a digest of (run,
node, frames); the run is a row of `workflow_runs` (status, rounds, budgets,
blockers, completion evidence, lineage and a bounded event log) in the server
database ([State Persistence](State-Persistence.md)). A STEP reads the run and
its instances, rebuilds the document, lets the scheduler decide, and commits
by compare-and-swap on the run's revision together with every instance it
wrote — one transaction, so a step that loses the swap writes nothing — and
only then performs the effects the scheduler owes (create or replay,
cancel, preempt), each idempotent: a replica that stops anywhere leaves a run
any replica finishes with no effect started twice. Every replica's progress
driver advances running and blocked runs nobody reads (a read-only scan on the
background database; on hosted, a SELECT-only policy over the scan columns,
and every step signed for the run's organization).

- Pin graph and asset revisions for each run. Edits create a draft/new revision;
  a running execution keeps its revision. Explicit migration at a safe checkpoint
  records changed mappings and invalidates affected results.
  [status:implemented] for pinning (GW4): a run stores its definition's
  canonical JSON (re-verified against its digest on every read) and its asset
  bundle; a `workflow` node and a command gate run the registered command at
  the registration digest they pin (GW14); drafts and migration are GW11.
- Parallelism does not imply filesystem independence. Require isolation or
  declared serial/resource constraints for conflicting writes.
  [status:implemented] (GW4): two nodes that run in the task's workspace and
  may run at once — branches of a parallel, a for-each body with more than one
  item in flight — are refused at admission (`policy_violation`) unless the
  run or the for-each is declared serial, or (for sessions) the task's
  sessions are isolated; scripts and registered commands always run in the
  task's workspace.
- Default outward actions to no automatic retry. Declare idempotency or a
  reconciliation operation for safe recovery; ambiguous effects block pending
  reconciliation. Script exit alone cannot certify an external effect.
  [status:implemented] for operations (GW2, above); graph nodes reuse them.
- Preserve command-specific completion gates. Milestone closure still uses its
  integrity checks; review gates count only successful distinct reviewers.
  General automations complete on their declared validated output predicate;
  they do not inherit a software-review gate merely by using the scheduler.
  [status:implemented] (GW4): when the body completes, the `output` expression
  is evaluated and checked against `outputSchema` (an `unknown` result
  blocks completion) and the completion policy decides — an
  `outputPredicate` (false is `completion_gate_unmet`, unknown blocks), the
  built-in `review` gate (the scheduler's own review count over the reviewer
  sessions of the final reviewed round: two distinct reviewers that
  SUCCEEDED clean and none with findings; a skipped, failed, cancelled,
  blocked or deferred review is uncounted), or a command gate, a registered
  workflow command (milestone integrity, for one) run as one more operation
  node after the body, whose `{passed}` decides. The evidence is recorded on
  the run.
- Enforce iteration, time, cost, and concurrency limits at admission/execution.
  Exhaustion pauses/blocks unfinished obligations and records the reason;
  repeat nodes never claim convergence because their budget ran out.
  [status:implemented] (GW4): `maxConcurrency` is the scheduler's in-flight
  limit across nested fan-outs and items (an operation that is blocked or
  deferred keeps its slot, since it can resume; further admissions PAUSE);
  `maxIterations` spans every repeat of the run and a repeat's own budget
  blocks it; `maxDurationSeconds` and `maxCostTokens` — the tokens the run's
  sessions spent (or, live, reserved), checked before each session is
  admitted and on every step while work runs — FREEZE the run when they run
  out: a `budget_exhausted` blocker names the unit, nothing more is admitted
  or decided, in-flight work only reports, and the run never converges.
  An unknown test, `until`, item list, carried value, deadline, correlation
  or input never selects the false branch. While any operand can still
  change (a deadline or correlation still to arrive, an operation not yet
  settled), it blocks (`condition_unknown`). When every operand is the run's
  input or a settled result, it never can, and the run settles `failed` with
  that `condition_unknown` as its error, keeping its operations' receipts.
  ☐ Not built: an input-only unknown blocks today
  ([GW18](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)).
- Script stdout is data/log output. Engine directives are interpreted only on
  explicitly trusted router channels, not arbitrary node output or trigger data.
  [status:implemented] for operations: an execution's stdout and stderr are
  recorded as session log events, its result is the schema-checked JSON of its
  output file, and integration answers and event payloads are results — all
  reach callers only as typed data over the operation API, never on a
  directive channel. A run reads node results only as expression values.

#### Workflow runs

[status:implemented] (GW4) A run executes one pinned definition on a task:
`POST /api/v1/tasks/{taskId}/workflow-runs` (`contractVersion`, a stable
`key`, the `definition`, the `assets` bundle — path → UTF-8 bytes of every
asset the definition lists — and `input`); `GET` lists a task's runs,
`GET /{runId}` reads one with every node instance it materialized (in
materialization order), `GET /{runId}/wait?timeoutMs=` holds until it
settles, and `POST /{runId}/cancel` (`If-Match` its ETag) cancels it.
`POST /{runId}/budget` (`If-Match` its ETag) raises a frozen run's
`maxDurationSeconds` or `maxCostTokens`, within every ancestor's budget, and
the run resumes; a run that is `blocked` is otherwise left by `cancel`
(☐ not built:
[GW18](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)).
Starting, cancelling and raising a budget are role-gated to
`{manager, supervisor}`; reading is open to every session of the task. `GET /sdk` advertises
`contracts.workflowRuns` (versions, lifecycle, the built-in gates) and
`limits.workflowRuns`, `workflowRunInstances` and `workflowRunWaitMs`; both
SDKs negotiate it (`startWorkflowRun`, `readWorkflowRun`, `listWorkflowRuns`,
`waitWorkflowRun`/`waitWorkflowRunView`, `cancelWorkflowRun`; Python
`start_workflow_run`, …) and validate a definition with their port of the
validator before sending it.

A run's id is derived from its task and key (`workflow_run_id`): the same key
with the same request (definition digest, bundle and input) is a replay
(`200`, `existing`), a different request a `409 operation_key_conflict`. The
definition is admitted only through the server's validator
(`compile_definition`, GW3) against the bundle, then held to what the
definition alone cannot decide; nothing is recorded for a run that fails any
of these:

- every node runs as an operation kind the server can execute for the task
  NOW (`unsupported_operation_kind`, naming the node and field): `observe`
  nodes are refused until observation workflows arrive (GW9), an `extension`
  whose implementation the server lacks is refused (editors preserve it, the
  runtime never executes it), an `action` where the server performs no
  integrations, a `script` or `workflow` where no executor can run operation
  programs;
- every `workflow` node invokes a registered workflow command AT the revision
  it pins — the command's registration digest (`sha256:…`) — else
  `asset_unavailable` (or `not_registered`); a registry revision of a graph is
  resolved through the registry (GW7);
- a `commandGate` other than the built-in `review` names a registered workflow
  command (`not_registered`), and its registration digest is pinned on the run
  at admission: the gate operation created when the body completes runs that
  pin, so the gate that judges a run is the one it was admitted with;
- workspace isolation of nodes that may run at once (above);
- the input satisfies the definition's `inputSchema`;
- the **nested-workflow path**, derived from the AUTHENTICATED ORIGINATOR of
  the start, never from the request. A registered workflow command or router
  runs as a `workflow` operation, and its execution — on the server's own
  executor or on an organization's — is given an SDK token bound to that
  operation (`AH_SDK_TOKEN`, with `AH_SDK_BASE_URL`; the signed `origin`
  claim names the operation; on hosted it is minted at dispatch and sealed
  into the command's credential grant like an `ExecuteAgent`'s). Every
  operation records, when the server creates it, the path its execution acts
  within: a run's node, the run's own path plus that node; an operation an
  execution's token creates, that execution's path; any other, none. A run
  an execution's token starts is nested one level below the path of the
  token's operation — for a run's node, under that run — and a caller
  holding no execution's token (the task's Manager, a REST caller) starts a
  top-level run. Everything an execution creates therefore inherits its
  path, through any number of intermediate operations, and nothing it starts
  is shallower than itself. The request carries nothing that could shorten
  the path (a run request naming a parent is malformed, and an operation
  scoped to a workflow run — `scope.runId` naming one — is the run's own:
  `policy_violation` for any SDK caller), the claim is signed, and an SDK
  token cannot mint another or create a task; a run nested deeper than
  `graphDepth` is `policy_violation`. The run records its `lineage`
  (outermost first) and `depth`. A `script` execution is given no SDK
  credential: a script asset is a definition's content, a registered command
  a program the executor's operator registered.
- **a nested run is bounded by every run in its lineage.** Its operations
  take slots in each ancestor's `maxConcurrency`, its sessions' tokens and
  its elapsed time count against each ancestor's `maxCostTokens` and
  `maxDurationSeconds`, and admission reserves them against every ancestor
  before the run is recorded (`limit_exceeded` naming the ancestor). The
  workspace-isolation check of nodes that may run at once spans the whole
  lineage: a nested run that writes the task's workspace while its ancestor
  may run another writer is refused (`policy_violation`) unless that
  ancestor is serial or the writers are isolated. Cancelling a run cancels
  every run its executions started, and a run frozen by `budget_exhausted`
  freezes its descendants.
- **what an execution's token can do.** It is scoped to the task and carries
  the role its operation was created under — the run's starter's for a run's
  node, the creating caller's otherwise — so it acts with no more authority
  than whoever started the work. Within that role it reaches what a node's
  program needs: it reads the task (its record, sessions, graph, loop state,
  budget, operations, events and runs, memory, context files, milestones),
  creates operations and starts runs, each of which inherits its path
  (above), and cancels, resumes, reconciles and delivers wait events only to
  operations and runs within its own lineage (those whose recorded path
  passes through its operation); acting on another lineage needs a
  `crossRun` capability the run's definition declares for that target, and
  every reconcile receipt names the execution and the evidence that
  resolved it. Any other target answers `403`. It uses the task's data
  routes as any token of its role does. ☐ Not built: today the token acts
  task-wide within its role (GW17 in the
  [milestones](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)). Nothing
  else: spawning or branching a session directly, a session's lifecycle
  (`pause`, `resume`, `stop`, delete) and `submitResult`, `putGraph` and
  `writeLoopState` are refused to it (`403`, in the SDK route allowlist
  before any handler runs). A session the program needs is a `session`
  operation it creates, or a `session` node of a run it starts — an
  operation, which records its path like any other; the task's plan and loop
  state are the Manager's, not a node's.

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

For `ah implement --loop=custom`, the command's adapter enforces these rules:

- **Gates.** The adapter fixes the graph's inputs and always adds the `milestone-integrity` gate.
  It refuses a graph that declares a conflicting policy.
- **Construction.** The adapter negotiates the validation context once, with its own token. It
  then runs `author.mjs` in `ah sandbox` with no network, no credentials and a timeout, and with
  only the authoring directory writable.
- **Repair.** Repair is bounded by a configurable count of attempts, 3 by default. Each attempt
  resumes the same authoring session. When the attempts run out, the task fails with the last
  validation errors.

_Approved 2026-12-27 by the principles council (GW6 authoring safety)._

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

The matrix is one table in a shared crate. It gives each command's loop modes, its default mode
and its authoring-contract version, and it drives the CLI's parsing and completion. The server
advertises it under `GET /sdk` for the SDK and the WebUI. An unsupported combination is refused
before launch. _Approved 2026-12-27 by the principles council (GW7 command capabilities)._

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

GW2 (script, workflow, integration and wait operations):

- Contracts — the four request kinds, `ScriptAsset`/`ScriptInterpreter` and
  `bytes_digest`, `WaitUntil`, `PinnedExecution`, `ReconcileOperationRequest`,
  the wait-event types, the new receipts, events and error codes:
  [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs).
- Pure rules — execution reports and interruption, retry and ambiguity,
  reconcile, waits:
  [task_operations.rs](../crates/ah-rest-server/src/task_operations.rs).
- Dispatch of every kind, effect recovery, waits, `reconcile`, the
  wait-event routes, and the operation progress driver
  (`drive_unsettled_operations`, `spawn_progress_driver`, the request and
  background `OperationBackend`s; the kinds a deployment advertises,
  `executable_kinds`):
  [handlers/operations.rs](../crates/ah-rest-server/src/handlers/operations.rs);
  the refusal of an integration registry on a multi-tenant boot,
  `validate_security_config` in
  [server.rs](../crates/ah-rest-server/src/server.rs); the expiry a
  question's answer is held to, `respond_to_feedback` in
  [handlers/feedback.rs](../crates/ah-rest-server/src/handlers/feedback.rs);
  outbound HTTP effects:
  [operation_effects.rs](../crates/ah-rest-server/src/operation_effects.rs);
  the configuration registry of commands and actions:
  [operation_registry.rs](../crates/ah-rest-server/src/operation_registry.rs).
- The executor's half — plan, contained run, lease, report:
  [operation_execution.rs](../crates/ah-rest-server/src/operation_execution.rs),
  wired into the task executor's `start_execution_session` in
  [executor.rs](../crates/ah-rest-server/src/executor.rs); the contained
  process runner `AgentProcessHandle::spawn_contained` in
  [process.rs](../crates/ah-core/src/agent_executor/process.rs); execution
  sessions admitted by `SpawnSubSessionRequest::for_execution` in
  [handlers/sdk.rs](../crates/ah-rest-server/src/handlers/sdk.rs).
- Storage — migration `20261016900001_gw2_operations` (SQLite and
  PostgreSQL): the execution lease columns and the immutable wait
  registration on `task_operations`
  ([task_operations.rs](../crates/ah-local-db/src/task_operations.rs):
  `WaitRegistration`, `for_background`, the progress reader
  `unsettled_after`), the wait-event buffer with its
  first-registered-first-served consumption
  ([task_wait_events.rs](../crates/ah-local-db/src/task_wait_events.rs)), and
  `feedback_requests.answered_at` with the store's refusal of an answer past
  `expires_at` ([models.rs](../crates/ah-local-db/src/models.rs)). Their
  hosted posture — the request authority and the background login's progress
  policies and column grants — is converged in
  [ah-migrate](../crates/ah-migrate/src/lib.rs)
  (`TASK_OPERATIONS_REQUEST_PRIVILEGES`, `TASK_WAIT_EVENTS_REQUEST_PRIVILEGES`)
  and checked at the real-hosted boot
  (`validate_real_hosted_task_operations_posture`,
  `validate_real_hosted_task_wait_events_posture` in
  [dependencies.rs](../crates/ah-rest-server/src/dependencies.rs)).
- SDKs: [workflow-contract.ts](../js-libs/sdk/src/workflow-contract.ts),
  [index.ts](../js-libs/sdk/src/index.ts) (`pinScriptAsset`,
  `reconcileOperation`, `deliverWaitEvent`, `listWaitEvents`) and
  [sdk.py](../python-libs/agent-harbor-sdk/agent_harbor/sdk.py).

GW2 hosted executions (operations on an organization's executor):

- Protocol — `ExecuteOperation`, `CancelOperation`, `OperationExited`, the
  `operations.program` capability and its attributes, `is_launch`:
  [ah-executor-control-proto](../crates/ah-executor-control-proto/src/lib.rs);
  the canonical feature name in
  [executor_features.rs](../crates/ah-domain-types/src/executor_features.rs).
- Server — the request built from the durable record (`remote_request`), the
  executor-side plan (`plan_remote`), `start_run`, `sandbox_spec`, the
  outcome mapping and `lease_state`:
  [operation_execution.rs](../crates/ah-rest-server/src/operation_execution.rs);
  the advertised registry and `load_executor_registry`:
  [operation_registry.rs](../crates/ah-rest-server/src/operation_registry.rs);
  placement requirement, advertised programs and the execution job that
  holds the lease and reports (`operation_program_requirement`,
  `advertised_operation_programs`, `execute_operation_job`):
  [hosted_placement.rs](../crates/ah-rest-server/src/hosted_placement.rs);
  per-task kinds and the per-organization workflow pin
  (`executable_kinds`, `pin_hosted_workflow`):
  [handlers/operations.rs](../crates/ah-rest-server/src/handlers/operations.rs);
  placing an execution session (`hosted_execution_operation`,
  `hosted_task_fleet`): [handlers/sdk.rs](../crates/ah-rest-server/src/handlers/sdk.rs);
  the launch command identity for `ExecuteOperation`:
  [executor_routing.rs](../crates/ah-rest-server/src/executor_routing.rs); the
  boot refusal of a server-side workflow-command registry on a hosted
  deployment: `validate_security_config` in
  [server.rs](../crates/ah-rest-server/src/server.rs).
- Executor — the runner:
  [operation_runner.rs](../crates/ah-cli/src/server/operation_runner.rs);
  dispatch and journaling:
  [pull_rpc_dispatcher.rs](../crates/ah-cli/src/server/pull_rpc_dispatcher.rs);
  the `Hello` capability and the enrollment's `operations-config`
  ([enrollment_pool.rs](../crates/ah-cli/src/server/enrollment_pool.rs),
  [ah-enroll-config](../crates/ah-enroll-config/src/lib.rs)).
- Gateway — launches dispatched without blocking the drain, claims kept alive
  while a call is in flight (`CommandStore::renew_claim`):
  [command_dispatch_worker.rs](../crates/ah-cli/src/agent/command_dispatch_worker.rs),
  [commands.rs](../crates/ah-local-db/src/commands.rs).

GW3 (typed graph builders, validation and canonical serialization):

- Validator, diagnostics, canonical serialization and preorder traversal —
  `validate_workflow_definition`, `compile_workflow_definition`,
  `validate_workflow_layout`, `diagnostics_error`,
  `WorkflowDefinition::canonical_json`/`nodes`, `WorkflowNode::children`:
  [workflow_graph.rs](../crates/ah-rest-api-contract/src/workflow_graph.rs);
  the graph documents' number form and canonical bytes —
  `canonical_graph_json`, `ecmascript_number`, `graph_content_digest`,
  `WorkflowLayout::canonical_json` — in
  [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs);
  the operation-boundary limits it shares (`MAX_QUESTION_CHARS`,
  `MAX_WAIT_TIMEOUT_SECONDS`, `MAX_DESCRIPTION_CHARS`, `SUB_SESSION_ROLES`,
  `is_registered_name`) moved into
  [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs).
- The server's validation context (its schema compiler, contract and limits):
  [workflow_graph.rs](../crates/ah-rest-server/src/workflow_graph.rs); one
  advertised `graphNodes`/`graphDepth` for both graphs in
  [task_graph.rs](../crates/ah-rest-server/src/task_graph.rs).
- SDK ports of the validator and the canonical serializer, the SDK's
  browser-safe SHA-256, the confined asset reader (`readScriptAsset` /
  `read_script_asset`, shared with `pinScriptAsset`), and
  `negotiateWorkflowGraph`:
  [workflow-graph.ts](../js-libs/sdk/src/workflow-graph.ts),
  [sha256.ts](../js-libs/sdk/src/sha256.ts),
  [index.ts](../js-libs/sdk/src/index.ts),
  [workflow_graph.py](../python-libs/agent-harbor-sdk/agent_harbor/workflow_graph.py),
  [sdk.py](../python-libs/agent-harbor-sdk/agent_harbor/sdk.py).
- The typed constructors: [graph.ts](../packages/workflow-sdk/src/graph.ts)
  and [graph.py](../python-libs/agent-harbor-sdk/agent_harbor/graph.py).

GW4 (durable graph lowering and execution):

- Wire contract — `StartWorkflowRunRequest`, `WorkflowRunRecord`,
  `NodeInstanceRecord`, `WorkflowRunView`, `InstanceFrame`, run and instance
  statuses, rounds, budgets, blockers, completion evidence, run events,
  `workflow_run_id`/`node_instance_id`, `contracts.workflowRuns`:
  [workflow_run.rs](../crates/ah-rest-api-contract/src/workflow_run.rs);
  the error codes `run_not_found`, `condition_unknown`,
  `completion_gate_unmet` in
  [workflow.rs](../crates/ah-rest-api-contract/src/workflow.rs).
- The scheduler — the versioned node union (`ExtendedNode`: operation,
  router and join nodes, `EXTENDED_GRAPH_SCHEMA_VERSION`), `reconcile_with`
  over legacy and extended nodes (settling operations, guards, skips, joins,
  `cancel_region`/`cancel_all`, the in-flight limit, owed effects), `putGraph`'s
  refusal of extended nodes, and the one review count both gates use
  (`count_reviews`, `verdict_of_result`):
  [task_graph.rs](../crates/ah-rest-server/src/task_graph.rs).
- The run layer — admission checks (kinds, isolation), lowering into the
  scheduler's document and materializing rounds (for-each items, repeat
  iterations), the binder rendering operation requests and router decisions,
  three-valued expressions and scoping, budgets (duration and token freezes,
  iterations), the completion policies, the stored run and instance
  documents, and the test-support `WorkflowRunProbe`:
  [workflow_run.rs](../crates/ah-rest-server/src/workflow_run.rs).
- Routes, admission (validation through `compile_definition`, registered
  command pins, the lineage of the authenticated originator — `caller_nesting`
  over the path every operation records, `StoredOperation::nesting`), committed steps
  and their effects, and the progress driver's run pass
  (`drive_unsettled_runs`, run by `spawn_progress_driver`):
  [handlers/workflow_runs.rs](../crates/ah-rest-server/src/handlers/workflow_runs.rs);
  the one operation admission runs and programs share
  (`start_operation_in`, `cancel_operation_in`, `TaskOperations` with
  `preempt` and `pin_command`) and the local interpreter check of a script's
  dispatch: [handlers/operations.rs](../crates/ah-rest-server/src/handlers/operations.rs);
  discovery (`contracts.workflowRuns`, the run limits, role-filtered
  capabilities) and durable session results (`persist_session_labels`):
  [handlers/sdk.rs](../crates/ah-rest-server/src/handlers/sdk.rs); the SDK
  route allowlist (`authorize_workflow_run_tail`, and
  `refuse_outside_execution_scope` for an execution's token) and the
  operation-bound token (`SdkOrigin`, `mint_operation_token`):
  [sdk_auth.rs](../crates/ah-rest-server/src/sdk_auth.rs).
- Execution credentials — `ExecutionSdk` and `execution_sdk_environment` in
  [operation_execution.rs](../crates/ah-rest-server/src/operation_execution.rs)
  (local executions, wired in [dependencies.rs](../crates/ah-rest-server/src/dependencies.rs));
  `dispatched_credentials` in
  [hosted_placement.rs](../crates/ah-rest-server/src/hosted_placement.rs),
  sealed by `seal_execute_agent_credentials` in
  [executor_routing.rs](../crates/ah-rest-server/src/executor_routing.rs),
  redeemed in [pull_rpc_dispatcher.rs](../crates/ah-cli/src/server/pull_rpc_dispatcher.rs)
  and handed to the program by [operation_runner.rs](../crates/ah-cli/src/server/operation_runner.rs);
  `OperationExecutionRequest::credential_env`/`credential_reference` in
  [ah-executor-control-proto](../crates/ah-executor-control-proto/src/lib.rs).
- Asset placement — the executor's `interpreters` attribute over the PATH
  its executions run with (`OperationsConfig::execution_path`;
  `available_interpreters`, `interpreter_available` in
  [operation_execution.rs](../crates/ah-rest-server/src/operation_execution.rs),
  advertised by [operation_registry.rs](../crates/ah-rest-server/src/operation_registry.rs),
  `INTERPRETERS_ATTRIBUTE` in
  [ah-executor-control-proto](../crates/ah-executor-control-proto/src/lib.rs))
  and the placement requirement (`operation_program_requirement` in
  [hosted_placement.rs](../crates/ah-rest-server/src/hosted_placement.rs)).
- Storage — migration `20261030000300_gw4_workflow_runs` (SQLite and
  PostgreSQL): `workflow_runs` and `workflow_node_instances`
  ([workflow_runs.rs](../crates/ah-local-db/src/workflow_runs.rs):
  `WorkflowRunStore` with its exclusive insert and `commit_step`, the
  background `WorkflowRunSweepReader`); a session's labels made durable by
  `TaskLaunchParamsStore::set_labels` ([models.rs](../crates/ah-local-db/src/models.rs)).
  Hosted posture converged by [ah-migrate](../crates/ah-migrate/src/lib.rs)
  (`WORKFLOW_RUNS_REQUEST_PRIVILEGES`,
  `WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES`) and checked at the
  real-hosted boot (`validate_real_hosted_workflow_runs_posture`,
  `validate_real_hosted_workflow_node_instances_posture` in
  [dependencies.rs](../crates/ah-rest-server/src/dependencies.rs)).
- SDKs: [workflow-contract.ts](../js-libs/sdk/src/workflow-contract.ts),
  [index.ts](../js-libs/sdk/src/index.ts) (`startWorkflowRun`,
  `readWorkflowRun`, `listWorkflowRuns`, `waitWorkflowRun`,
  `waitWorkflowRunView`, `cancelWorkflowRun`, `negotiateWorkflowRuns`) and
  [sdk.py](../python-libs/agent-harbor-sdk/agent_harbor/sdk.py).

## Key Integration Tests

- [`e2e_gw_structured_execution_restart_and_gates`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  (GW4) runs real server and executor replicas over one database, real task
  executors running each script node's pinned program in the task
  workspace, registered workflow commands (a `workflow` node pinned at its
  revision, and a command completion gate), real wait events and the real
  session/result path for reviewer sessions. One campaign run lowers a
  sequence, a for-each over a script's output, an all-join of two waits, a
  repeat-until whose carried state flows between rounds, a workflow node and
  an exclude-join of three reviewers under the `review` gate, and the
  scenario stops the replica mid-step and starts a fresh one at dispatch
  (after the admission's commit, before its operation exists), at the join
  (one wait satisfied), at the repeat (before round 2 is committed) and at
  completion (before the outcome is committed, for the review gate and for a
  command gate). Instances keep their identities and operations across every
  restart, each operation is created once (11 for 11 operation instances),
  every script effect happens exactly once, the review gate leaves a failed
  review uncounted, a run whose join excluded a failed and a cancelled
  reviewer completes its body and fails `completion_gate_unmet`, the
  `milestone-integrity` command gate passes a closed milestone and — with
  nobody reading, the progress driver deciding — refuses an open one.
  [`a_runs_nested_workflow_path_is_bounded_by_graph_depth`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  chains runs whose node executes a real registered command (Python) or
  router (Node.js), alternately, each starting the next level's run through
  the SDK with the token the server issued to its execution, and refuses the
  run nested `graphDepth + 1` deep with nothing recorded;
  [`a_nested_run_cannot_shorten_its_path_by_omitting_or_forging_its_parent`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  runs the chain by the command alone, which also names its own parent, mints
  a token, creates a task, spawns a supervisor sub-session, replaces the task
  graph and writes the loop state to escape — each refused — and is bounded
  the same way, including through an intermediate `workflow` operation it
  creates at every level, whose execution's run is nested exactly where the
  command's own next level is and refused at the bound;
  [`concurrent_steps_of_one_run_commit_once_and_start_each_operation_once`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  holds one replica between a step's decision and commit, and between a
  commit and its effect, while another advances the run;
  [`a_run_blocks_when_its_sessions_recorded_spend_exhausts_its_token_budget`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  measures a run's spend from its sessions' recorded LLM requests and blocks
  it (`budget_exhausted`, tokens) while work runs, never succeeding over
  budget;
  [`an_unknown_condition_blocks_a_run_and_never_selects_the_false_branch`](../crates/ah-rest-server/tests/gw_structured_execution.rs);
  [`a_script_whose_interpreter_this_server_lacks_is_blocked_not_run`](../crates/ah-rest-server/tests/gw_structured_execution.rs)
  blocks a script for placement through the local dispatch path when its
  interpreter is not on the PATH the server's executions run with. The
  scheduler's tests ([task_graph.rs](../crates/ah-rest-server/src/task_graph.rs))
  cover the versioned node union — `putGraph` refusing extended nodes, joins,
  guards, cancellation regions, the in-flight slots of blocked and deferred
  operations, owed effects and the shared review count; the run layer's
  ([workflow_run_tests.rs](../crates/ah-rest-server/src/workflow_run_tests.rs))
  cover the lowering of every structured node, rounds and carried state,
  unknown items, `until` and carried values, exhausted repeats and run-wide
  iteration, concurrency, duration and token budgets (at admission and during
  execution), the gates, waits on nodes, refusals, preemption, admission
  (kinds and isolation), stored-row integrity and three-valued expressions;
  the store's in [workflow_runs.rs](../crates/ah-local-db/src/workflow_runs.rs).
- [`hosted_script_nodes_run_only_on_executors_with_their_interpreter`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  (GW4) connects two real organization executors whose executions run with
  different interpreters on their `PATH`; a run's Python and shell script
  nodes are each dispatched to and run on the executor with their
  interpreter, a Node.js script node no executor can run is blocked for
  placement, and a registered command's execution there is given its
  operation-bound SDK token at dispatch (never in the durable command), with
  which a run is nested under the run that invoked it — as is a run started
  by the execution of an operation that token creates.
- [`hosted_workflow_run_progress_driver_acts_under_rls`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  (GW4) boots the real hosted server over the converged forced-RLS catalog:
  runs of two organizations (a deadline wait then an event wait, and an event
  wait) reach `succeeded` with no run read — the background login's run scan
  and per-organization signed steps — every instance and operation stays in
  its organization, and one organization's token gets `run_not_found` for the
  other's run. [`test_workflow_runs_signed_request_role_pg`](../crates/ah-rest-server/tests/support/workflow_runs_signed_request.rs)
  drives `WorkflowRunStore` through the real hosted request login: racing
  inserts of one key yield one run, racing `commit_step`s of one revision one
  winner (and only its instances), the run limit holds under 16 concurrent
  starts, another organization reads, steps and plants nothing, and the
  background reader lists only running and blocked runs' scan columns.
  `migrator_forces_tenant_isolation_on_workflow_runs` and
  `migrator_forces_tenant_isolation_on_workflow_node_instances`
  ([platform ah-migrate-hosted migration_pg.rs](../platform/crates/ah-migrate-hosted/tests/migration_pg.rs))
  pin the converged posture and repair drift;
  `hosted_server_refuses_drifted_workflow_runs` and
  `hosted_server_refuses_drifted_workflow_node_instances`
  ([hosted_rls_boot.rs](../crates/ah-rest-server/tests/hosted_rls_boot.rs))
  prove the real-hosted boot refuses each drift.

- [`e2e_gw_builder_validation_and_roundtrip`](../crates/ah-rest-server/tests/gw_builder.rs)
  (GW3) boots a real server and runs a TypeScript builder program
  (`@agent-harbor/workflow-sdk`, from source) and a Python one
  (`agent_harbor.graph`) as processes. Both negotiate the workflow-graph
  contract with the server and build the same graphs: the promotion loop, the
  same loop laid out differently, a graph of nested scopes (a script asset
  pinned from disk, an all-join, a concurrent wait typed by the waited node, a
  condition, a for-each typed by its input, deadline/event/human waits, an
  extension whose payload holds `12.0`, `1e-7` and `0.000001`), a graph of
  scope, cycle, typed-port, unknown-observation,
  constant and type errors, a graph holding closures, a graph of an
  unsupported schema version, and the nested graph against a contract
  without `forEach`. The server's validator re-serializes every written
  `workflow.graph.json` to the same bytes and digest (identical across the two
  languages, numbers included: `12`, `1e-7`, `0.000001`), layouts round-trip through `WorkflowLayout` and moving nodes
  leaves the digest unchanged, every invalid graph gets exactly the SDK's
  diagnostics, closures never reach a document, and changed or missing asset
  bytes are refused.
- [`workflow_graph_fixtures_agree_with_the_canonical_validator`](../crates/ah-rest-api-contract/tests/workflow_graph_fixtures.rs),
  the TypeScript [workflow-graph.test.ts](../js-libs/sdk/tests/workflow-graph.test.ts)
  and the Python [test_workflow_graph.py](../python-libs/agent-harbor-sdk/tests/test_workflow_graph.py)
  run the shared golden fixtures — documents given as JSON text where the
  number tokens matter (`12.0`, `-0`, `1E2`, `8.1499e-21`, `5e-324`, integers
  past 2^53 − 1, `1e21`, `1e300`), each parsed by that language's own reader;
  the Rust run also requires the corpus to produce every diagnostic code a
  document can carry. The TypeScript suite also checks the SDK's SHA-256
  against FIPS 180-4 vectors and that no Node built-in is on the static
  import graph of the SDK's entry point. The builders' own suites
  ([graph.test.ts](../packages/workflow-sdk/tests/graph.test.ts), whose
  `@ts-expect-error` compile-time claims `just test-workflow-sdk` type-checks,
  and [test_graph.py](../python-libs/agent-harbor-sdk/tests/test_graph.py))
  cover closures, cycles, asset pinning (including symlinks and `..` paths
  leading out of the asset root) and layout separation.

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
- [`e2e_gw_script_action_and_wait_recovery`](../crates/ah-rest-server/tests/gw_script_action_wait.rs)
  (GW2) runs read-only and executor replicas over one database, real task
  executors running pinned programs, n8n- and IFTTT-shaped local HTTP
  endpoints, the real feedback API and both SDKs as processes. It verifies
  role-filtered discovery; typed script results, replay without a second run,
  digest and size refusals, failures, schema violations, missing and
  unparsable results, timeouts and cancel; directive-shaped stdout and results
  executing nothing and returning as data; the execution environment
  (workspace, private home, nothing inherited); registered workflow commands
  with their schemas, refusal when unregistered, and refusal of a program
  changed after it was pinned; integration effects with their credential and
  idempotency key, typed non-2xx, unreachable and oversized answers, in-line
  ambiguity, and crash windows recovered by idempotent re-send (by exactly one
  of two racing replicas), by lookup (performed, and not performed then sent)
  or blocked until reconciled (performed, and not performed); deadlines,
  buffered and late events, (conflicting) redelivery, concurrent deliveries
  and waits across replicas consuming each event once, a consumed-but-unrecorded
  event recovered, schema-refused payloads, timeouts, the buffer limit,
  operation waits, and human-response waits including their crash windows,
  cancel and timeout; an executor crash mid-run leaving a non-idempotent
  script blocked until reconciled and an idempotent one retried on a new
  executor; and two executors over one database running each execution once.
  It checks the recoveries a READ performs, with the progress driver turned
  down.
- [`e2e_gw_operation_progress_without_polling`](../crates/ah-rest-server/tests/gw_script_action_wait.rs)
  (GW2) runs the same kinds of replicas with the progress driver on and reads
  no operation, observing each outcome in the database: a deadline fires; an
  event goes to the wait registered first even when a client reads the later
  wait first, and the next event to the later wait; effects a replica left in
  doubt are re-sent under the idempotency key (deduplicated), looked up and
  found performed (not re-sent), or blocked as ambiguous; a timed-out question
  — which carried the wait's expiry — is withdrawn and its late answer refused
  with `409`, while one answered in time succeeds; and an executor crash
  leaves the non-idempotent script blocked and the idempotent one retried to
  success on another executor.
- [`hosted_operation_progress_driver_acts_under_rls_and_refuses_integrations`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  boots the real hosted server over the converged forced-RLS catalog: a
  configuration registering integration actions is refused at boot, `GET /sdk`
  offers only `session` and `wait`, an `integration` request is refused
  before anything is recorded; `session` operations' sub-sessions are placed
  on the organization's connected executor; and, with no operation read, the
  background login's driver fires a deadline, serves two events to two waits in
  registration order, times out an event wait in another organization, and
  withdraws a timed-out question (whose late answer is then refused).
- [`test_task_wait_events_signed_request_role_pg`](../crates/ah-rest-server/tests/support/task_wait_events_signed_request.rs)
  drives the wait-event buffer and the execution lease through the real
  hosted request login on PostgreSQL under forced RLS: racing redeliveries
  buffer one event, the quota holds under a burst, racing waits consume each
  event once and one wait consumes one event, the database serves an event to
  the earliest-registered wait whichever asks first, the purge deletes as the
  request login, a lease renewal survives an older compare-and-swap, and
  another organization reads, consumes, renews and plants nothing.
- `migrator_forces_tenant_isolation_on_task_operations` and
  `migrator_forces_tenant_isolation_on_task_wait_events`
  ([platform ah-migrate-hosted migration_pg.rs](../platform/crates/ah-migrate-hosted/tests/migration_pg.rs))
  prove `ah-migrate` converges both relations to the forced tenant floor with
  their exact request authority and exactly the background login's progress
  policies and column-level SELECT, repairs seeded RLS, policy, column and ACL
  drift, that the real request login cannot reach another organization's
  rows, and that the real background login reads only the scan's columns of
  the rows its policies admit (never an operation document) and writes
  nothing on either relation.
  `hosted_server_refuses_drifted_task_operations` and
  `hosted_server_refuses_drifted_task_wait_events`
  ([hosted_rls_boot.rs](../crates/ah-rest-server/tests/hosted_rls_boot.rs))
  prove the real-hosted boot refuses each drift of that posture.
- [`hosted_operations_run_scripts_and_workflows_on_the_orgs_executor`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  boots the real hosted server with a real executor gateway and real
  organization executors (the production connection handler and command
  worker; capable executors run the production enrollment pool, which builds
  the operation runner from the enrollment's `operations-config`, advertises
  it in its `Hello` and serves the fenced dispatcher over `InVmLocalServices`,
  over mTLS QUIC):
  with only an executor that does not advertise `operations.program`, neither
  kind is offered and a `script` is refused with nothing recorded; with a
  capable one, a script runs there with its input, in the task workspace,
  with a private home and no credential, settling with its typed result;
  directive-shaped stdout is session log data and a directive-shaped result
  string is data; a workflow command the executor's own `operations-config`
  registers is pinned at its advertised digest and runs with its arguments,
  while an unregistered command and a schema-refused input record nothing;
  a cancel stops the program on the executor through `CancelOperation`; and
  once the capable executor is gone, a same-key retry is answered from the
  record while a new script is refused.
- [`hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  crashes an executor mid-run on the same real hosted stack: the lease
  lapses, and with nobody reading the driver blocks the non-idempotent script
  as `effect_ambiguous` (then reconciled) and retries the idempotent one to
  success on another executor as attempt 2.
- [`hosted_operations_never_reach_another_orgs_executor`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  connects a capable executor of another organization: it offers this
  organization no execution kind, its workflow command is `not_registered`
  here (the refusal names only this organization's commands), and no command
  or session of this organization ever reaches it, while each organization's
  scripts run on its own executor.
- [`hosted_operation_gateway_keeps_a_long_runs_claim_alive`](../crates/ah-rest-server/tests/hosted_boot_pg.rs)
  runs a program longer than the gateway's command claim under the
  restricted gateway login: the claim deadline moves forward while it runs,
  and the command is delivered once, runs once and succeeds.
- [`redelivered_execute_operation_never_runs_twice`](../crates/ah-cli/tests/durable_execution_m5.rs)
  drives the executor's fenced dispatch with the production services: a
  redelivered completed `ExecuteOperation` returns the answer its journal
  recorded, and one interrupted by a crash answers `outcome_unknown`;
  neither runs its program again.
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
- [Scheduled Tasks](Scheduled-Tasks.md#planned-changes-visually-defined-graph-workflows-and-executive--ceo-trajectory-reviews) — executing visually defined graph workflows with arbitrary gates on a schedule (including the CEO / Executive trajectory review workflow)
- [Task-Orchestration SDK](Task-Orchestration-SDK.md)
- [Workflow commands](Workflows.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Enabled Practices](Enabled-Practices.md)
- [Implementation campaign](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)
