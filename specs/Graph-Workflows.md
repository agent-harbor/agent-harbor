# Graph Workflows and `--loop=custom`

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed shared workflow operations, graph authoring, and WebUI.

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
invocations, integration actions, observations, and waits. The following names
are proposed, not existing exports:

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
  the same operation; different input under that key is a conflict.
- Persist intent, dispatch, attempts, execution ownership, outputs, and external
  receipts. Expose read/wait/cancel/resume with the same task capability checks.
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

Proposed REST operations under `/api/v1/tasks/{taskId}/operations` support
create, read/list, events, and explicit lifecycle actions. Creation carries the
stable operation key; conflicting requests return `409`. Reuse task-scoped SDK
authorization and ETags for mutations. Add a versioned workflow registry with
validate/publish/read revisions and invoke operations; invocation pins a revision,
input, and resolved [Execution Profile](Execution-Profiles.md) before dispatch.
Return typed errors for schema, asset, placement, policy, and idempotency conflicts. Advertise these capabilities to both SDKs.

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
layout changes do not change execution identity. JSON is the canonical wire and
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

## Related Specifications

- [Trigger Bindings](Trigger-Bindings.md)
- [Task-Orchestration SDK](Task-Orchestration-SDK.md)
- [Workflow commands](Workflows.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Enabled Practices](Enabled-Practices.md)
- [Implementation campaign](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)
