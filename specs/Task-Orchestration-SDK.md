---
title: Task Orchestration SDK
status: Draft
last_updated: 2026-10-12
---

# Task Orchestration SDK

Agent Harbor ships **two** SDKs, both exposing the same REST surface
through ergonomic language wrappers but with different scopes:

| SDK                      | Scope                                                                                                 | Audience                                                                                           |
| ------------------------ | ----------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| **AgentHarborSDK**       | The full REST API surface in [REST-Service/API.md](REST-Service/API.md).                              | External integrators, the WebUI, the CLI, third-party tools, custom agents that need full control. |
| **TaskOrchestrationSDK** | A subset of AgentHarborSDK — only operations needed to orchestrate a _partially pre-configured task_. | The Manager Agent. Wired automatically when the server bootstraps a manager session.               |

This document specifies the **TaskOrchestrationSDK**. The
AgentHarborSDK is documented implicitly by API.md — anything an
external caller can do, the AgentHarborSDK can do, and the language
wrappers (TypeScript at `js-libs/rest-client/`, Python at
`bench/agent_harbor/`) mirror the REST contract one-to-one.

## What the TaskOrchestrationSDK is

The TaskOrchestrationSDK is the surface a **Manager Agent** sees once
it has been spawned. Infrastructure decisions — sandbox profile, which
executors exist, which agents and models are available, runtime type,
output format, LLM provider, delivery strategy — were all made by the
user when they created the task. The Manager Agent does not re-make
those decisions; the server fills them in on every SDK call from the
parent task's configuration.

What the Manager _does_ decide is which of those provisioned resources
a given piece of work needs — a Windows build needs a Windows
executor, a large milestone needs the heavy tier. It expresses that as
a **requirement** and the server places accordingly. See
[Requirements, not resources](#requirements-not-resources); the
distinction between selecting among what exists and reaching for what
does not is what keeps the envelope intact.

What the Manager _does_ need is a focused set of orchestration
primitives: spawn a sub-session of a given role with a prompt, ask for
human feedback, read or write task state, query Agent Memory, run a
semantic search, send a notification through the user's active
channel. The TaskOrchestrationSDK is exactly that set.

The purpose of the narrower surface is the same as the purpose of a
good Unix command: focus and ergonomics. A Manager Agent that has to
remember a sandbox profile, a fleet selector, a runtime version, an
output flavor, _and_ a prompt is a Manager Agent that occasionally
gets one of them wrong. The SDK takes those decisions off the table so
the agent's tool budget is spent on the work that actually depends on
its reasoning: which strategy, which role, what prompt, when to stop.

> **Why two SDKs and not one with a permission flag?** Because the
> wrappers are different. AgentHarborSDK has a `createTask` method
> that takes the full task configuration. TaskOrchestrationSDK has a
> `spawnSession(role, prompt)` method that takes the _role and prompt
> only_. Same underlying HTTP, but the surface a Manager Agent reasons
> about is fundamentally simpler. Mixing them would re-introduce the
> tool-budget problem.

## Where the SDK fits in the system

```
┌────────────────────────────────────────────────────────────────────┐
│                       User (human / WebUI / CLI)                   │
│                                                                    │
│ POST /api/v1/tasks {                                               │
│   prompt, agents[], sandbox, fleet, runtime, output, delivery,     │
│   taskExecutor: "agent-harbor", workspace, llmProvider, …          │
│ }                                                                  │
└────────────────────────────────┬───────────────────────────────────┘
                                 │
                                 ▼
                  ┌──────────────────────────┐
                  │  ah-rest-server +        │
                  │  loop driver bootstrap   │ ◀── reads the task context once
                  └────────────┬─────────────┘     and caches it
                               │
                               ▼
                  ┌──────────────────────────┐
                  │     Manager Agent        │
                  │     (the actual LLM)     │
                  │                          │
                  │  Has access ONLY to the  │
                  │  TaskOrchestrationSDK endpoints     │
                  │  below.                  │
                  └────────────┬─────────────┘
                               │
                               ▼
       ┌──────────────────────────────────────────────────┐
       │              TaskOrchestrationSDK endpoints                 │
       │                                                  │
       │  spawnSession(role, prompt)                      │
       │  pauseSession / resumeSession / stopSession      │
       │  branchSession(moment, prompt)                   │
       │  feedback.ask / queue feedback                   │
       │  readMilestoneFile / appendMilestoneEntry        │
       │  writeLoopState / readLoopState                  │
       │  contextFiles.{list,get,put,append,delete}       │
       │  memory.{search,read,write}                      │
       │  channels.notify(category, body)                 │
       │  ask(prompt, providers, modality)                │
       │  sse.subscribe(sessionId)                        │
       └──────────────────────────────────────────────────┘
                               │
                               ▼ (each call resolves to)
       ┌──────────────────────────────────────────────────┐
       │       Full REST API + filled-in task context     │
       │                                                  │
       │  POST /api/v1/sessions  with agent, sandbox,     │
       │  runtime, output, delivery, llmProvider all      │
       │  copied from the parent task.                    │
       └──────────────────────────────────────────────────┘
```

The Manager Agent never sees `sandbox`, `fleet`, `runtime`, `output`,
`agents[]`, or `delivery`. The server does.

## What the SDK is — and is not

| Concern                                 | Set by        | Visible to Manager?                             |
| --------------------------------------- | ------------- | ----------------------------------------------- |
| Repository / workspace                  | Task creation | Yes (read-only)                                 |
| Agents/models **available** (the set)   | Task creation | No                                              |
| Sandbox profile + limits                | Task creation | No                                              |
| Fleet shape (the executors provisioned) | Task creation | No                                              |
| Runtime type (devcontainer / local)     | Task creation | No                                              |
| Output format / flavor                  | Task creation | No                                              |
| LLM provider URL + API key              | Task creation | No                                              |
| Delivery mode (PR / branch / archive)   | Task creation | No                                              |
| Spend ceiling                           | Task creation | Yes (read-only)                                 |
| Execution **strategy** (planning, …)    | Manager       | Yes                                             |
| Node **requirements** (os, gpu, …)      | Manager       | Yes — selects among the fleet, cannot extend it |
| Node **tier** (cheap / heavy)           | Manager       | Yes — resolves through the task's `agents[]`    |
| Task **graph** (nodes, edges, …)        | Manager       | Yes (read+write)                                |
| Sub-session **role**                    | Manager       | Yes                                             |
| Sub-session **prompt**                  | Manager       | Yes                                             |
| Sub-session **parent / branch point**   | Manager       | Yes                                             |
| Feedback content + question             | Manager       | Yes                                             |
| Milestone file content                  | Manager       | Yes (read+write)                                |
| Agent Memory                            | Manager       | Yes (read+write)                                |

The SDK is intentionally **not** a way for the Manager to escape the
task's infrastructure envelope — but "escape the envelope" means
_reach something the user did not provision_, not _choose among what
they did_. The distinction is load-bearing and easy to get wrong in
the restrictive direction.

A Manager **can** say "this milestone builds an MSI, so it needs a
Windows executor" or "this one is large, so use the heavy tier". If
the task's fleet has a Windows executor, the work lands there; if it
does not, placement fails with the unmet requirement named. If the
task declared one agent, the heavy tier resolves to that agent. Either
way the Manager learns nothing about which hosts or models exist and
cannot add one. See
[Requirements, not resources](#requirements-not-resources).

A Manager **cannot** provision a Windows follower that the task's
fleet does not contain, name a model outside the task's `agents[]`, or
weaken its sandbox. Those decisions belong to the user and live in the
task spec.

A Manager that wants to ask the user "should we add a GPU executor, or
switch to a more expensive model for the next iteration?" _can_ — it
issues a feedback request. If the user agrees, the user (or the
platform) issues a follow-up task with the new config. The Manager
doesn't reconfigure itself.

## Capability surface

Every TaskOrchestrationSDK capability resolves to one or more endpoints on the
full REST API. The SDK either calls those endpoints with a smaller
request body (most fields auto-filled from task context) or wraps
several calls into a single ergonomic operation.

### Session lifecycle

#### `spawnSession`

```
POST /api/v1/tasks/{taskId}/sub-sessions
Body:
  {
    "role": "implementation" | "coordinator" | "reviewer" | "supervisor"
            | "research" | "planning",
    "prompt": "Markdown text",
    "parentSessionIds": [string]?,    // merge edges only; see Who records parentage
    "continuesFrom":    string?,       // for context-window compaction
    "promptPrefix":     string?,       // placed in front of `prompt`; see below
    "labels":           Record<string,string>?,
    "metadata":         object?,       // free-form, surfaced on the session record
    "timeoutMinutes":   number?,
    "outputSchema":     JSONSchema?,   // see Structured results
    "outputRepairAttempts": number?,   // default 2
    "requires":         RequiredFeature[]?,  // see Requirements, not resources
    "tier":             string?,             // resolved through the task's agents[]
    "workingCopy":      "in-place" | "isolated" | "worktree" | "cow-overlay"
                        | "inherit" ?,       // see Working copies of sub-sessions
    "workspace":        SubSessionWorkspace?, // see Where a sub-session works
    "launchSlot":       string?,             // see The task's launch envelope
    "execution":        ExecutionProfileBody? // see The sub-session's execution contract
  }
```

The server constructs the full `CreateSessionRequest` by merging this
body with the parent task's `agents`, `sandbox`, `fleet`, `runtime`,
`output`, `llmProvider`, and `delivery` fields. A body that names no `agent`
runs the agent of the task's **first** session — the oldest by creation time,
which is the session the task was created with — never that of whichever
sub-session the server happens to list first. Returns the
`SessionInfo` shape from [REST-Service/API.md §Get Task Sessions (DAG)](REST-Service/API.md#get-task-sessions-dag).

#### Working copies of sub-sessions

`workingCopy` says how a sub-session's workspace is isolated from its
siblings'. Absent, the session inherits the working-copy mode of the task's
first session — in place for a task that has none, which is what an `ah exec`
workflow run is. Siblings that must not see each other's edits — speculative
research exploring answers that exclude one another
([Design-First-Product-Development.md](Design-First-Product-Development.md)
§ "How a speculation runs") — each ask for their own (`isolated`, `worktree`,
`cow-overlay`); the daemon provisions it when the session starts and holds it
until the session is stopped or cancelled, including after the agent's turn has
ended. That is what makes cancelling a branch release its workspace.

`inherit` continues the session named by `continuesFrom` in the workspace it
holds, and takes over holding it: stopping or cancelling the continuation then
releases the workspace, and stopping or cancelling the predecessor no longer
does. The predecessor must be a session of the same task (`400` otherwise) whose
turn has ended (`409` while it is still running — two live agents in one
working tree is the interference isolation exists to prevent), and `inherit`
without `continuesFrom` is `400`. A workspace is handed over **once**: a second
`inherit` from the same predecessor is `409`, because the first continuation
holds that workspace and may be working in it — the work goes on by continuing
the continuation. The server records the hand-over on the continuation in the
server-owned label `sdk.inheritedWorkspaceFrom`, which a spawner cannot write.
A one-turn session's work is continued this way: the next turn starts where
the last one's files are, not from a fresh copy of the task.

`workingCopy` and `workspace` ([Where a sub-session works](#where-a-sub-session-works))
are mutually exclusive, and a spawn naming both is `400`. They differ in who
owns the tree: a `workingCopy` workspace is held by the daemon and released
with the session that holds it, while a `workspace` one outlives the session —
the loop collects the work committed there and releases it with the cleanup
token on the session record. A loop that discards a direction by cancelling
it asks for `workingCopy`; one that collects each session's tree afterwards
asks for `workspace`.

`role` is required and is the _one_ discriminator the Manager cares
about — it picks the prompt template, the timeout class, and the
post-completion handler on the server side.

`promptPrefix` is placed in front of `prompt`, separated by a blank line,
and that is the whole of what it does. It was called `compactionPrompt`,
and that name claimed a behaviour the server does not have: the handler's
entire treatment of the field is `format!("{prefix}\n\n{prompt}")`
(`crates/ah-rest-server/src/handlers/sdk.rs`), with or without
`continuesFrom` — nothing is compacted, nothing is summarised, and no
context window is consulted. A reader looking for a compaction surface
found this field and concluded one existed. **There is no compaction
surface on `spawnSession`;** the compaction a continuation performs is
`sdk.requestCompaction` plus `continuesFrom`, and `promptPrefix` is how
the continuation's reconstruction text is carried, not what performs it.
The old spelling stays accepted on the wire so an older client is not
broken by the rename.

#### Where a sub-session works

`workspace` is absent for a sub-session that works in the task's own
workspace. Otherwise it is one of:

- `{ "workingCopy": "worktree" | "cow-overlay" | "isolated",
"fsSnapshots"?, "branch"? }` — the daemon provisions a workspace of the
  session's own when it starts, through the same `ah branch create` path a
  task created with `--working-copy` gets. The session record then names it
  in server-owned `ah.workspace.*` labels (`state`, `path`, `workingCopy`,
  `provider`, `taskBranch`, `baseCommit`, `cleanupToken`), so a loop learns
  where its agent works — and how to release the tree — from the server.
- `{ "sameAs": "<session id>" }` — the workspace another sub-session of the
  SAME task was provisioned, once it is ready (a continuation working on its
  predecessor's tree). It does not inherit the predecessor's cleanup token.
  Membership is checked first and nothing else is looked up: a session of
  another task — or another tenant — is refused with exactly the answer an id
  that does not exist gets.
- `{ "path": "<absolute path>" }` — accepted only when the canonicalized path
  is exactly the root of a **linked** worktree of the task's repository, as
  `git worktree list` reports it (the coordinator worktree `ah review merge
--loop smart` hands its conflict resolver). A subdirectory of a worktree,
  the repository's main checkout, another repository and anything else on
  the host are refused; the executor checks the path again right before it
  launches the session.

#### The task's launch envelope

A workflow task (`ah exec`, `ah review`) has no session of its own for a
sub-session to inherit sandbox, home isolation or account from, so its
creator declares them once: `CreateTaskRequest.subSessionLaunch`, a typed
`SubSessionLaunchEnvelope` (sandbox and `sandboxType` — `local`,
`devcontainer` or `vm` — the `--allow-*` switches, VM selectors, starting
point, `homeIsolation`, the two launcher-entry flags `--cloud` /
`--no-auto-update`, a default `account`, per-reviewer `slots` with an account
and workspace-relative `collectOutputFiles`, and the `supervisor` channel).
Every value is validated as a plain launcher value — never readable as a
flag, no control characters — and a multi-tenant deployment refuses the
field from a tenant, like a tenant-supplied ACP launch command.

The envelope is stored on the task row (`tasks.sub_session_launch`) and the
executor renders each session's launch from that stored copy **every time it
launches a session of the task**: so it survives a daemon restart, and it
applies to every session of the task — a spawn that names no `launchSlot`
gets the envelope's task-wide flags and its default account, never the
launcher defaults. `launchSlot` only selects one of the creator's slots; a
slot the envelope does not declare is refused at spawn and again at launch,
and a session that names a slot its task no longer has an envelope for is
refused rather than launched with defaults. A session launched under an
envelope is not delegated to a remote executor (which has no copy of it), and
its environment keeps only its own agent's credential variables: every other
provider key and token the daemon inherited from whoever started it
(`GITHUB_TOKEN`, `OPENAI_API_KEY`, …) is removed
(`ah_agents::llm_credentials::unrelated_credential_env_vars`).

#### A task with limits of its own

A task's **limits** are the hidden paths (`sandbox.blacklist-paths`), the
read-only paths (`sandbox.ro-paths`, `sandbox.read-only-workspace`) and the
tool allow-list (`allowedTools`) it was created with. Work that would run
without one of them is refused with `400`, naming it, and stores no session:

- a sub-session, a task-graph node (the node fails), an operation's session
  (the operation fails), an `ask` and a branch started with the task's token
  are refused in every task that has a limit, also in a task that starts no
  agent itself (`ah exec`, `ah review`);
- a session added with `POST /api/v1/sessions` and `task_id` is refused in such
  a task. In every task it is refused when its `workspace_path` is outside the
  task's workspace;
- a VM or devcontainer session launched with `POST /api/v1/vm-sessions/launch`
  and `task_id` is refused in such a task;
- a continuation launched on an executor is refused when its source's task has
  a limit, or the task of a session the source comes from. Those are the
  sessions it continues and, above an imported one, every session the server
  records it as descending from; one of these above an import that was deleted
  is refused like a limit;
- a person's branch, a launch, a resume and a relaunch run under what the
  stored session records, and are refused when that lacks a limit the task was
  created with. A stored session without a task, such as a registered
  continuation or an imported session, is refused when what it records lacks a
  limit of the task of a session it comes from, found as for a continuation. A
  resume and a message to a dormant session are refused with `409`; the
  session's status stays what it was, and the message is recorded as rejected.

The limits are read from the task's execution contract, which outlives the
task's sessions, and for new work also from every stored session of the task. A
stored sandbox that cannot be read is refused like a limit. One check decides
all of them (`ah-rest-server`, `task_limits`).

#### The sub-session's execution contract

✓ (WA5) A task admitted under an [execution contract](Execution-Profiles.md#admission)
admits each sub-session under its own contract, **narrowed from the
task's** and persisted before the session is published to the executor:
`execution` may narrow repositories, capabilities and credential references
within the task's grants, carve a budget out of what remains of the task's,
shorten `max-runtime`, and add executor requirements (as `requires` does);
anything wider, or a change to an envelope field (`workspace`, `sandbox`,
`sandbox-profile`, `sub-sessions`, …), is `422 admission_refused` with one
field-level diagnostic per field (`widens-parent`, `exceeds-parent-budget`,
`exceeds-parent-runtime`), and no session is created. Under a contract the
launch envelope is the contract's `sub-sessions` field: `launchSlot` is
resolved against it, and the slot's settings are recorded in the
sub-session's contract (`launchSlot`). The contract is read back with
`GET /api/v1/sessions/{id}/execution-contract`; a durable session operation
records the contract its session launched under (`executionContract`).

**`ah.launch.*` and `ah.workspace.*` are written only by the server.** The
session record carries only `ah.launch.slot`, and a session branch's child
`ah.launch.resume` (the native session its branch seeded, which the executor
resumes; see [Agent Time Travel](Agent-Time-Travel.md)) — no launcher flag and
no environment is stored in a label map. A request that names any of these
labels is refused with `400` on every route that creates a session
(`POST /tasks`, `POST /sessions`, `spawnSession`); a branch drops its
parent's `ah.workspace.*` (the child works in a copy of its own, and the
parent's cleanup token would release the parent's tree) and its parent's
`ah.launch.resume`, and keeps its parent's `ah.launch.slot` (the fork
continues the parent's conversation under the same account).

#### Who records parentage

**Parentage is set by the spawn helper, never by the caller.** A call
site that has to remember to pass `parentSessionIds` is a call site that
will forget, and that is not hypothetical: the field was read by the
handler from the day it was added and set by no `ah-lib` caller at all,
so every fan-out through `runSession` / `runSessionsConcurrently` —
`research`, `spec`, `plan`, `implement`, `design` and
`milestone-execution` — created sessions with no recorded parent, and a
supervising agent asking what a run fanned out into was told "nothing"
for a fan-out of six.

The three rules a helper must satisfy, and which the next helper added
to this SDK inherits rather than re-litigates:

1. **The spawner's edge is the helper's.** The enclosing session is
   resolved in exactly one place — `ah-lib/loops/spawn-parentage.ts` for
   the TypeScript loops, `ah_local_db::SpawnParentage` for the Rust
   registrars — and applied to every request that passes through the
   spawn helper. No call site opts in and no call site can opt out.
2. **A spawn from outside any session is parentless by construction.**
   "Nothing is spawning this" is a _value_ (`SpawnOrigin.detached`,
   `SpawnParentage::Detached`), not an unset environment variable read as
   "root". An id that is blank or absent is a detached spawn, decided,
   not inherited.
3. **Depth is not capped at one.** The spawner is whoever is running,
   not whoever started the campaign, so a sub-session that itself spawns
   records _itself_ and the handler stores the chain verbatim. A ledger
   that re-parents grandchildren to the root reports a depth-two fan-out
   as a wide depth-one one — which is how two agents came to share one
   workspace clone while the ledger held three sessions.

What a caller may legitimately put in `parentSessionIds` is therefore
only a **merge edge**: a dependency the helper cannot know about, such
as the supervisor in §"Loop driver patterns" naming every reviewer whose
verdict it must read. Those are unioned with the spawner's edge rather
than replacing it.

### Structured results

A sub-session's useful output is rarely its transcript. A reviewer
produces a verdict, a triage pass produces a list of findings, a
research session produces a set of claims with sources. Without a
declared shape the Manager has to parse that back out of free text —
and a Manager that parses free text is a Manager that eventually
mis-parses it, silently, in the direction that lets the loop proceed.

Two capabilities close that. They are deliberately the _same_
mechanism seen from the two ends of a session.

#### `submitResult`

```
POST /api/v1/sessions/{id}/result
Body: any JSON
→ 200 { accepted: true }
→ 422 { accepted: false, errors: [{ path, message }], attemptsRemaining: number }
```

The **callee's** end. A session declares what it produced. If the
session was spawned with an `outputSchema`, the server validates the
body against it **synchronously** and a failure comes back to the
still-running session as a `422` carrying the concrete validation
errors. The agent gets to fix its own output in the context that
produced it, which is both cheaper and more likely to work than
spawning a repair session that has to reconstruct why the shape was
wrong in the first place.

Retries are bounded by `outputRepairAttempts` (default 2). When they
are exhausted the session terminates with status `failed` and reason
`output_schema_unsatisfied` — **not** `succeeded` with a missing
result. This distinction is load-bearing: see
[Failure semantics](#failure-semantics).

`submitResult` is **not** role-gated. It writes only the calling
session's own record, so a prompt-injected implementer can lie about
its own result — which it could already do in prose — but cannot
touch another session's. A token whose [session claim](#authentication-and-scope)
names a session submits that session's result only; for any other
session of its task the answer is `403 Forbidden` (approval: pending).
A token without the claim, such as the task Manager's, is unchanged.

#### Reading a result

`SessionInfo` gains a `result` field: the validated value, or `null`
if the session has not submitted one or did not succeed. The Manager
reads it through `readTaskSessions` or the value returned by
`awaitSession`. There is no separate endpoint.

#### `ask` with a schema

The same idea one level down, where it is cheapest to enforce:

```typescript
const triage = await sdk.ask('Classify this failure.', {
  service: 'claude',
  schema: {
    type: 'object',
    required: ['category', 'confidence'],
    properties: {
      category: { enum: ['flake', 'regression', 'infra'] },
      confidence: { type: 'number', minimum: 0, maximum: 1 },
    },
  },
});
triage.results[0].value.category; // typed, validated
```

When `schema` is present the server states the shape to the provider,
**validates the answer server-side**, and on a mismatch re-asks once
with the validator's own errors quoted back, within a bounded budget.
A provider that still cannot comply comes back as a result carrying
`error`, consistent with the existing fan-out contract: three of four
providers answering in-shape is still a success, and the caller can
see which one could not.

> **Why not a native structured-output mode** — a forced tool call, a
> `response_format` constraint, a grammar? Because that presupposes the
> server holds a provider **API client** where such a thing is a request
> field, and `ask` deliberately holds none. It fans out through browser
> chat sessions and agent CLIs, which is what lets an ask spend a
> browser subscription instead of a metered key, and is the same
> property that keeps every credential invisible to loop code
> ([Asking a model](#asking-a-model)). Asking a chat window for a
> grammar is asking the seam for something it structurally cannot have.
>
> What this costs is a higher failure rate, not a weaker contract: the
> caller still either gets a value that validated against its schema or
> an `error` saying which provider could not produce one. Nothing
> unvalidated is ever returned. Should `ask` one day grow a direct-API
> transport, that transport should use the native mechanism — the
> validation stays either way, because a provider's own conformance
> guarantee is not a reason to skip checking.

The schema **never** widens what `ask` can reach. It constrains the
answer's shape and nothing else — no provider selection, no
credential, no endpoint. It is a parsing contract, not a capability.

#### `pauseSession` / `resumeSession` / `stopSession` / `cancelSession`

Thin wrappers over the existing per-session lifecycle endpoints. Same
shape as the REST endpoints. Listed here so the SDK is complete; no
parameter reduction needed because the per-session calls don't take
infrastructure knobs.

#### `branchSession`

```
POST /api/v1/sessions/{id}/branch
Body:
  {
    "moment_id": string,    // a moment id from the session timeline
    "prompt":    string,
    "role":      string?    // defaults to the source session's role
  }
```

Creates a new branch from a specific moment in an existing session.
Snapshot, fleet, sandbox etc. are inherited from the source session.
Backs the WebUI's click-to-branch and edit-to-branch features but
also lets the Manager fork its own execution (e.g. "try two
implementation strategies in parallel from the same review point").
Through the SDK it is a role-gated capability
([Authentication and scope](#authentication-and-scope)): an
implementer or reviewer session cannot branch itself or another session of
its task.

In a hosted deployment the inherited fleet is the source session's
executor: that executor forks the snapshot it holds into the branch's
workspace and the branch runs there, never on the hosted server, carrying the
source session's conversation by prompt replay
([Hosted-Tenant-Isolation.md §Branches](Hosted-Tenant-Isolation.md#branches)).

#### `subscribeEvents`

The Manager subscribes to the SSE stream for any of its sub-sessions
to drive iteration. Same endpoint as the full API
(`GET /api/v1/sessions/{id}/events`); the SDK provides an iterator
abstraction in the language wrappers.

#### `readSession`

Reads the durable session resource after an event stream closes. A final
turn notification is not sufficient evidence that the session's recorder and
lifecycle status have been persisted; this call returns the authoritative
`status` from `GET /api/v1/sessions/{id}`. The session must belong to the task
scoped by the SDK token. The task binding is established before a spawned
sub-session becomes executable and is immutable through ordinary lifecycle
updates; status, recorder, or executor updates must not detach the session from
that task. The server may use its own pre-persistence admission record to
preserve the binding during cache-before-database creation, but client-provided
lineage is never authorization evidence. A token for another task remains
forbidden even when sessions share a workspace or parent relationship.

### Task state

#### `readTask` / `readTaskSessions` / `readMilestones`

Three read-only convenience calls over the existing endpoints. They
give the Manager its situational awareness on every wake-up.

#### `readLoopState` / `writeLoopState`

Loop state is the Manager's own scratchpad — the iteration counter,
the chosen execution strategy, the last reviewer set, anything else
the Manager wants to remember across its (stateless) sessions. It is
persisted to `.ah/loop-state/loop-state.json` in the workspace.

```
GET /api/v1/tasks/{taskId}/loop-state
→ 200 { stateJson: any, etag: string }

PUT /api/v1/tasks/{taskId}/loop-state
Headers: If-Match: "<etag>"
Body: any JSON
→ 200 { etag: string }
```

Optimistic concurrency via `If-Match` keeps two concurrently-firing
Manager invocations from clobbering each other.

#### `appendMilestoneEntry`

```
POST /api/v1/tasks/{taskId}/milestones/append
Body:
  {
    "type": "deliverable_marked_done" | "milestone_started" | "milestone_completed"
          | "manager_note" | "supervisor_decision",
    "milestoneId": string,
    "payload":     object
  }
```

A typed append-only operation on the `.milestones.org` file (parsed
and re-emitted by the server, preserving formatting). Cheaper and
safer than fetching the whole file, mutating it in the Manager's
context window, and writing it back.

☐ A `milestone_started` payload carries `base`, the commit the milestone's work
starts from. Loops pass it to the completion gate as `--diff-base`, which checks the
milestone's review record against the diff since then
([Milestones-Files.md → What the gates enforce](Milestones-Files.md#what-the-gates-enforce)).

**Privileged entry types are role-gated.** Entries of type
`supervisor_decision`, `milestone_completed`, `milestone_started`, and
`manager_note` are authoritative loop-driver signals and may be appended
**only** by a `manager`/`supervisor` role (enforced at both the supervisor
and API layers — see [Authentication and scope](#authentication-and-scope));
implementation/reviewer sub-sessions may append only
`deliverable_marked_done` and localized notes. This prevents a
prompt-injected implementer from forging a human/supervisor approval.

**`milestone_completed` follows the completion gate, never replaces it.**
Every orchestrator closes a milestone through `ah milestone complete`
([Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)), so the
append accepts `milestone_completed` only for a milestone whose file records
`:status: completed`, which only that gate sets. Otherwise it answers `409`
`milestone-not-completed`, naming the gate, and appends nothing. A user's or
supervisor's approval to merge is a `supervisor_decision`; it does not
complete the milestone.

### Context files

The Manager has full access to the [Context Files API](REST-Service/API.md#task-context-files).
This is where the user-instruction inbox lives, and where loop drivers
write their curated backlog, dispatcher prompt template, learned
context cache, and process observations. Spelled out here for
completeness; the calls are identical to the full REST API because the
context-files surface is already auth-scoped and free of
infrastructure knobs:

- `contextFiles.list(taskId)`
- `contextFiles.get(taskId, name)`
- `contextFiles.put(taskId, name, content, etag?)`
- `contextFiles.append(taskId, name, text)`
- `contextFiles.delete(taskId, name)`

### Feedback

The Manager uses the [Agent Feedback Subsystem](Agent-Feedback.md) to
solicit human input. The SDK exposes:

- `feedback.ask(request)` — blocking; returns the user's response.
- `feedback.queue(request)` — non-blocking; returns a request id the
  Manager can check later.
- `feedback.get(feedbackId)` — read current state.
- `feedback.withdraw(feedbackId)` — cancel a still-pending request.
- `feedback.explore(feedbackId, exploration)` — record the speculative
  exploration of an `options` request's candidate answers: which answers are
  being researched, the session exploring each, the bound in force, and what
  the answer did to them
  ([Agent-Feedback.md](Agent-Feedback.md) § "Speculative exploration").

The request body is unchanged from the REST contract (`type`,
`question`, `attachments`, `options`, `contentDir`, `timeout`); the
SDK wrappers handle content uploads automatically when `contentDir`
points at a local directory the agent has prepared.

### Agent Memory

Per [Manager-Agent.md §Session Lifecycle](Manager-Agent.md#session-lifecycle),
the Manager loads memory files in its CONTEXT RECONSTRUCTION phase and
appends new entries in its PERSIST phase. The SDK gives it:

- `memory.search(query, limit?)` — semantic-index-backed search across
  the workspace's `.ah/memory/` tree. Returns ranked matches with
  filename, snippet, score.
- `memory.read(filename)` — full file contents.
- `memory.write(filename, content)` — atomic write. Filenames must
  match `^[a-z0-9][a-z0-9\-]{0,62}\.md$`.
- `memory.append(filename, entry)` — append a new section to an
  existing memory file.

The server enforces a per-file size cap (1 MiB) and a per-workspace
cap (50 MiB) — Manager Agents that try to use memory as a paste-bin
trip a `413` and have to summarize.

### Semantic search

Already exposed on the full API at `POST /api/v1/semantic-search`.
M19 does not expose it through the TaskOrchestrationSDK because the
full endpoint accepts a caller-provided workspace path. The manager
SDK's implemented search surface is `memory.search`, which inherits
the task workspace and cannot be pointed at another task.

### Communication channels

```
POST /api/v1/manager/notifications
Body:
  {
    "category": "status" | "completion" | "blocker" | "info",
    "urgency":  "low" | "medium" | "high",
    "title":    string,
    "body":     string,
    "links":    Array<{ label: string, href: string }>?
  }
```

Sends a notification through the user's currently-active communication
channel (Slack, Telegram, voice, …) per their notification preferences
(see [Communication-Channels.md](Communication-Channels.md)). The
Manager does not pick a channel — the server does, based on user
presence at send time.

### A loop decision from the Manager

FM4, decided 2026-12-21 under Shared Design Principle 14, _Single Contract
Ownership, Pragmatic Spec–Implementation Co-Evolution, and Familiar
Conventions_: the route's contract is API.md's, and this client reads it.

```
POST /api/v1/manager/loop-decisions
Body:
  {
    "situation": "heartbeat-decision" | "answer-implementer-question",
    "prompt":    string,
    "loop":      { "plan": string, "milestone": string, "iteration": number }
  }
GET  /api/v1/manager/loop-decisions/{id}?wait=<0..30>
```

`manager.loopDecision(request, { timeoutMs })` hands a `--loop smart`
decision point to the server's Manager, which processes it as an event fork
seeded from the journal ([API.md → Ask the Manager for a Loop Decision](REST-Service/API.md#ask-the-manager-for-a-loop-decision)):
it posts the decision, then reads it back with
`GET /api/v1/manager/loop-decisions/{id}?wait=…` until it is no longer
`running` or `timeoutMs` (default 30 minutes) passes. It resolves to `{ kind: "decided", reply }`,
or to `{ kind: "no-manager", detail }` when the server runs no Manager, which
is the loop's cue to decide with its stateless supervisor, or to
`{ kind: "not-permitted", detail }` on `403 manager_not_permitted`, the same cue,
when the token acts for a person whose organization role may not use the
Manager ([The role claim](#authentication-and-scope)). A `failed` decision, a
timeout and every other refusal, any other `401` or `403` included, throw.
Only an orchestrating role (`manager`, `supervisor`) may call it, and not a
token issued to an operation's execution.

### Asking a model

```
POST /api/v1/ask
Body:
  {
    "prompt":      string,
    "service":     string?,   // one chat service
    "all":         boolean?,  // every online service with a profile
    "withAgents":  boolean?,
    "onlyAgents":  boolean?,
    "include":     string[]?,
    "exclude":     string[]?,
    "allowLogin":  boolean?,
    "model":       string?,
    "browserProfile": string?,
    "timeoutSeconds": number?,
    "stream":      boolean?,
    "modality":    "instant" | "deep-think" | "deep-research"?,
    "incognito":   boolean?,
    "schema":      JSONSchema?   // see Structured results
  }
Returns:
  { "results": AskProviderResult[], "asksSpent": number, "askLimit": number }
```

Fans out to the selected providers and returns one record per provider,
in the shape `ah ask --json` prints. A provider that failed comes back
as a result carrying `error`; a fan-out where three of four answered is
a success, so callers can report _which_ provider went down rather than
just "no answer". A non-2xx means the ask could not be attempted at all.

This is the primitive the [spec](Spec-Writing.md), plan and research
loops in `ah-lib/` are built on, and the reason they can be overridden
safely: the caller names providers and a modality, and **nothing else**.
Provider discovery, browser profiles, login acquisition and the LLM
endpoint a local agent CLI is pinned at are resolved server-side, so no
provider credential is ever visible to loop code. The server maps its
configured `execution.default_llm_provider_url` onto each agent's own
base-URL environment variable, exactly as it does for a spawned session.

**Not task-scoped**, unlike most of this SDK. An ask belongs to no
task's workspace, reads no task state and writes none, so it sits at the
top level beside `GET /sdk` and `POST /manager/notifications` rather
than under `/tasks/{tid}`. There is consequently no path id to check the
token against: the endpoint authorizes on the token's validity alone —
signature, `sdk` scope, tenant, and a non-terminal task. That is stated
explicitly because `ask` is the one capability that spends real money on
the caller's behalf.

**Attributed to the calling session when it is identifiable.** When the
token carries a [session claim](#authentication-and-scope) naming a session
of its task in its tenant, a `deep-research` ask (the default modality)
records one `SessionDeepResearchCompleted` event per provider whose brief
completed in that session's event stream, as `ah ask --deep-research` does
inside a recorded session ([Public Telemetry Badges](Public-Telemetry-Badges.md),
"Deep research briefs"). A token without the claim, a claim the re-check
refuses, and an `instant` or `deep-think` ask record nothing. Attribution is
best effort and never changes the response.

**Not role-gated**, also unlike `spawnSession` / `channels.notify` /
`writeLoopState`. Those are gated because a prompt-injected implementer
could fan out work or spoof the user's channel; `ask` can do neither,
and reviewers, triage passes and consolidation sub-agents all
legitimately need it — gating it would only push loop authors into
laundering asks through a manager session. The spend exposure a role
gate would have covered is bounded per task instead: every ask is
counted against its task, `429` once the ceiling is reached, and
`asksSpent` / `askLimit` come back on every response so a long campaign
sees the ceiling approaching rather than hitting it mid-round. One
task's runaway loop never silences another's.

This is the _outbound_ counterpart to a feedback request. Use a
notification when no response is needed; use feedback when one is.

### Spend budget

`askLimit` / `asksSpent` above are the first instance of a more general
need. A long-horizon campaign spends on two things — asks and
sub-session tokens — and a Manager that cannot see the ceiling has
exactly two behaviors available to it: stop far too early, or run
into a `429` in the middle of a review round and lose the round.

```
GET /api/v1/tasks/{taskId}/budget
→ 200 {
    "unit":       "usd" | "tokens",
    "total":      number | null,     // null = uncapped
    "spent":      number,
    "remaining":  number | null,     // null = uncapped (see below)
    "reserved":   number,            // admitted-but-unfinished work
    "breakdown":  { "asks": number, "sessions": number },
    "unpricedSessions": number       // usd only; omitted when 0
  }
```

The response also carries the hierarchical spend status beside these
fields: `scopes`, `warning` and `cache`, defined in
[Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md) §"Boundary 2"
(item 2). The fields above describe the task's own ceiling only.

`remaining` is `null` when `total` is — the uncapped case is spelled the
same way in both fields, so a client tests one encoding rather than two.
(JSON has no `Infinity` literal; a serializer handed `+∞` emits `null`
anyway, so writing it as `null` is describing what actually goes on the
wire rather than choosing a different representation.)

A refusal carries `reserved` and `available` (`remaining - reserved`)
beside the `{ remaining, required }` the rule above names: a Manager
told only "you have 60k remaining" cannot work out why 40k of work was
refused. It also carries `"error": "budget_exhausted"`, which is the
only safe way to tell a spend refusal from the ask-COUNT ceiling — both
are `429`, and they call for different responses ("ask the user to raise
the ceiling" versus "this loop is looping").

Exposed as `sdk.budget()`. Two rules make it useful rather than
decorative:

**The ceiling is set at task creation and the Manager cannot raise
it.** This follows directly from
[What the SDK is — and is not](#what-the-sdk-is--and-is-not): spend is
an infrastructure decision, like the fleet or the model. A Manager
that wants more asks the user for it through `feedback.ask`, and the
user issues the increase. There is no SDK call that writes the budget.

It is declared as a typed field on the create-task body, not as a label:

```
POST /api/v1/tasks
{ ..., "budget": { "total": 250000, "unit": "tokens" } }
```

`unit` defaults to `tokens` and `total` is required — the ceiling is the
number, not the unit. Both the object and the daemon's own `agentHarbor.*`
label namespace refuse a key they do not recognise, and so does a
top-level field name that was aiming at `budget` and missed. That
strictness is the point rather than pedantry: a label map has no schema,
so a misspelled key that was ignored would give the caller a `201` and an
**uncapped** task, and nothing downstream could tell — from admission's
point of view an uncapped task is simply a task with no ceiling. A
ceiling that cannot be read refuses the task; it never silently removes
it.

"There is no such call" is not enforcement on its own — an absent route
is a thing a later author adds without noticing what it means — so the
rule is stated three times where work is created: the SDK allowlist
admits `GET /budget` and refuses every write verb; `spawnSession`
refuses a sub-session that carries a budget label; and `budget` sits
beside `agent`, `model` and `executor` in the graph's forbidden node
fields. The second matters as much as the first, because the daemon
stamps the validated ceiling onto the task's own session labels — that
is how it survives a restart without a second store, and it is why a
spawn label that escaped refusal would genuinely raise the budget
rather than merely being ignored.

**Admission is checked before work starts, not after.** `spawnSession`
and `ask` both consult `remaining - reserved` and return `429` with
`{ remaining, required }` when the work would not fit. A session that
is admitted is admitted for its whole reservation, so the failure mode
is "the next thing did not start" rather than "the thing that was
running got killed halfway" — a half-finished implementation session
is worse than no session, because someone has to work out which half.

`reserved` exists because sub-session spend is only known when the
session ends. The scheduler reserves a per-role estimate on admission
and settles the difference on completion. An operation's execution
session (the `script` and `workflow` roles of
[Graph Workflows](Graph-Workflows.md)) runs a program, never a model: its
estimate is zero in either unit and is never priced, so it is admitted
while `remaining - reserved` is not negative and the task reports no
`unpricedSessions`, and it is charged only what its own log measures.

**A `usd` ceiling is enforced from the versioned price table** (EP14,
`crates/ah-llm-cost/data/price-table.toml`; see
[LLM Request Capture](LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)).
A session's spend is the cost of each captured `LlmRequest` at that table's
rates for its model, with cache reads and cache writes by lifetime tier. A
`turn_complete`, which names no model, and a captured request whose model is
not recorded are priced at the session's model; a request on a model the table
does not price is never re-priced at the session's model. The
reservation is the role's token estimate priced at the session's model: 90% at
the base (uncached) input rate and 10% at the output rate. Nothing is ever priced
at an invented rate:

- a task whose agents run a model the table does not price is refused at
  creation (`400`), because an agent alias such as `sonnet` resolves to
  different models in different agent versions;
- a sub-session or branched session on such a model is refused admission
  (`400` naming the model and the table version), not deferred, because no
  amount of headroom bounds its cost;
- an `ask` is refused under a `usd` ceiling, because it runs on no model the
  table prices and reports no token usage;
- if a session nevertheless records usage that no row prices, `GET /budget`
  reports `unpricedSessions`, and the task admits nothing more.

Admission is serialized per task, so two concurrent `spawnSession` calls
against a ceiling with room for one admit exactly one and the other takes
the `429`, whichever server process receives them. On PostgreSQL the
serialization is the database's: before admission reads the spend and
reservations, it opens a transaction that takes the task's admission lock
(a transaction-scoped advisory lock keyed by the task), and it keeps that
transaction open until the admitted sub-session, which holds the
reservation, is committed. The reads and the sub-session's record run in
their own transactions while the lock is held, so the next admission, in
any process, reads after that record exists. Every process serving the
task therefore admits against the same committed state. SQLite serves one
server process ([Durable-Execution-State-and-HA.md § 9](Durable-Execution-State-and-HA.md#9-how-the-gates-run-local-multi-node-cell-harness)),
and that process's in-process admission lock serializes it; its writer lock
cannot be held across an admission, which writes on other connections
before the sub-session is recorded. Two server processes over one SQLite
file are not a supported deployment. Nothing in flight is ever killed to
make room.

**Admitted work stays under the ceiling.** A reservation is an estimate, so
admission alone does not bound what an admitted session spends. Every model
request of the task's sessions passes the proxies' turn gate
([Spend-Circuit-Breakers.md §"Boundary 1"](Spend-Circuit-Breakers.md#boundary-1-llm-api-proxy-and-ah-active-proxy-turn-gate)),
which counts the task's ceiling as one of the request's scopes and bounds
what concurrent turns can overshoot it: once the task's spend reaches
`total`, a session's next request is not sent, its current turn having
completed, and the session parks in `PausedByBudget` until the user raises
the ceiling.

### Context budget hints

Two helpers that have no REST analogue — they live entirely in the
language wrappers but are documented here because the Manager treats
them as part of its tool surface:

- `sdk.contextBudget()` — returns
  `{ totalTokens, usedTokens, remainingTokens }` for the current
  Manager session. Used by the Manager to decide whether it has room
  to read another memory file or whether it should compact.
- `sdk.requestCompaction(reason)` — flags the current session for
  compaction at the next natural break. The loop driver picks it up,
  spawns a continuation session with a `continuesFrom` and a
  `promptPrefix` carrying the reconstruction text, and terminates the
  current one. The prefix does not perform the compaction — see
  §`spawnSession`.

## Authentication and scope

When the server launches a Manager Agent it issues a **task-scoped
credential** that:

- Carries the `taskId` as a claim.
- **Carries the owning `org_id` (tenant) as a claim** (see the multi-tenant note
  below) — the API middleware `SET LOCAL ah.org_id` to this claim before any query.
- Is accepted only on the SDK endpoints listed above.
- Expires when the task reaches a terminal status.
- Cannot be used to read other tasks or to call any endpoint outside
  the SDK list (sandbox/fleet/runtime endpoints, admin endpoints,
  onboarding endpoints, user preferences, billing).

The credential is exposed to the agent process **without placing a usable
bearer token in the agent's own readable environment** — a plaintext
`AH_SDK_TOKEN` env var would be **ambient authority** an LLM-driven agent
could be prompt-injected into reading (`env`) and exfiltrating, and because
a plain bearer has **no sender constraint** a thief could replay it from the
public internet to spawn sub-sessions, spoof `channels.notify`, or drive
`feedback.ask`. Instead, for any agent that is prompt-injectable (all
third-party-BYOS sessions, and by default all sessions), the SDK is reached
through **one of**:

- **A local domain socket brokered by a non-LLM supervisor** (the
  `ah` enrollment/executor daemon): the agent connects to a UNIX socket
  (`AH_SDK_SOCK`); the daemon authenticates the peer via OS **`SO_PEERCRED`**
  (uid/pid), attaches the task/tenant identity server-side, and proxies to
  the platform. No token lives in agent-readable memory or env; stealing the
  socket path grants nothing off-host.
- **Or a sender-constrained (DPoP/mTLS) SDK token whose private key is held
  by that out-of-process supervisor**, which signs each SDK request on the
  agent's behalf. The agent never holds a replayable bearer.

Language wrappers pick up `AH_SDK_SOCK` (or the supervisor endpoint)
automatically. A raw bearer in `AH_SDK_TOKEN` is permitted **only** for a
fully-trusted, non-third-party local context and is never used for a
third-party-reachable agent.

**The session claim.** A token the server mints for the launch of one
specific session also carries that session's id as the optional signed claim
`sessionId` (a JWT string claim beside `taskId`, covered by the token's HS256
signature like every other claim). Exactly three launches add it: the
`AgentHarbor` and `ManagerHarness` task executor launches, whose token names
the startup anchor session the executor runs as (the session its sub-sessions
name as their parent), and the dispatch of a placed manager-harness session,
whose token names that session. Every other token
carries none: the one `POST /tasks/{id}/sdk-token` returns (an `ah exec`
workflow loop runs in no session), and an operation execution's token. The
claim widens no scope; a token without it, including every token minted before
it existed, verifies exactly as before. With it,
[`submitResult`](#submitresult) writes only the claimed session's result
(approval: pending).
[`POST /api/v1/ask`](#asking-a-model) reads it to attribute a completed
deep-research ask to the claimed session. Before doing so the server re-checks
that the claimed session is a session of the token's `taskId` in the token's
tenant (the signed claim is not trusted alone); when it is not, nothing is
attributed and the ask proceeds unchanged.

**The role claim.** A token minted for a person also carries that person's
organization role (`owner`, `admin`, `operator`, `member`, …) as the optional
signed claim `orgRole`, covered by the token's HS256 signature like every other
claim, so a holder can neither add nor raise it. The role is the
authenticated principal's as the minting request carried it, never a value
the request names: the REST caller's for the token
`POST /tasks/{id}/sdk-token` returns, and the task creator's for the token a
task executor launch (`AgentHarbor`, `ManagerHarness`) is given. Every other
token carries none: an operation execution's (it acts with its operation's
authority), a placed manager-harness session's dispatch, an admitted sub-session's, a
launch that acts for no person, and every token minted before the claim existed. Minting stays
open to every member of the tenant and the claim widens no scope. Its one
reader is
[`POST /api/v1/manager/loop-decisions`](REST-Service/API.md#ask-the-manager-for-a-loop-decision):
a token whose claim is not owner, admin or operator, or that carries none, does
not reach the tenant's Manager, as that person's REST credential does not.

No SDK caller mints tokens; the server does. It mints the Manager's
task-scoped token when it launches the Manager, and when it admits a
sub-session into the task it mints that sub-session a token of its own,
carrying the role the sub-session was admitted under. The supervisor presents
each session's own token for that session's calls, so a sub-session never acts
with the Manager's token. (The execution of a registered workflow command or
router is given a token for its task carrying the role its operation was
created under and naming that operation as its origin. It is narrower than a
token of the same role: it reads the task, creates and controls operations,
delivers wait events and starts and cancels workflow runs — every operation
and run it creates inherits its nested-workflow path, so a graph it starts,
directly or through any number of operations, is nested under the run that
invoked it — but it cannot spawn or branch a session other than through a
`session` operation (which records its path like any operation), change one
(`pause`/`resume`/`stop`/delete, `submitResult`), `putGraph` or
`writeLoopState`; see [Graph Workflows](Graph-Workflows.md#workflow-runs). An
SDK token still cannot reach the mint route.)

Sub-sessions reach the SDK through the same `AH_SDK_SOCK` / supervisor
endpoint as the Manager, so without a capability check a **prompt-injected
implementer/reviewer session could call `spawnSession`, `channels.notify`,
or `writeLoopState`** and drive the whole task (spawn fan-out, spoof user
notifications, corrupt the loop-driver state) even though only the Manager
is meant to orchestrate. The privilege split is therefore enforced at the
supervisor and at the API, against the caller's own role.

**Role-gated capabilities.** Every SDK
call carries the caller session's **role** (attached server-side by the
supervisor from the session identity — `SO_PEERCRED`-authenticated peer
or the DPoP/mTLS-signed request — **never** a client-supplied value). The
supervisor **and** the API authorization middleware **reject** the
following orchestration capabilities unless the caller's role ∈
`{manager, supervisor}`:

- `spawnSession` — only a manager/supervisor may spawn sub-sessions;
- `branchSession` — a branch is a new execution in the task, so it is
  gated exactly as `spawnSession` is, and the role the caller gives the
  branch is checked as a spawned sub-session's role is;
- `putGraph` — a graph is a spawn fan-out with a scheduler attached, so
  it is gated exactly as `spawnSession` is (`readGraph` remains
  available to sub-sessions, which need to see the plan they are in);
- `channels.notify` — only a manager/supervisor may emit user
  notifications (an implementer must not spoof the user's channel);
- `writeLoopState` — only a manager/supervisor may mutate loop-driver
  state (`readLoopState` remains available to sub-sessions);
- `appendMilestoneEntry` **for privileged entry types** — only a
  manager/supervisor may append entries of type `supervisor_decision`,
  `milestone_completed`, `milestone_started`, or `manager_note`. These
  entry types are consumed by the loop driver as authoritative signals
  (e.g. a human/supervisor approval, a completed milestone), so a
  prompt-injected implementer/reviewer session that inherited
  `AH_SDK_SOCK` could otherwise append
  `type: "supervisor_decision", userApproved: true` and **forge a
  human/supervisor approval**, driving the loop to merge malicious code
  or mark the task done, bypassing the human-in-the-loop and the
  supervisor agent entirely. Implementation/reviewer sub-sessions may
  append **only** `deliverable_marked_done` and localized notes; any
  attempt to append a privileged type gets `role_forbidden` at both the
  supervisor and the API layer.

**`ask` is deliberately NOT on that list.** The gate above exists to stop
a prompt-injected session from acting with the Manager's authority —
spawning work, spoofing the user's channel, forging loop state or a
supervisor approval. An ask does none of those: it returns text to its
caller and mutates nothing. Reviewers, triage passes and consolidation
sub-agents all legitimately need it, and gating it would only push loop
authors into laundering asks through a manager session, which is
strictly worse. What `ask` _can_ do is spend money, so that exposure is
bounded directly, per task, by the ask ceiling described above rather
than by role. Adding `ask` to this list later would be a regression, not
a hardening.

An implementer/reviewer/coordinator/research session calling any of the
gated capabilities gets a terminal `role_forbidden` error at **both** layers (the supervisor
drops it before it reaches the API, and the API re-checks so a direct
call cannot bypass the supervisor). The check is role-based, and the role
is the caller's own: a sub-session's calls carry its own token's role, never
the Manager's. Conformance: a prompt-injected
`implementation` session that inherited `AH_SDK_SOCK` and calls any
capability of the role-gated list above (for `appendMilestoneEntry`, with a
privileged type) MUST be rejected with `role_forbidden` at the supervisor
and again at the API; the same implementer appending
`deliverable_marked_done` succeeds; a `manager` caller succeeds for all.

Every server of a deployment signs and verifies `AhSdkToken` with the
deployment's key (`AH_SDK_TOKEN_HMAC_KEY`, 32 bytes, required in a hosted
deployment, which refuses to boot without it), so a token one replica mints
verifies on every replica the front door routes to and after a restart. A
local, single-user server signs with a key of its own. The key has no
in-place rotation (as the organization-context key has none): changing it
invalidates every outstanding token, and a token is refused anyway once its
task ends (a dispatched manager's token also expires after 24 hours).

Multi-tenant isolation is mandatory:
`AhSdkToken` MUST embed the owning `org_id` as a signed claim at mint
time, and the API authorization middleware MUST `SET LOCAL ah.org_id`
to **that** claim before executing any TaskOrchestrationSDK query. The
"default tenant context" fallback MUST NOT be used for SDK tokens: for a
task in a non-default organization it evaluates PostgreSQL RLS under the
wrong tenant, which either 404s reads (RLS hides the real org's rows) or
— worse — **writes the task's sub-sessions, milestones, and loop state
into an unrelated tenant's partition**, silently leaking and corrupting
cross-tenant data. RLS mandated by `Platform-Threat-Model.md` only holds
if the SDK token's tenant claim is the one bound into the transaction.

Tenant isolation is **not** task isolation: org-scoped RLS still exposes
**every task in the org**, so an `AhSdkToken` alone must not be able to
read or mutate a _different_ task's session/milestones/memory/loop-state.
The SDK endpoints operate on path ids (`/sessions/{id}/branch`,
`/tasks/{tid}/loop-state`, `memory.*`), so a prompt-injected Manager Agent
could otherwise perform an **IDOR** against a sibling task in the same
tenant. Therefore every SDK handler MUST **explicitly authorize the target
against the token's `taskId` claim** — verifying `path.tid == token.taskId`
(and, for session ids, that `session.task_id == token.taskId`) before
processing — **and** the middleware MUST additionally `SET LOCAL
ah.task_id` to the token's claim, with the SDK-accessible tables' RLS
policies keyed on `ah.task_id` so the database itself drops any
cross-task row. Task-scoping is enforced at both the handler and the RLS
layer, not left to org-level RLS.

## Loop driver patterns the SDK supports

Every long-horizon strategy from [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
composes from the SDK primitives above. A driver that must survive its own
restart, or a second Manager invocation, dispatches each unit as a keyed
`session` operation (`startOperation`, keyed by campaign, milestone, phase and
attempt; [Graph-Workflows.md](Graph-Workflows.md)) or submits the plan as a
[task graph](#task-graphs). A retried or repeated dispatch then returns the
operation already started; `spawnSession` carries no key, so a repeated call
launches again. A new attempt is a new key, never a retry. The `spawnSession`
calls below name the unit each step launches:

- **ONE-OFF.** `spawnSession(role: "implementation", prompt)`. Wait.
  Done.
- **PLANNING.** Read the milestone file, then, for each milestone:
  `spawnSession(role: "implementation", …)` → `spawnSession(role:
"coordinator", …)` → `spawnSession(role: "reviewer", …)` × N in
  parallel → `spawnSession(role: "supervisor", parentSessionIds: [all
reviewers])`. The supervisor decides CONTINUE / NEW_REVIEW_ROUND /
  COMPLETE and the loop continues.
- **RESEARCH-then-PLANNING.** `spawnSession(role: "research", …)`
  first; thread its summary into the implementation prompt.
- **CUSTOM LOOP / Curated Backlog.** Mostly context-file driven; the
  Manager picks an item from `.ah/backlog.md`, spawns one impl session
  per iteration, appends a `1.X` entry to the backlog when done, and
  decides continue/stop. `appendMilestoneEntry` and `contextFiles.append`
  are the workhorse calls.
- **SPEC_WRITING.** Heavier use of `memory.write` (decisions, design
  notes) and `feedback.ask` (user reviews the spec drafts) than the
  other strategies.

None of these need an endpoint not listed above.

## Task graphs

Every pattern in the list above has the same skeleton: some units of
work, some ordering constraints between them, and a rule for what to
do when one of them fails. Written out by hand in a loop driver, that
skeleton is `await` statements and `Promise.all` — and it lives in the
loop driver's process, which means a driver restart loses it.

That is the wrong place for it, for a reason specific to this system:
**the Manager is stateless across invocations by design.** It
reconstructs its situation on every wake-up from `readLoopState` and
`readTaskSessions` ([Manager-Agent.md §Session
Lifecycle](Manager-Agent.md#session-lifecycle)). A plan expressed as
JavaScript control flow cannot survive that; a plan expressed as data
can.

So the SDK takes the graph as a **document the server schedules**,
rather than as a call pattern the client drives.

```
PUT  /api/v1/tasks/{taskId}/graph
Headers: If-Match: "<etag>"          // same optimistic concurrency as loop-state
Body: TaskGraph
→ 200 { etag, nodes: NodeState[] }
→ 400 { error: "graph_cycle", cycle: [nodeId, ...] }

GET  /api/v1/tasks/{taskId}/graph
→ 200 { graph: TaskGraph, etag, nodes: NodeState[] }
```

A `TaskGraph` is a set of nodes and their dependencies:

```jsonc
{
  "nodes": [
    {
      "id": "impl-M2",
      "role": "implementation",
      "prompt": "Complete milestone M2: OAuth2 refresh-token rotation.",
      "dependsOn": [],
      "outputSchema": { "$ref": "#/schemas/ImplReport" },
      "onFailure": "fail", // acts on the world: the Manager decides, never a blind re-run
    },
    {
      "id": "review-correctness",
      "role": "reviewer",
      "prompt": "Review {{ inputs.impl.summary }} for correctness.",
      "dependsOn": ["impl-M2"],
      "outputSchema": { "$ref": "#/schemas/Findings" },
      "onFailure": "retry", // its only output is its result
      "maxAttempts": 2,
      "onExhausted": "skip",
    },
    {
      "id": "review-security",
      "role": "reviewer",
      "prompt": "Review {{ inputs.impl.summary }} for security.",
      "dependsOn": ["impl-M2"],
      "outputSchema": { "$ref": "#/schemas/Findings" },
      "onFailure": "skip",
    },
    {
      "id": "supervise",
      "role": "supervisor",
      "prompt": "Decide CONTINUE / NEW_REVIEW_ROUND / COMPLETE.",
      "dependsOn": ["review-correctness", "review-security"],
      "outputSchema": { "$ref": "#/schemas/Verdict" },
    },
  ],
  "schemas": { "ImplReport": {}, "Findings": {}, "Verdict": {} },
}
```

`dependsOn` is both the ordering constraint **and** the data binding: a
node's prompt template sees `inputs.<depId>` bound to that dependency's
validated `result`. This is why [Structured results](#structured-results)
comes first — without a declared shape, an edge can only carry prose,
and the graph degenerates into "run these in an order" with the
Manager still doing the parsing.

The graph is **acyclic**, validated on submission; a cycle is a `400`
naming the cycle rather than a scheduler that spins. Iteration — which
is genuinely cyclic — is expressed by the Manager submitting a _new_
graph for the next round, which is also what makes each round's plan
individually inspectable.

### Requirements, not resources

A node may declare **what it needs**. It may not name **what to use**.

That distinction is the whole rule, and it is not the same as "the
Manager cannot influence placement" — which would be wrong, because
some work genuinely cannot run anywhere. A Windows installer must be
built on Windows; a Metal shader test needs `gpu.metal`; a
desktop-automation check needs a session with a display. A Manager
that cannot express those requirements does not thereby become safe;
it becomes a Manager that dispatches the Windows build to a Linux
executor and reports the failure as a code defect.

So a node carries `requires`, in the vocabulary the executor fleet
already advertises
([Executor-Enrollment.md §Capability advertisement](Executor-Enrollment.md)):

```jsonc
{
  "id": "build-installer",
  "role": "implementation",
  "prompt": "Build and sign the MSI.",
  "requires": [
    { "feature": "os.windows" },
    { "feature": "desktop.automation", "attributes": { "os": "windows" } },
  ],
  "tier": "heavy",
}
```

`requires` entries are `RequiredFeature` values — the same shape
`SessionSpec.required_features` already takes, with `version_req` and
`attribute_constraints`. The short spelling above (`feature` plus an
optional `attributes` map) normalizes into that one type; there is no
second requirement type, because a second type acquires a second
matcher, and a second matcher that disagreed with the first about
`version_req` or `attribute_constraints` would disagree in the
direction that PLACES work rather than refusing it.

The server runs the existing placement match
against the fleet **the user provisioned for this task**. A node whose
requirements no fleet member satisfies fails placement with
`NoMatchingExecutor { unmet }` and the Manager is told which feature
was missing — which is a far better outcome than silently landing on
the wrong host, and is exactly why the requirement has to be
expressible. The Manager reads it as data, on the node's own state:

```jsonc
{
  "id": "build-installer",
  "status": "failed",
  "reason": "no executor in this task's fleet satisfies its requirements: os.windows (...)",
  "unmet": [{ "name": "os.windows", "reason": "no advertised feature with this name" }],
}
```

`unmet` names the FEATURE and never the executor. Knowing that no host
advertises `os.windows` is actionable; knowing which hosts were
considered is the fleet enumeration the SDK does not grant.

**In a hosted deployment the fleet is the organization's own executors.**
With the BYO executor gateway enabled, "the fleet the user provisioned for
this task" is the organization's live executors that serve the task's team.
A sub-session is placed on one of them that satisfies the task's and the
sub-session's `requires`, preferring the executor the task already runs on:
the workspace it inherits is a path on that executor. It never runs on the
hosted server. A fleet with nothing connected refuses the same way, with
`executor.connected` as the unmet name. A placed sub-session's outcome ends
its own session, never its task; when the task ends is
[Hosted-Tenant-Isolation.md §Execution, finalization and recovery](Hosted-Tenant-Isolation.md#execution-finalization-and-recovery).
The hosted task graph is refused with `501` for now: the graph
document is task state the server kept at the task's workspace path, which in
a hosted deployment is on the executor; a node would be placed exactly like
a sub-session
([Hosted-Tenant-Isolation.md §Hosted session placement](Hosted-Tenant-Isolation.md#hosted-session-placement)).

#### Where the user declares the envelope

The outer bound is set at task creation, beside `fleet` rather than
inside it:

```jsonc
POST /api/v1/tasks
{
  "prompt": "...",
  "agents": [
    { "type": "claude-code", "settings": { "model": "haiku" }, "tier": "cheap" },
    { "type": "codex", "settings": { "model": "gpt-5" }, "tier": "heavy" },
  ],
  "requires": [{ "feature": "os.linux" }],
}
```

Until this field existed the only placement vocabulary a USER had was
`fleet`: `shape` says "give me a macOS host" and `requiredHosts` says
"give me host X". Neither can say "this task needs a CUDA executor" —
`SessionSpec.required_features` existed only internally, populated by
the provisioning host. It sits **alongside** `fleet` rather than inside
it because setting `fleet` selects multi-host fleet execution and runs
host assignment: a task that merely needs a GPU must not become a fleet
task because it said so.

A node's `requires` is matched **together with** the task's, as a
conjunction. That is what makes the envelope hold by construction: adding
a requirement can only narrow a candidate set, never widen one.

`agents[]` carries the tier mapping. A task that declares no tiers
resolves every tier to its own agent, so nothing written before this
existed changes behaviour; a task that declares some **refuses** a tier
it does not declare rather than falling back to its most capable agent,
which would be a privilege escalation with a friendly name. Nothing the
SDK returns says which agent or model a tier resolved to — `requires`
and `tier` are write-only inputs to placement.

`tier` is the same idea for agent and model selection. The task's
`agents[]` maps tiers to concrete agents and models; the Manager names
a tier and the server resolves it. A `large` milestone can be given
the heavy tier and a doc fix the cheap one — the decision the Manager
is actually well-placed to make — without the Manager ever learning
which model backs either, or being able to invent a third.

**The envelope is preserved by construction, not by prohibition.**
Requirements select _among_ what the user provisioned; they cannot add
to it. A Manager asking for `gpu.cuda` on a task whose fleet has no
CUDA executor gets a placement failure, not a GPU. A Manager asking
for tier `heavy` on a task that declared only one agent gets that
agent. The property that matters — a prompt-injected sub-session
cannot escalate to hardware or a model the user did not authorize and
pay for — holds because the set of reachable resources is fixed at
task creation, which is a different and much weaker claim than "the
Manager cannot express a requirement".

The remaining fields — `sandbox`, `runtime`, `output`, `llmProvider`,
`delivery` — are still filled from the parent task and not
node-selectable. Those are policy rather than capability: a node that
"needs" a weaker sandbox is describing a permission it wants, not a
property of the work.

### Failure semantics

Each node declares what its own failure means. This is the part that
has to be got right, because the permissive option is also the one a
stuck loop will reach for.

| `onFailure` | Effect                                                                                                                               |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `fail`      | **Default.** The graph halts. Running nodes are left to finish; nothing new is admitted. The Manager is woken with the failing node. |
| `retry`     | Re-run up to `maxAttempts`, then apply `onExhausted` (default `fail`).                                                               |
| `skip`      | Mark the node `skipped` and continue. Every node transitively depending on it is also `skipped`.                                     |

A `skipped` node's `result` is **absent**, not empty or `null`-shaped.
A dependent that could tolerate the absence would have had to say so;
since it cannot, propagating the skip is the only safe reading.

Nodes reach terminal status `succeeded`, `failed`, `skipped`, or
`deferred` (admitted-but-unfunded, see [Spend budget](#spend-budget)).

#### Two things that are true of task graphs elsewhere and false here

This graph looks enough like Airflow's, Temporal's, or a CI job graph
that a reader — human or Manager — will import their assumptions. Two
of those assumptions do not hold, and both fail silently.

**A node is not a pure function of its inputs.** Nodes are agent
sessions that mutate a shared workspace. Two nodes with no edge between
them are therefore not necessarily safe to run concurrently, even
though the graph says nothing forbids it: they may edit the same files.
Independence in the graph means _no data dependency_, not _no
interference_. Nodes that must not overlap need an edge even when
neither reads the other's `result` — the edge is the only ordering
primitive there is. (Where the runtime gives each session its own
snapshot the interference disappears, which is exactly why the
`runtime` the task was created with changes what is safe to fan out.)

**A retry is not free.** `onFailure: "retry"` re-runs a session that
may already have pushed a commit, opened a PR, or sent a notification —
side effects that live outside the graph and are not undone by the
retry. `retry` is correct for a node whose only output is its `result`
(review, triage, research) and wrong for one that acts on the world.
The default is `fail` rather than `retry` for this reason, and a node
that acts outward should keep the default and let the Manager decide,
which is a decision with context the scheduler does not have.

**The convergence gate counts `succeeded` nodes only.** From
[Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md), a
round is clean when ≥2 _distinct_ reviewers report no findings. Under a
graph that rule needs one addition, stated here because it is a safety
property and not an implementation detail:

> A `skipped`, `failed`, or `deferred` reviewer node counts as
> **neither a clean review nor a dirty one**. It does not contribute to
> the ≥2-distinct-reviewers requirement, and it does not satisfy it.

Without that, `onFailure: "skip"` becomes a way to manufacture
convergence: a campaign whose reviewers keep timing out would skip its
way to two "clean" rounds and declare the work done. With it, skipping
reviewers can only ever _fail to advance_ the gate — the campaign
stalls and the Manager is told why, which is the correct outcome.
`deferred` is called out separately from `skipped` because budget
exhaustion arrives late in a long campaign, precisely when the
temptation to accept a thinner review is highest.

### `pipeline` and `parallel`

These are **client-side graph constructors**. They add no server
surface — they emit a `TaskGraph` and hand it to `putGraph`. They exist
because the two shapes are common enough that writing their node lists
by hand is where the mistakes go.

```typescript
// Each item runs through every stage independently. No barrier between
// stages: item A can be in review while item B is still implementing.
const graph = sdk.pipeline(
  milestones,
  m => ({ id: `impl-${m.id}`, role: 'implementation', prompt: implPrompt(m) }),
  (prev, m) => ({ id: `review-${m.id}`, role: 'reviewer', prompt: reviewPrompt(prev, m) }),
);

// A barrier: `decide` depends on all of them.
const graph2 = sdk.parallel(reviewers, { then: supervisorNode });
```

`pipeline` is the default and `parallel` is the exception, and the
reason is wall-clock rather than taste. Sub-session durations vary by
an order of magnitude — a trivial milestone and a hard one are not the
same job — so a barrier between stages costs the difference between
the fastest and slowest item in the round, repeated per stage, for
every item. A barrier earns that cost only when a stage genuinely needs
_all_ of the previous stage at once: deduplicating findings across
reviewers before verification, or an early exit when the total count is
zero. "I need to flatten the results first" is not such a case, and it
is the most common reason a barrier gets written.

### What this replaces, and what it does not

The `.milestones.org` `:depends_on:` property is **already a durable
task graph** — an acyclic dependency set over units of work, persisted
in the repository, that `ah implement` walks. The graph endpoint does
not replace it and must not: the milestone file is the campaign's
human-readable, reviewable, git-tracked plan of record, and turning it
into an API-only structure would lose the property that makes it worth
having.

The relationship is one level down. A milestone is a unit of the
campaign; a graph is the plan for executing _one_ milestone. The
scheduler that `ah implement` hardcodes — pick a ready milestone, run
implement, run review, decide — becomes one graph among several the
Manager can choose or author, which is the point of
[program mode](#program-mode-and-the-graph).

### Program mode and the graph

In `program` mode (see
[ah-workflow-commands.milestones.org](../milestones/ah-workflow-commands.milestones.org)) the Manager does
not merely _use_ a graph; it **authors** the loop that produces one,
having been given a workspace containing the SDK and the shipped loop
implementations in `ah-lib/loops/` as worked examples.

That workspace pairing is deliberate and it is not merely pedagogical.
`ah-lib`'s loops are themselves SDK consumers — `ask.ts` calls
`sdk.ask`, the rigid loop's phases are `spawnSession` calls — so the
examples cannot drift from the API surface they demonstrate: they are
the shipped, matrix-tested loops, not a documentation sample that
compiles once and rots. A Manager reading them sees which shapes
actually survive contact with this system's agents, roles, and
convergence gate, which is the part no amount of API reference
conveys.

The Manager gets the **typed SDK packages** — `@agent-harbor/sdk` and
`@agent-harbor/workflow-sdk` — not raw HTTP. A Manager asked to author
an orchestration program while holding only a URL and a bearer token
will spend its budget rediscovering request shapes rather than
designing a loop.

## Language wrappers

Two thin wrappers ship with the platform. They are the same idea as
the [feedback language wrappers](Agent-Feedback.md#language-wrappers-for-the-feedback-endpoints)
— a small TypeScript surface and a small Python surface, both
mechanically derived from the wire contract.

### TypeScript

```typescript
import { sdk } from '@agent-harbor/sdk';

// Spawn an implementation session and wait.
const impl = await sdk.spawnSession({
  role: 'implementation',
  prompt: 'Complete milestone M2: implement OAuth2 refresh-token rotation.',
});
for await (const event of sdk.subscribeEvents(impl.id)) {
  if (event.type === 'turn_complete' && event.final) break;
}

// Ask the user before merging.
const { confirmed } = await sdk.feedback.ask({
  type: 'confirmation',
  question: 'Merge M2? Diff attached.',
  attachments: [{ type: 'url', src: `/sessions/${impl.id}/diff` }],
});

// Persist the decision. Approval is not completion: the Manager's session then
// closes M2 through `ah milestone complete M2`, and a rejected merge closes nothing.
await sdk.appendMilestoneEntry({
  type: 'supervisor_decision',
  milestoneId: 'M2',
  payload: { decision: confirmed ? 'merge' : 'reject', userApproved: confirmed },
});

// Record the decision for the next manager session.
await sdk.memory.append(
  'decisions.md',
  confirmed
    ? '\n## 2026-05-12 M2 OAuth2\nUser approved refresh-token rotation.\n'
    : '\n## 2026-05-12 M2 OAuth2\nUser rejected the merge; M2 stays open.\n',
);
```

The same round expressed as a graph, so it survives a Manager restart
and the reviewers do not wait on each other:

```typescript
import { sdk } from '@agent-harbor/sdk';

const Findings = {
  type: 'object',
  required: ['findings'],
  properties: {
    findings: {
      type: 'array',
      items: {
        type: 'object',
        required: ['file', 'summary', 'severity'],
        properties: {
          file: { type: 'string' },
          summary: { type: 'string' },
          severity: { enum: ['low', 'medium', 'high'] },
        },
      },
    },
  },
} as const;

const { remaining } = await sdk.budget();
if (remaining < estimateFor(milestones)) {
  await sdk.feedback.ask({
    type: 'confirmation',
    question: `Budget left is ${remaining}; this round needs more. Raise it?`,
  });
}

// Each milestone implements, then reviews, on its own schedule.
const graph = sdk.pipeline(
  milestones,
  m => ({
    id: `impl-${m.id}`,
    role: 'implementation',
    prompt: `Complete milestone ${m.id}: ${m.title}`,
    onFailure: 'fail', // commits and pushes: never re-run blindly
  }),
  (prev, m) => ({
    id: `review-${m.id}`,
    role: 'reviewer',
    prompt: `Review ${prev.id}'s changes for correctness.`,
    outputSchema: Findings,
  }),
);

const { etag } = await sdk.putGraph(graph);

// The Manager may now end its session. On its next wake-up it reads the
// graph rather than reconstructing a call stack it no longer has.
const { nodes } = await sdk.readGraph();
const clean = nodes.filter(
  n => n.role === 'reviewer' && n.status === 'succeeded' && n.result.findings.length === 0,
);
// `skipped` / `failed` / `deferred` reviewers are absent from `clean` by
// construction — they are neither clean rounds nor dirty ones.
```

And the callee's end of the same contract, inside a reviewer session:

```typescript
await sdk.submitResult({
  findings: [
    { file: 'src/auth.rs', summary: 'Refresh token is not rotated on reuse.', severity: 'high' },
  ],
});
```

### Python

```python
from agent_harbor import sdk

impl = await sdk.spawn_session(
    role='implementation',
    prompt='Complete milestone M2: implement OAuth2 refresh-token rotation.',
)

async for event in sdk.subscribe_events(impl['id']):
    if event['type'] == 'turn_complete' and event.get('final'):
        break

confirmation = await sdk.feedback.ask(
    type='confirmation',
    question='Merge M2? Diff attached.',
    attachments=[{'type': 'url', 'src': f"/sessions/{impl['id']}/diff"}],
)

# Approval is not completion: `ah milestone complete M2` closes M2 afterwards,
# and a rejected merge closes nothing.
await sdk.append_milestone_entry(
    type='supervisor_decision',
    milestone_id='M2',
    payload={'decision': 'merge' if confirmation['confirmed'] else 'reject',
             'userApproved': confirmation['confirmed']},
)
if confirmation['confirmed']:
    await sdk.memory.append('decisions.md',
        '\n## 2026-05-12 M2 OAuth2\nUser approved refresh-token rotation.\n')
else:
    await sdk.memory.append('decisions.md',
        '\n## 2026-05-12 M2 OAuth2\nUser rejected the merge; M2 stays open.\n')
```

Both wrappers:

- Auto-load `AH_SDK_TOKEN` and the SDK base URL from env vars set by
  the server.
- Default `timeout` parameters per strategy from the user's
  configuration (e.g. `manager.heartbeat.feedback_timeout`).
- Convert the `SessionInfo` / `MilestoneEntry` / `FeedbackResponse`
  shapes into native types.
- Raise typed exceptions for the SDK-specific error responses
  (`SdkScopeViolation` if the Manager somehow ends up holding a token
  on a non-SDK endpoint; `LoopStateConflict` if `writeLoopState` 412s).

The M19 implementation provides the TypeScript wrapper as the
`@agent-harbor/sdk` workspace package (`js-libs/sdk`) and the Python wrapper as
the small `agent_harbor` package under `python-libs/agent-harbor-sdk`.

## Mapping to the full REST API

Every SDK call lands on exactly one full-REST endpoint. The mapping
is intentionally transparent — debugging the Manager is the same as
debugging any REST client.

| SDK call                              | Full REST endpoint                                           | Hidden knobs filled by server                                                                                       |
| ------------------------------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------- |
| `spawnSession`                        | `POST /api/v1/tasks/{tid}/sub-sessions`                      | `sandbox`, `runtime`, `output`, `llmProvider`, `delivery`; `agents`/`fleet` RESOLVED from `tier`/`requires`         |
| `pauseSession` etc.                   | `POST /api/v1/sessions/{id}/{pause,resume,stop}`             | —                                                                                                                   |
| `branchSession`                       | `POST /api/v1/sessions/{id}/branch`                          | inherits source session's infrastructure config                                                                     |
| `subscribeEvents`                     | `GET  /api/v1/sessions/{id}/events`                          | —                                                                                                                   |
| `readSession`                         | `GET  /api/v1/sessions/{id}`                                 | —                                                                                                                   |
| `readTask`                            | `GET  /api/v1/tasks/{tid}`                                   | —                                                                                                                   |
| `readTaskSessions`                    | `GET  /api/v1/tasks/{tid}/sessions`                          | —                                                                                                                   |
| `readMilestones`                      | `GET  /api/v1/tasks/{tid}/milestones`                        | —                                                                                                                   |
| `appendMilestoneEntry`                | `POST /api/v1/tasks/{tid}/milestones/append`                 | —                                                                                                                   |
| `readLoopState` / `writeLoopState`    | `GET/PUT /api/v1/tasks/{tid}/loop-state`                     | —                                                                                                                   |
| `contextFiles.*`                      | `GET/PUT/POST/DELETE /api/v1/tasks/{tid}/context-files/*`    | —                                                                                                                   |
| `feedback.*`                          | the [feedback endpoint family](REST-Service/API.md#feedback) | —                                                                                                                   |
| `memory.*`                            | `GET/PUT/POST /api/v1/tasks/{tid}/memory/*`                  | —                                                                                                                   |
| `channels.notify`                     | `POST /api/v1/manager/notifications`                         | server resolves user's active channel                                                                               |
| `manager.loopDecision`                | `POST`, `GET /api/v1/manager/loop-decisions[/{id}]`          | the Manager's event fork, seeded from the journal                                                                   |
| `ask`                                 | `POST /api/v1/ask`                                           | provider discovery, browser profiles, login, agent LLM endpoint                                                     |
| `submitResult`                        | `POST /api/v1/sessions/{id}/result`                          | —                                                                                                                   |
| `readGraph` / `putGraph`              | `GET/PUT /api/v1/tasks/{tid}/graph`                          | same as `spawnSession`, per node                                                                                    |
| `budget`                              | `GET  /api/v1/tasks/{tid}/budget`                            | —                                                                                                                   |
| `pipeline` / `parallel`               | none — client-side constructors over `putGraph`              | —                                                                                                                   |
| `startOperation`                      | `POST /api/v1/tasks/{tid}/operations`                        | same as `spawnSession` for `session`/`script`/`workflow`; registered command or action for `workflow`/`integration` |
| `readOperation` / `listOperations`    | `GET  /api/v1/tasks/{tid}/operations[/{opId}]`               | —                                                                                                                   |
| `waitOperation`                       | `GET  /api/v1/tasks/{tid}/operations/{opId}/wait`            | —                                                                                                                   |
| `operationEvents`                     | `GET  /api/v1/tasks/{tid}/operations/{opId}/events`          | —                                                                                                                   |
| `cancelOperation` / `resume…`         | `POST /api/v1/tasks/{tid}/operations/{opId}/{cancel,resume}` | —                                                                                                                   |
| `reconcileOperation`                  | `POST /api/v1/tasks/{tid}/operations/{opId}/reconcile`       | —                                                                                                                   |
| `deliverWaitEvent` / `listWaitEvents` | `POST/GET /api/v1/tasks/{tid}/wait-events`                   | —                                                                                                                   |

## Capability discovery

`GET /api/v1/sdk` (only callable with an SDK token) returns the SDK
version and the list of capabilities the holder is permitted to call.
This lets the language wrappers fail fast on calls that aren't
supported by the deployment (e.g. a self-hosted server without
managed channels disables `channels.notify`). **The returned list is
also role-filtered**: for a caller whose role ∉ `{manager, supervisor}`,
every capability gated in [Authentication and scope](#authentication-and-scope)
is **omitted** from `capabilities`, and so are `startOperation`,
`cancelOperation`, `resumeOperation`, `reconcileOperation`,
`deliverWaitEvent`, `startWorkflowRun` and `cancelWorkflowRun`. A
well-behaved wrapper therefore never offers them, but the server still
enforces the gate on the wire (the discovery list is a convenience, not the
boundary). The filter is `handlers::sdk::capabilities_for_role`.

`placement.requirements` is the one entry that is not a route. `requires`
and `tier` are FIELDS on `spawnSession` and on graph nodes, and a server
that predates them ignores unknown request fields rather than refusing
them — so a Manager that sent `requires` to one would have its
requirement silently dropped and its Windows build would land on Linux.
Checking for this string is the only way a client can tell the
difference.

```json
{
  "version": "1.0",
  "capabilities": [
    "spawnSession",
    "pauseSession",
    "resumeSession",
    "stopSession",
    "cancelSession",
    "branchSession",
    "subscribeEvents",
    "readTask",
    "readTaskSessions",
    "readMilestones",
    "appendMilestoneEntry",
    "readLoopState",
    "writeLoopState",
    "contextFiles",
    "feedback",
    "memory",
    "channels.notify",
    "ask",
    "submitResult",
    "readGraph",
    "putGraph",
    "budget",
    "placement.requirements",
    "startOperation",
    "readOperation",
    "listOperations",
    "waitOperation",
    "operationEvents",
    "cancelOperation",
    "resumeOperation",
    "reconcileOperation",
    "deliverWaitEvent",
    "listWaitEvents"
  ],
  "contracts": {
    "operations": {
      "versions": [1],
      "kinds": ["session", "script", "workflow", "integration", "wait"],
      "lifecycle": ["cancel", "resume", "reconcile"]
    },
    "workflowGraph": {
      "schemaVersions": [1],
      "nodeKinds": [
        "session",
        "script",
        "workflow",
        "action",
        "observe",
        "sequence",
        "condition",
        "parallel",
        "forEach",
        "wait",
        "repeatUntil",
        "extension"
      ],
      "expressionOperators": [
        "ref",
        "literal",
        "eq",
        "ne",
        "lt",
        "le",
        "gt",
        "ge",
        "and",
        "or",
        "not",
        "exists",
        "length"
      ]
    },
    "workflowRegistry": { "versions": [1] }
  },
  "limits": {
    "memoryPerFileBytes": 1048576,
    "memoryTotalBytes": 52428800,
    "feedbackTotalContentBytes": 524288000,
    "graphNodes": 512,
    "graphDepth": 32,
    "operations": 4096,
    "operationWaitMs": 60000,
    "scriptAssetBytes": 131072,
    "executionResultBytes": 262144,
    "waitEventPayloadBytes": 65536,
    "waitEventBuffer": 1024
  }
}
```

`contracts` is the negotiation surface for the durable operation API
([Graph Workflows](Graph-Workflows.md#shared-operation-api)): a client checks
that `operations.versions` contains the contract version it writes and that
`operations.kinds` contains the kind it is about to start before it sends the
request, and every request repeats its `contractVersion` so the server refuses
one it would misread (`unsupported_contract_version`) instead of dropping
fields it does not know. `kinds` lists what the server EXECUTES; the contract
vocabulary is wider and the rest is refused before anything is recorded.
`script` and `workflow` need an executor that runs operation programs, so a
read-only replay server does not list them, and a hosted deployment, whose
sessions run on the organization's own executors, lists them for a task only
while its fleet has a reachable executor advertising `operations.program`
([Graph Workflows](Graph-Workflows.md#operation-executions-on-an-organizations-executor));
`integration` is listed only by single-tenant servers, because its registry
and credentials are the operator's
([Graph Workflows](Graph-Workflows.md#shared-operation-api)); `observation` is
listed by no server yet. A hosted server therefore lists `session` and
`wait`, and `script` and `workflow` when such an executor is connected.

`waitOperation` (TypeScript) and `wait_operation` (Python) loop over the
server's long poll until the operation settles or the caller's deadline
passes. Each round trip asks the server to hold for the whole remaining time,
up to `operationWaitMs` (the Python client also keeps half its socket timeout
for the server). An unsettled answer that comes back sooner than 200 ms — the
interval at which the server re-reads a held operation — is followed by a
client-side pause for the rest of that interval, cut short by the deadline and
(TypeScript) by the caller's abort signal, so a server or proxy that answers
without holding costs a few requests a second rather than a busy loop.

`putGraph` is **role-gated** to `{manager, supervisor}` for the same
reason `spawnSession` is — a graph is a spawn fan-out with a scheduler
attached, so gating one and not the other would leave the gate open.
`readGraph`, `budget`, and `submitResult` are available to every
session: a sub-session legitimately needs to see the plan it is part
of, the ceiling it is spending against, and a way to return its own
answer.

## Out of scope (and where to find it)

- **Naming a specific agent or model for a sub-session.** The _set_ is
  set by the user at task creation. The Manager picks a `role` and a
  `tier`; the server consults the task's `agents[]` to resolve both.
  Choosing the heavy tier for a `large` milestone is in scope;
  requesting `o3` by name is not.
  See [REST-Service/API.md §Create Task / Session](REST-Service/API.md#create-task--session)
  and [Requirements, not resources](#requirements-not-resources).
- **Provisioning executors or changing fleet shape.** The fleet is
  static for the duration of the task. A Manager may _require_
  capabilities of it (`os.windows`, `gpu.cuda`) and the server places
  accordingly or reports the unmet requirement; it may not add an
  executor. A Manager that needs hardware the fleet lacks asks the
  user via feedback for a new task.
- **Reading other tasks' data.** Tokens are task-scoped. The
  workspace-scoped Manager state visible across tasks (e.g. shared
  memory) lives in workspace-scoped paths and is read through
  `memory.*` which the server scopes correctly.
- **CLI ergonomics.** The CLI surface for humans is documented in
  [CLI.md](CLI.md). The TaskOrchestrationSDK does not need a separate CLI —
  Manager Agents call HTTP directly via the language wrappers.
- **Editor / IDE integration.** VS Code, Emacs, and Vim/Neovim extensions
  are daemon REST/SSE clients, not SDK consumers. They use the full
  AgentHarborSDK (or raw REST) — the TaskOrchestrationSDK is for the
  Manager Agent only. See [Editor-Support/Editor-Support.md](Editor-Support/Editor-Support.md)
  for the editor extension PRDs and
  [Editor-Support/Editor-Support.milestones.org](../milestones/Editor-Support/Editor-Support.milestones.org)
  for the parallel implementation plan.
- **Cross-machine branch sync.** The `/api/v1/agentharborfs/*` endpoint family
  (CAS blobs, branch manifests, prefetch, import lifecycle, share URLs)
  is _not_ exposed through the TaskOrchestrationSDK — managers don't
  share branches across machines; users do, via the editor extensions
  and the WebUI. See [AgentHarborFS/Cross-Machine-Branch-Sharing.md](AgentHarborFS/Cross-Machine-Branch-Sharing.md).

## Cross-references

- [REST-Service/API.md](REST-Service/API.md) — the full REST API the
  SDK is a subset of.
- [Manager-Agent.md](Manager-Agent.md) — the Manager Agent itself,
  its lifecycle, its prompt design, its heartbeat policy.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) —
  the loop-driver strategies the SDK supports.
- [Agent-Feedback.md](Agent-Feedback.md) — the feedback capability
  in depth (the SDK exposes it as `feedback.*`).
- [Communication-Channels.md](Communication-Channels.md) — channel
  routing for the `channels.notify` capability.
- [Editor-Support/Editor-Support.md](Editor-Support/Editor-Support.md)
  — sibling extension surface (daemon REST/SSE clients, not SDK consumers).
- [AgentHarborFS/Cross-Machine-Branch-Sharing.md](AgentHarborFS/Cross-Machine-Branch-Sharing.md)
  — content-addressed identifier scheme that flows into responses from
  this SDK's snapshot/branch capabilities.
- [Complete-REST-API.milestones.org](../milestones/Complete-REST-API.milestones.org)
  §M19 — the implementation milestone for the SDK surface.

## Planned Changes: Shared Operations and Visual Workflows

✓ Durable `session` operations with stable keys, receipts, typed errors,
contract negotiation, adoption of existing sessions, and cancel/resume are
implemented (Graph-Workflows GW1): they admit through the same
`create_sub_session` path as `spawnSession`, so task authority, placement,
budgets and result schemas are shared rather than re-implemented.

✓ `script`, `workflow`, `integration` and `wait` operations are implemented
(Graph-Workflows GW2) and advertised under `contracts.operations.kinds`:
scripts and registered workflow commands run as execution sessions admitted
through `create_sub_session` — so task authority, placement and budgets are the
same — with pinned bytes, typed results and executor leases; integration
effects carry receipts and are reconciled, never blindly retried (on
single-tenant servers only); waits use the wait-event buffer, served to the
wait registered first, and the feedback subsystem. Every replica's operation
progress driver advances unsettled operations with no client reading them.
`reconcileOperation`, `deliverWaitEvent` and `listWaitEvents` join the SDK.

✓ Typed graph constructors ship in `@agent-harbor/workflow-sdk` and the Python
`agent_harbor.graph` module (Graph-Workflows GW3): they build
`WorkflowDefinition` data with typed ports, refuse closures, pin script assets,
and serialize the canonical semantic graph (the server's bytes and digest)
apart from its layout. `negotiateWorkflowGraph()` / `negotiate_workflow_graph()`
read `contracts.workflowGraph` and `limits.graphNodes`/`graphDepth` from
`GET /sdk` and refuse a server that does not read the builder's
`schemaVersion`; both SDKs validate with ports of the server's validator, held
to it by shared golden fixtures, and free dependency cycles are refused. See
[Graph Workflows](Graph-Workflows.md#graph-validation).

✓ Structured loops materialize acyclic rounds through the existing task graph
scheduler, and non-session node kinds run through the same scheduler (GW4).
See [Graph Workflows](Graph-Workflows.md#lowering-and-durable-execution).

✓ Workflow-graph RUNS (Graph-Workflows GW4): `startWorkflowRun(graph, {key,
input})` (Python `start_workflow_run`) starts a pinned definition — the one
`defineGraph` builds, with its asset bundle — as a durable run of the task
under a stable key; `readWorkflowRun`, `listWorkflowRuns`,
`waitWorkflowRun`/`waitWorkflowRunView` and `cancelWorkflowRun` follow it.
The SDK negotiates `contracts.workflowRuns` and validates the definition with
its port of the server's validator before sending anything. The server lowers
the run into the task graph scheduler's versioned node union (graph schema
version 2) — the scheduler `putGraph` uses, which keeps `putGraph` to session
nodes and `readGraph` to its legacy shape — and every operation node is an
operation of the task admitted through the same admission `startOperation`
reaches, so placement, budgets and role gates are shared. Runs progress with
nobody reading them, survive any replica stopping mid-step without repeating
an effect, enforce their concurrency, iteration, time and token budgets
(exhaustion blocks, never converges), keep command completion gates — the
`review` gate counts only distinct reviewers that succeeded clean — and nest
under the run whose registered command or router started them (its
execution's operation-bound SDK token), at most `graphDepth` deep. A run's
projections declare `graphSchemaVersion`. See
[Graph Workflows](Graph-Workflows.md#workflow-runs).
