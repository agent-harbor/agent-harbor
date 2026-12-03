/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  OPERATIONS_CONTRACT_VERSION,
  SCRIPT_INTERPRETERS,
  WORKFLOW_GRAPH_SCHEMA_VERSION,
  WORKFLOW_RUN_CONTRACT_VERSION,
  inferScriptInterpreter,
  isContractErrorBody,
  isSettledOperationStatus,
  isSettledWorkflowRunStatus,
  type ContractErrorBody,
  type ContractErrorCode,
  type CreateOperationRequest,
  type DeliverWaitEventResponse,
  type OperationEvent,
  type OperationRecord,
  type OperationStatus,
  type ReconcileOperationRequest,
  type ScriptAsset,
  type ScriptInterpreter,
  type SdkContracts,
  type StartOperationRequest,
  type StartedOperation,
  type StartWorkflowRunResponse,
  type WaitEventList,
  type WaitEventRecord,
  type WorkflowRunList,
  type WorkflowRunRecord,
  type WorkflowRunView,
} from './workflow-contract.js';
import { bytesDigest } from './sha256.js';
import {
  validateWorkflowDefinition,
  type GraphDiagnostic,
  type GraphValidationContext,
} from './workflow-graph.js';

export * from './workflow-contract.js';
export * from './workflow-graph.js';
export { bytesDigest, sha256Hex } from './sha256.js';

export interface SdkCapabilities {
  version: string;
  taskId: string;
  /**
   * The capabilities THIS caller may use. Role-filtered: a non-orchestrating
   * role does not see `spawnSession`, `putGraph`, `startOperation`, … — the
   * server still enforces the gate on the wire.
   */
  capabilities: string[];
  /**
   * The wire contracts the server speaks and the operation kinds it executes.
   * Absent on a server that predates durable operations, which is itself the
   * answer to "can I start an operation here": no.
   */
  contracts?: SdkContracts;
  /**
   * The ceilings, reported rather than merely enforced. A Manager that can read
   * `graphNodes` splits a plan; one that cannot gets a `400` after it has
   * already spent the tokens composing the graph.
   */
  limits: {
    memoryPerFileBytes: number;
    memoryTotalBytes: number;
    graphNodes: number;
    graphDepth: number;
    operations?: number;
    operationWaitMs?: number;
    /** The largest script asset a `script` operation may carry, in bytes. */
    scriptAssetBytes?: number;
    /** The largest result an execution may write, in bytes. */
    executionResultBytes?: number;
    /** The largest wait-event payload accepted, in bytes. */
    waitEventPayloadBytes?: number;
    /** How many unconsumed wait events the task may buffer. */
    waitEventBuffer?: number;
    /** The most workflow runs one task may hold (GW4). */
    workflowRuns?: number;
    /** The most node instances one run may materialize. */
    workflowRunInstances?: number;
    /** The longest one `waitWorkflowRun` call holds the request open. */
    workflowRunWaitMs?: number;
  };
}

export type SubSessionRole =
  | 'implementation'
  | 'coordinator'
  | 'reviewer'
  | 'supervisor'
  | 'research'
  | 'planning';

/**
 * A JSON Schema, as the SDK carries one.
 *
 * Deliberately structural rather than a modelled AST: the server owns the
 * dialect (`ah_rest_server::output_schema`), and a second, narrower model here
 * would be a second opinion about what a schema IS — the class of divergence
 * this milestone exists to remove.
 */
export type JsonSchema = Record<string, unknown> | boolean;

type PrimitiveOf<T> = T extends 'string'
  ? string
  : T extends 'number' | 'integer'
    ? number
    : T extends 'boolean'
      ? boolean
      : T extends 'null'
        ? null
        : unknown;

type InferArray<S> = S extends { items: infer I } ? Array<InferSchema<I>> : unknown[];

type InferObject<S> = S extends { properties: infer P }
  ? S extends { required: readonly (infer R extends string)[] }
    ? { [K in Extract<keyof P, R>]: InferSchema<P[K]> } & {
        [K in Exclude<keyof P, R>]?: InferSchema<P[K]>;
      }
    : { [K in keyof P]?: InferSchema<P[K]> }
  : Record<string, unknown>;

/**
 * The TypeScript type a JSON Schema describes.
 *
 * This is what makes a declared shape checkable at COMPILE time as well as at
 * run time. A loop that reads `result.verdict` from a schema that declares no
 * `verdict` does not compile — which is the earliest possible moment to catch
 * the mistake the milestone is about, and the only one that costs nothing.
 *
 * A schema whose `properties` are absent widens to `Record<string, unknown>`,
 * because a schema that declares no properties genuinely constrains no field
 * names. That is a real limit, not an oversight: the guarantee is only as
 * strong as the schema the caller wrote.
 */
export type InferSchema<S> = S extends { enum: readonly (infer E)[] }
  ? E
  : S extends { const: infer C }
    ? C
    : S extends { type: 'object' }
      ? InferObject<S>
      : S extends { type: 'array' }
        ? InferArray<S>
        : S extends { type: infer T }
          ? PrimitiveOf<T>
          : unknown;

/** One failing path in a result the server refused. */
export interface SchemaViolation {
  path: string;
  message: string;
}

/**
 * A capability the work NEEDS, in the vocabulary the executor fleet already
 * advertises (Executor-Enrollment.md §"Capability advertisement").
 *
 * Two spellings, one server-side type. The short form is what a plan usually
 * writes; the explicit one is available when a version range, a non-equality
 * attribute constraint or a scope is genuinely needed.
 */
export interface RequiredFeature {
  /** Canonical `<group>.<name>`, e.g. `os.windows`. Alias: `name`. */
  feature?: string;
  /** Same field, the explicit spelling. */
  name?: string;
  /** Semver range the advertised feature version must satisfy. Default `*`. */
  versionReq?: string;
  /** Sugar for equality constraints: `{ os: 'windows' }`. */
  attributes?: Record<string, unknown>;
  /** The explicit constraint list, for `oneOf` / `contains`. */
  attributeConstraints?: Array<Record<string, unknown>>;
}

/**
 * The full agent choice a spawn may name instead of a bare agent name — the
 * agent software plus the operator's model (`--model`) and launcher settings.
 *
 * Structural rather than modelled field by field: the server owns the shape
 * (`AgentChoice` in `ah-domain-types`) and accepts exactly what a task's
 * `agents[]` accepts.
 */
export interface AgentChoiceRequest {
  agent: string | { software: string; version?: string };
  model: string;
  count?: number;
  settings?: Record<string, unknown>;
  displayName?: string;
}

/**
 * Where a sub-session works, when it should not work in the task's own
 * workspace.
 *
 * - `{ workingCopy }` asks the daemon to provision a workspace of the session's
 *   own when it starts — `worktree`, `cow-overlay` or `isolated`, through the
 *   `fsSnapshots` provider when one is named — exactly as it provisions a task
 *   created with `--working-copy`; `branch` names the branch its checkout
 *   starts on. The session record then names that workspace
 *   (`task.labels['ah.workspace.*']`, `workspace.mountPath`), so a loop learns
 *   where the agent works from the server, never from a prompt.
 * - `{ sameAs }` starts the session in the workspace another sub-session of the
 *   same task was provisioned — a continuation working on its predecessor's
 *   tree.
 * - `{ path }` starts the session in a directory the caller names, which the
 *   server accepts only when it is exactly the root of a LINKED git worktree
 *   of the task's own repository (`git worktree list`) — the coordinator
 *   worktree a conflict resolver works in. A subdirectory, the main checkout
 *   and any other path are refused: a task-scoped token must not be able to
 *   start an agent anywhere on the host.
 */
export type SubSessionWorkspace =
  | { workingCopy: string; fsSnapshots?: string; branch?: string }
  | { sameAs: string }
  | { path: string };

export interface SpawnSessionRequest<S extends JsonSchema = JsonSchema> {
  role: SubSessionRole;
  prompt: string;
  /**
   * Where this session works; absent, the task's own workspace. See
   * {@link SubSessionWorkspace}.
   */
  workspace?: SubSessionWorkspace;
  /**
   * The launch slot this session takes in the task's launch envelope — the
   * account an operator assigned to it at task creation. A slot the envelope
   * does not declare is refused; the slot names an assignment the operator
   * made, never a credential. Without one the session still runs under the
   * envelope's task-wide flags (sandbox, home isolation, default account).
   */
  launchSlot?: string;
  /**
   * What this session asks for of its task's execution contract, under the
   * child narrowing rules: repositories, capabilities and credential
   * references within the task's grants, a budget carved from what remains of
   * the task's, a shorter `max-runtime`. Anything wider, or a change to an
   * envelope field, is refused with field-level diagnostics.
   */
  execution?: Record<string, unknown>;
  /**
   * The agent CLI this session runs.
   *
   * Absent, the server falls back to the task's first session and then to its
   * own default. That fallback is right for a loop that has no opinion, but a
   * loop the operator ran with `--agent <name>` DOES have one — and without
   * this field it could not express it, so every phase it spawned ran the
   * default agent whatever the operator asked for.
   */
  agent?: string | AgentChoiceRequest;
  /**
   * Extra DAG edges into this session — merge parents, never the spawner's own
   * edge.
   *
   * The spawner's edge is recorded by the SPAWN HELPER, not by the caller:
   * `ah-lib/loops/spawn-parentage.ts` resolves the enclosing session once and
   * `runSession` applies it to every request. Leaving it to call sites is what
   * produced the gap this field exists to close — the field was read by the
   * server from the day it was added and set by nothing, so every `ah-lib`
   * fan-out created sessions with no recorded parent.
   *
   * What a caller legitimately adds here is a dependency edge the spawn helper
   * cannot know about: the supervisor in §"Loop driver patterns" naming every
   * reviewer whose verdict it must read. Those are UNIONED with the spawner's
   * edge rather than replacing it.
   */
  parentSessionIds?: string[];
  continuesFrom?: string;
  /**
   * Text placed in front of `prompt`, separated by a blank line.
   *
   * It was called `compactionPrompt`, and that name claimed something the
   * server does not do. The handler's entire treatment of this field is
   * `format!("{prefix}\n\n{prompt}")`
   * (`crates/ah-rest-server/src/handlers/sdk.rs`): nothing is compacted,
   * nothing is summarised, and no context window is consulted — with or
   * without `continuesFrom`. A reader looking for a compaction surface found
   * this field and concluded one existed.
   *
   * The old spelling is still accepted on the wire so an older client keeps
   * working; it means exactly this and nothing more.
   *
   * @see continuesFrom for the field that actually records a continuation.
   */
  promptPrefix?: string;
  /**
   * @deprecated The former name of {@link promptPrefix}. It never controlled
   * compaction. Accepted so an older caller is not broken; write
   * `promptPrefix` in new code.
   */
  compactionPrompt?: string;
  labels?: Record<string, string>;
  metadata?: unknown;
  timeoutMinutes?: number;
  /**
   * The shape this session's result must have.
   *
   * Declaring it is what lets a Manager READ the answer instead of parsing it
   * back out of prose. The server validates `submitResult` against it
   * synchronously and hands the failing paths back to the still-running
   * session, so the agent repairs in the context that produced the output.
   */
  outputSchema?: S;
  /**
   * Rejected submissions this session may make before it terminates `failed`
   * with reason `output_schema_unsatisfied`. Defaults to 2.
   */
  outputRepairAttempts?: number;
  /**
   * What this work NEEDS — never which machine to use.
   *
   * Matched as a conjunction with the fleet the task was created with, so it
   * can only narrow the reachable set. A requirement no fleet member
   * advertises is a `409 no_matching_executor` naming the missing feature, not
   * a provisioned executor.
   */
  requires?: RequiredFeature[];
  /**
   * Which CLASS of agent this work deserves, resolved through the agents[] the
   * task was created with.
   *
   * Naming `heavy` is a judgment about the work; naming a model would be an
   * escalation. Mutually exclusive with `agent`, and an unknown tier is
   * refused rather than resolved to the most capable agent. Nothing the server
   * returns says which agent or model a tier resolved to.
   */
  tier?: string;
  /**
   * How this session's workspace is isolated from its siblings'.
   *
   * Absent, the session inherits the working-copy mode of the task's first
   * session — in place for a task that has none, which is what an `ah exec`
   * workflow run is. Siblings that must not see each other's edits (speculative
   * research exploring answers that exclude one another) ask for their own
   * workspace here; the daemon releases it when the session is stopped or
   * cancelled, which is what makes cancelling a branch release it. `inherit`
   * continues `continuesFrom`'s work where its files are.
   *
   * Mutually exclusive with {@link workspace} (the server answers `400`): a
   * `workspace` tree outlives its session and is released by the loop with
   * the cleanup token on the session record, this one is released with the
   * session.
   */
  workingCopy?: WorkingCopyMode;
}

/**
 * The working-copy modes a sub-session may request: the CLI's `--working-copy`
 * values, plus `inherit`, which continues the session named by `continuesFrom`
 * in the workspace it holds (that session must have ended its turn) and takes
 * over holding it.
 */
export type WorkingCopyMode = 'in-place' | 'isolated' | 'worktree' | 'cow-overlay' | 'inherit';

/** What became of one candidate answer's speculative exploration. */
export type ExplorationState = 'queued' | 'exploring' | 'kept' | 'pruned';

/** One candidate answer under exploration (`specs/Agent-Feedback.md` § "Speculative exploration"). */
export interface ExploredAnswer {
  /** The id of one of the request's options. */
  answer: string;
  /** The session exploring it; absent while queued. */
  sessionId?: string;
  state: ExplorationState;
  /**
   * On a kept answer: the session continuing its research under the narrowed
   * brief, in the workspace the explorer held.
   */
  continuationId?: string;
}

/**
 * The speculation a pending feedback request carries: every candidate answer
 * under exploration, the session exploring each, and the bound in force.
 *
 * Recorded on the request rather than implied by which sessions are running,
 * so it stays readable after those sessions exit — pruning cancels them.
 */
export interface FeedbackExploration {
  maxConcurrent: number;
  answers: ExploredAnswer[];
}

export interface TaskSessionInfo<R = unknown> {
  id: string;
  role?: string;
  status: string;
  /**
   * The session's task record. `labels` carries server-owned facts such as the
   * workspace the executor provisioned (`ah.workspace.*`).
   */
  task?: { prompt?: string; labels?: Record<string, string> };
  /** Where the session works, as its record names it. */
  workspace?: { mountPath?: string; snapshotProvider?: string };
  parentSessionIds?: string[];
  continuesFrom?: string;
  prompt?: string;
  /**
   * The session's VALIDATED result, or `null`/absent when it submitted none,
   * never satisfied its `outputSchema`, or did not succeed.
   *
   * Typed from the schema the session was spawned with, so a loop that reads a
   * field the schema does not declare fails to compile.
   */
  result?: R | null;
}

export interface LoopStateRead {
  stateJson: unknown;
  etag: string;
}

/**
 * What a node's own failure means.
 *
 * `fail` is the default and that default is load-bearing. `retry` re-runs a
 * session that may already have pushed a commit, opened a PR, or sent a
 * notification — side effects that live outside the graph and are not undone
 * by the retry. It is correct for a node whose only output is its `result`
 * (review, triage, research) and wrong for one that acts on the world.
 */
export type NodeFailurePolicy = 'fail' | 'retry' | 'skip';

/**
 * One unit of work in a plan.
 *
 * Note what is absent, and note that it is absent on purpose: no agent, no
 * model, no executor, no sandbox. Those come from the parent task's envelope,
 * which is what keeps a prompt-injected Manager from escalating to hardware or
 * a model the user did not authorize. The server refuses a node that names one
 * rather than silently ignoring the field.
 */
export interface TaskGraphNode {
  id: string;
  role: SubSessionRole;
  /**
   * The work. `{{ inputs.<depId> }}` and `{{ inputs.<depId>.<path> }}` resolve
   * to that dependency's VALIDATED result — `dependsOn` binds the data as well
   * as the order. A template naming something that is not a dependency is
   * refused at submission; a dependency that produced nothing is an error at
   * admission, never an empty string.
   */
  prompt: string;
  dependsOn?: string[];
  outputSchema?: JsonSchema;
  onFailure?: NodeFailurePolicy;
  /** Only meaningful with `onFailure: 'retry'`; refused otherwise. */
  maxAttempts?: number;
  onExhausted?: 'fail' | 'skip';
  /**
   * What this node NEEDS. Not a hole in the envelope above — the reason the
   * envelope can be stated at all. An MSI must be built on Windows, and a node
   * that cannot say so is one whose Windows build lands on Linux and whose
   * failure is read as a code defect.
   */
  requires?: RequiredFeature[];
  /** Which class of agent this node deserves — `heavy`, not a model name. */
  tier?: string;
}

export interface TaskGraph {
  nodes: TaskGraphNode[];
  /** Shared schemas an `outputSchema` may reach with `{ $ref: '#/schemas/X' }`. */
  schemas?: Record<string, JsonSchema>;
}

export type NodeStatus = 'pending' | 'running' | 'succeeded' | 'failed' | 'skipped' | 'deferred';

export interface NodeState {
  id: string;
  role: string;
  status: NodeStatus;
  dependsOn: string[];
  attempts: number;
  sessionId?: string;
  /**
   * ABSENT — not `null`, not `{}` — unless the node succeeded and recorded one.
   * A `skipped` node has no result and nothing downstream may read one.
   */
  result?: unknown;
  reason?: string;
  /**
   * Why this node could not be PLACED, when that is why it failed.
   *
   * Typed rather than folded into `reason`, because "unsatisfiable placement
   * reaches the Manager as a typed error" is the point: a Manager that has to
   * regex a sentence to learn `os.windows` was missing behaves differently the
   * day someone rewords the sentence. Absent for every other outcome.
   *
   * It names the FEATURE, never the executor — knowing that no host advertises
   * `os.windows` is actionable; knowing which hosts were considered is the
   * fleet enumeration the SDK does not grant.
   */
  unmet?: Array<{ name: string; reason: string }>;
}

/**
 * The convergence gate, over the graph.
 *
 * **Counts `succeeded` reviewer nodes only.** A `skipped`, `failed` or
 * `deferred` reviewer is neither a clean review nor a dirty one: it does not
 * contribute to the ≥2-distinct-reviewers requirement and it does not satisfy
 * it. Without that, `onFailure: 'skip'` becomes a way to manufacture
 * convergence — a campaign whose reviewers keep timing out would skip its way
 * to two "clean" rounds and declare the work done.
 */
export interface GraphConvergence {
  cleanReviewers: number;
  dirtyReviewers: number;
  uncountedReviewers: Array<{ id: string; status: NodeStatus; reason?: string }>;
  requiredCleanReviewers: number;
  converged: boolean;
  /** Nothing left to run, and not clean. The campaign is stuck, and says why. */
  stalled: boolean;
  reason?: string;
}

export interface GraphRead {
  graph: TaskGraph;
  etag: string;
  nodes: NodeState[];
  halted?: string;
  convergence: GraphConvergence;
}

export interface GraphWrite {
  etag: string;
  nodes: NodeState[];
  halted?: string;
  convergence: GraphConvergence;
}

export interface AppendMilestoneEntryRequest {
  type:
    | 'deliverable_marked_done'
    | 'milestone_started'
    | 'milestone_completed'
    | 'manager_note'
    | 'supervisor_decision';
  milestoneId: string;
  payload: unknown;
}

export interface MemoryFile {
  filename: string;
  content?: string;
  size: number;
  etag: string;
}

export interface MemorySearchMatch {
  filename: string;
  snippet: string;
  score: number;
}

export interface NotificationRequest {
  category: 'status' | 'completion' | 'blocker' | 'info';
  urgency: 'low' | 'medium' | 'high';
  title: string;
  body: string;
  links?: Array<{ label: string; href: string }>;
}

/**
 * Thinking modality for {@link TaskOrchestrationSDK.ask}, in the same
 * vocabulary as the `ah ask` flags. Defaults to `deep-research`, matching the
 * review default in `Spec-Writing.md`.
 */
export type AskModality = 'instant' | 'deep-think' | 'deep-research';

/**
 * One ask. Every field mirrors an `ah ask` flag — deliberately including no
 * credential of any kind. Which browser profile is authenticated, whether a
 * login must be re-acquired, and how a third-party agent's session is driven
 * are resolved server-side; the caller names providers and a modality.
 */
export interface AskRequest<S extends JsonSchema = JsonSchema> {
  prompt: string;
  /** Restrict to one chat service. */
  service?: string;
  /** Fan out to every online service with a configured browser profile. */
  all?: boolean;
  /** Also query local agents with active credentials. */
  withAgents?: boolean;
  /** Query only local agents. */
  onlyAgents?: boolean;
  include?: string[];
  exclude?: string[];
  /** Permit managed login acquisition when a profile's session has expired. */
  allowLogin?: boolean;
  model?: string;
  browserProfile?: string;
  timeoutSeconds?: number;
  stream?: boolean;
  modality?: AskModality;
  /** Temporary chat: no cross-conversation memory, required for reviewer independence. */
  incognito?: boolean;
  /**
   * The shape the answer must have.
   *
   * The server asks the providers for it, validates every answer before
   * returning, and reports a provider that could not comply through that
   * result's `error`. The schema NEVER widens what an ask can reach — it is a
   * parsing contract, not a capability.
   */
  schema?: S;
  /**
   * Times a provider whose answer did not validate is re-asked with the errors
   * fed back, before it is reported as unable to comply. Defaults to 2.
   */
  schemaRepairAttempts?: number;
}

/** One provider's answer, in the shape `ah ask --json` prints. */
export interface AskProviderResult<V = unknown> {
  provider: string;
  content: string;
  model?: string;
  durationMs?: number;
  error?: string | null;
  conversationId?: string | null;
  /**
   * The VALIDATED answer, present only when the ask declared a `schema` AND
   * this provider satisfied it. A provider that could not is reported through
   * `error` with no `value`, so a three-of-four fan-out is still a success that
   * names the one that could not.
   */
  value?: V;
}

export interface AskResponse<V = unknown> {
  results: Array<AskProviderResult<V>>;
  /** Asks this task has spent, so a long campaign can see the ceiling coming. */
  asksSpent: number;
  askLimit: number;
}

/**
 * `GET /tasks/{taskId}/budget` — the spend ceiling a loop can see BEFORE it
 * hits it. `Task-Orchestration-SDK.md` §"Spend budget".
 *
 * `total: null` is uncapped, and so is `remaining: null` — JSON has no
 * `Infinity` literal, so the uncapped case is spelled the same way in both
 * fields rather than in two encodings.
 *
 * There is no writing counterpart. Spend is an infrastructure decision, like
 * the fleet or the model: the ceiling is set at task creation, and a Manager
 * that wants more asks the user through `feedback.ask`.
 */
export interface Budget {
  unit: 'tokens' | 'usd';
  total: number | null;
  spent: number;
  remaining: number | null;
  /** Admitted-but-unfinished work. Admission consults `remaining - reserved`. */
  reserved: number;
  breakdown: { asks: number; sessions: number };
}

export interface TaskOrchestrationSdkOptions {
  baseUrl?: string;
  token?: string;
  taskId?: string;
  /**
   * The session this SDK runs in, which every feedback request it creates
   * names. Defaults to `AH_SESSION_ID`, the variable every session's
   * processes inherit.
   */
  sessionId?: string;
  fetch?: typeof fetch;
}

/**
 * A feedback request was about to be created with no session to name.
 *
 * Every feedback request names the session that asks it, so an async request
 * is an inbox item of that session, and the server refuses one without
 * `sessionId` with `400` (`specs/Agent-Feedback.md` § "Wire contract"). The
 * SDK refuses it first, without calling the server, when neither the request,
 * the `sessionId` option nor `AH_SESSION_ID` names one.
 */
export class FeedbackSessionRequired extends Error {
  constructor() {
    super(
      'a feedback request must name the session that asks it: pass `sessionId` ' +
        '(on the request or the SDK options) or run inside a session (AH_SESSION_ID)',
    );
    this.name = 'FeedbackSessionRequired';
  }
}

/** A non-blank session id, or `undefined`. */
function nonBlankSession(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : undefined;
}

export class SdkError extends Error {
  override readonly name: string = 'SdkError';

  constructor(
    message: string,
    public readonly status: number,
    public readonly detail?: unknown,
  ) {
    super(message);
  }
}

export class SdkScopeViolation extends SdkError {
  override readonly name = 'SdkScopeViolation';
}

export class LoopStateConflict extends SdkError {
  override readonly name = 'LoopStateConflict';
}

/**
 * The `429` from `spawnSession` or `ask`: this work does not fit under the
 * task's spend ceiling.
 *
 * Thrown rather than returned because the work did NOT start. That is the
 * whole shape of the contract: admission is checked before work starts, so the
 * failure mode is "the next thing did not start" rather than "the thing that
 * was running got killed halfway" — a half-finished implementation session is
 * worse than none, because someone has to work out which half.
 *
 * `remaining` and `required` ride on the error so a Manager can decide between
 * splitting the work and asking the user to raise the ceiling; `available` is
 * `remaining - reserved`, which is the number admission actually consulted and
 * the reason a refusal can look surprising against `remaining` alone.
 */
export class BudgetExhausted extends SdkError {
  override readonly name = 'BudgetExhausted';

  constructor(
    message: string,
    status: number,
    detail: unknown,
    readonly unit: 'tokens' | 'usd',
    readonly remaining: number,
    readonly reserved: number,
    readonly available: number,
    readonly required: number,
  ) {
    super(message, status, detail);
  }
}

/**
 * The `400` from `putGraph`: this plan was refused, and here is which node.
 *
 * `cycle` is populated for `graph_cycle` and NAMES the loop rather than merely
 * reporting one — a Manager told only "your graph has a cycle" has to find it,
 * and a scheduler that spins instead is what this refusal exists to prevent.
 */
export class GraphRejected extends SdkError {
  override readonly name = 'GraphRejected';

  constructor(
    message: string,
    status: number,
    detail: unknown,
    public readonly error: string,
    public readonly cycle?: string[],
    public readonly node?: string,
  ) {
    super(message, status, detail);
  }
}

/**
 * The `422` from `submitResult`: this result did not satisfy the declared
 * shape, and here is exactly why.
 *
 * Thrown rather than returned because a session whose output was refused has
 * not produced its answer yet — a return value would let a caller carry on as
 * though it had. The concrete failing paths ride on the error so the agent can
 * repair its own output; `attemptsRemaining` tells it whether there is any
 * point in trying, and zero means the server has already failed the session.
 */
export class OutputSchemaRejected extends SdkError {
  override readonly name = 'OutputSchemaRejected';

  constructor(
    message: string,
    status: number,
    detail: unknown,
    readonly errors: SchemaViolation[],
    readonly attemptsRemaining: number,
  ) {
    super(message, status, detail);
  }
}

/**
 * A typed refusal from the operation API (or a typed failure on an operation
 * record). Discriminate on `code`, never on the message: `role_forbidden` and a
 * scope refusal are both 403 and call for different responses.
 */
export class OperationRejected extends SdkError {
  override readonly name = 'OperationRejected';

  constructor(
    message: string,
    status: number,
    readonly body: ContractErrorBody,
  ) {
    super(message, status, body);
  }

  get code(): ContractErrorCode {
    return this.body.error;
  }
}

/**
 * The client-side half of capability negotiation: the server does not speak
 * the contract version this SDK writes, or does not execute the operation kind
 * asked for. Thrown BEFORE anything is sent, so nothing was recorded.
 */
export class UnsupportedContract extends SdkError {
  override readonly name = 'UnsupportedContract';

  constructor(
    message: string,
    readonly code: 'unsupported_contract_version' | 'unsupported_operation_kind',
    readonly supported: readonly (string | number)[],
  ) {
    super(message, 0, { error: code, supported });
  }
}

/**
 * `waitOperation` settled on something other than `succeeded`. Failed,
 * cancelled, blocked and deferred operations supply NO result; the record and
 * its typed `error` (e.g. `placement_unsatisfied` with `unmet`) ride on the
 * error so a caller can decide whether to resume, re-key, or stop.
 */
export class OperationNotSucceeded extends SdkError {
  override readonly name = 'OperationNotSucceeded';

  constructor(readonly operation: OperationRecord) {
    super(
      `operation ${operation.id} (${operation.key}) is ${operation.status}` +
        (operation.error ? `: ${operation.error.error}: ${operation.error.detail}` : ''),
      0,
      operation,
    );
  }
}

/** `waitOperation`'s own deadline passed before the operation settled. */
export class OperationWaitTimeout extends SdkError {
  override readonly name = 'OperationWaitTimeout';

  constructor(readonly operation: OperationRecord) {
    super(`operation ${operation.id} is still ${operation.status}`, 0, operation);
  }
}

/**
 * `waitWorkflowRun` settled on something other than `succeeded`: the run
 * failed, was cancelled, or is BLOCKED (a budget ran out, a condition is
 * unknown, an operation it waits on is blocked). A failed or blocked run has
 * no output; its `error`, `blockers` and `completion` evidence ride on the
 * error so a caller can decide what to do.
 */
export class WorkflowRunNotSucceeded extends SdkError {
  override readonly name = 'WorkflowRunNotSucceeded';

  constructor(readonly view: WorkflowRunView) {
    const run = view.run;
    const why =
      run.error !== undefined
        ? `: ${run.error.error}: ${run.error.detail}`
        : run.blockers !== undefined && run.blockers.length > 0
          ? `: ${run.blockers[0]!.code}: ${run.blockers[0]!.detail}`
          : '';
    super(`workflow run ${run.id} (${run.key}) is ${run.status}${why}`, 0, view);
  }
}

/** `waitWorkflowRun`'s own deadline passed before the run settled. */
export class WorkflowRunWaitTimeout extends SdkError {
  override readonly name = 'WorkflowRunWaitTimeout';

  constructor(readonly view: WorkflowRunView) {
    super(`workflow run ${view.run.id} is still ${view.run.status}`, 0, view);
  }
}

/**
 * A definition {@link TaskOrchestrationSDK.startWorkflowRun} refused BEFORE
 * sending it: the SDK's port of the server's validator found `diagnostics`
 * against the negotiated workflow-graph contract and the asset bundle.
 */
export class WorkflowDefinitionRejected extends SdkError {
  override readonly name = 'WorkflowDefinitionRejected';

  constructor(readonly diagnostics: GraphDiagnostic[]) {
    const first = diagnostics[0];
    super(
      `the workflow definition has ${diagnostics.length} problem(s)` +
        (first ? `; first: ${first.code} at '${first.field}': ${first.message}` : ''),
      0,
      diagnostics,
    );
  }
}

/**
 * What {@link TaskOrchestrationSDK.startWorkflowRun} runs: a definition and
 * the bytes of the assets it pins — exactly the `WorkflowGraph` that
 * `@agent-harbor/workflow-sdk`'s `defineGraph` returns (its `layout` is not
 * sent: layout is not execution identity).
 */
export interface WorkflowRunGraph {
  definition: unknown;
  /** Asset path → bytes (a `defineGraph` result's Map) or UTF-8 text. */
  assets?: ReadonlyMap<string, Uint8Array> | Readonly<Record<string, string>>;
}

/** Options of {@link TaskOrchestrationSDK.startWorkflowRun}. */
export interface StartWorkflowRunOptions {
  /** The run's stable key. A retry with the same key and request returns the same run. */
  key: string;
  /** The workflow's input, validated against its `inputSchema` by the server. */
  input?: unknown;
}

/** Options of {@link TaskOrchestrationSDK.startOperation}. */
export interface StartOperationOptions {
  /**
   * The directory a `script` request's path-string `asset` is resolved
   * against. Default: the current working directory.
   */
  assetRoot?: string;
}

/** Options of {@link pinScriptAsset}. */
export interface PinScriptAssetOptions {
  /** The directory `path` is resolved against. Default: the current working directory. */
  assetRoot?: string;
  /** The interpreter to run the script with. Default: inferred from the extension. */
  interpreter?: ScriptInterpreter;
}

/** The body of {@link TaskOrchestrationSDK.deliverWaitEvent}; `contractVersion` is added by the SDK. */
export interface DeliverWaitEventInput {
  event: string;
  eventId: string;
  correlation?: string;
  payload?: unknown;
}

/** Why {@link readScriptAsset} refused to read an asset. */
export type ScriptAssetErrorReason = 'outside_root' | 'unreadable';

/** A script asset that could not be read from its asset root. */
export class ScriptAssetError extends Error {
  constructor(
    message: string,
    /** `outside_root`: the path, or a symlink on it, leads out of the root; `unreadable`: no such file, or an I/O error. */
    readonly reason: ScriptAssetErrorReason,
    options?: { cause?: unknown },
  ) {
    super(message, options);
    this.name = 'ScriptAssetError';
  }
}

/**
 * Read a script asset's bytes from under `assetRoot` (default: the current
 * directory), never from outside it.
 *
 * `path` is joined to the root and then resolved with `realpath`, symlinks
 * included, and the result must lie strictly inside the root's own real
 * path: `../x`, an absolute path, or a symlink (anywhere on the path) whose
 * target leaves the root is refused with {@link ScriptAssetError}
 * (`outside_root`) instead of read. A lexical check is not enough, because a
 * symlink inside the root can name any file on the machine, and the bytes
 * read here are sent to a server and run on an executor.
 *
 * Node-only. The node modules are imported dynamically so the SDK module
 * still loads in a browser bundle, where only inline assets can be used.
 */
export async function readScriptAsset(
  path: string,
  options: { assetRoot?: string } = {},
): Promise<Uint8Array> {
  const [{ readFile, realpath }, { resolve, sep }] = await Promise.all([
    import('node:fs/promises'),
    import('node:path'),
  ]);
  const requestedRoot = resolve(options.assetRoot ?? process.cwd());
  let root: string;
  let location: string;
  try {
    root = await realpath(requestedRoot);
    location = await realpath(resolve(root, path));
  } catch (error) {
    throw new ScriptAssetError(
      `cannot read script asset '${path}' under ${requestedRoot}: ${error instanceof Error ? error.message : String(error)}`,
      'unreadable',
      { cause: error },
    );
  }
  if (!location.startsWith(root.endsWith(sep) ? root : root + sep)) {
    throw new ScriptAssetError(
      `script asset '${path}' resolves to ${location}, outside its asset root ${root}`,
      'outside_root',
    );
  }
  try {
    return await readFile(location);
  } catch (error) {
    throw new ScriptAssetError(
      `cannot read script asset '${path}' (${location}): ${error instanceof Error ? error.message : String(error)}`,
      'unreadable',
      { cause: error },
    );
  }
}

/**
 * Pin a script asset from a file: read it, digest its bytes and settle its
 * interpreter, producing the {@link ScriptAsset} a `script` operation carries.
 *
 * `path` is read from under `assetRoot` (default: the current directory) by
 * {@link readScriptAsset}, which refuses anything that resolves outside it;
 * the asset records `path` exactly as given, because the server treats it as
 * descriptive identity and refuses anything that is not a plain relative
 * `/`-separated path. The interpreter is `options.interpreter` when given,
 * otherwise inferred from the extension (`.mjs`/`.js`/`.cjs` → node, `.py` →
 * python, `.sh`/`.bash` → bash); a path that implies none is refused with an
 * Error naming it, before anything is read or sent.
 *
 * The file must be valid UTF-8: the digest is of its bytes, and the server
 * re-derives it from the UTF-8 encoding of `content`, so a lossy decode would
 * produce an asset the server refuses (`asset_unavailable`). A leading BOM is
 * kept for the same reason.
 *
 * Node-only, like {@link readScriptAsset}.
 */
export async function pinScriptAsset(
  path: string,
  options: PinScriptAssetOptions = {},
): Promise<ScriptAsset> {
  const interpreter = options.interpreter ?? inferScriptInterpreter(path);
  if (interpreter === undefined) {
    throw new Error(
      `cannot infer the interpreter of script asset '${path}' from its extension ` +
        `(known: .mjs, .js, .cjs, .py, .sh, .bash); pass interpreter explicitly`,
    );
  }
  if (!SCRIPT_INTERPRETERS.includes(interpreter)) {
    throw new Error(
      `script asset '${path}' names unknown interpreter '${String(interpreter)}' ` +
        `(known: ${SCRIPT_INTERPRETERS.join(', ')})`,
    );
  }
  const readOptions: { assetRoot?: string } = {};
  if (options.assetRoot !== undefined) readOptions.assetRoot = options.assetRoot;
  const bytes = await readScriptAsset(path, readOptions);
  let content: string;
  try {
    // `fatal` refuses invalid UTF-8 instead of substituting U+FFFD, and
    // `ignoreBOM` keeps a leading BOM in the text, so `content`'s UTF-8
    // encoding is byte-for-byte the file and the digest below matches it.
    content = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch (error) {
    throw new Error(`script asset '${path}' is not valid UTF-8`, { cause: error });
  }
  return { path, digest: bytesDigest(bytes), interpreter, content };
}

/**
 * Turn a {@link StartOperationRequest} into its wire body: a `script` request
 * whose `asset` is a path string gets its asset pinned (and loses the
 * top-level `interpreter`, which only steered the pin); every other request
 * passes through unchanged.
 */
async function resolveOperationRequest<S extends JsonSchema>(
  request: StartOperationRequest<S>,
  options: StartOperationOptions,
): Promise<CreateOperationRequest<S>> {
  if (request.kind !== 'script' || typeof request.asset !== 'string') {
    return request as CreateOperationRequest<S>;
  }
  const { asset, interpreter, ...rest } = request as StartOperationRequest<S> & {
    asset: string;
    interpreter?: ScriptInterpreter;
  };
  const pinOptions: PinScriptAssetOptions = {};
  if (options.assetRoot !== undefined) pinOptions.assetRoot = options.assetRoot;
  if (interpreter !== undefined) pinOptions.interpreter = interpreter;
  return { ...rest, kind: 'script', asset: await pinScriptAsset(asset, pinOptions) };
}

export interface WaitOperationOptions {
  /** Overall deadline. Absent: wait until the operation settles. */
  timeoutMs?: number;
  signal?: AbortSignal;
}

/**
 * Server-side wait per round trip when the caller set no deadline: the
 * server's own default (`DEFAULT_WAIT_MILLIS` in
 * `crates/ah-rest-server/src/task_operations.rs`).
 */
const DEFAULT_SERVER_WAIT_MS = 30_000;
/** The server clamps any longer wait to this (`MAX_WAIT_MILLIS`). */
const MAX_SERVER_WAIT_MS = 60_000;
/**
 * The shortest interval between two wait requests for one unsettled
 * operation. Matches the interval at which the server re-reads an operation
 * while it holds a wait (`WAIT_POLL_INTERVAL` in
 * `crates/ah-rest-server/src/handlers/operations.rs`), so polling faster than
 * this could not observe a settlement any sooner. The Python client paces
 * with the same interval (`_MIN_WAIT_ROUND_TRIP_S`).
 */
const MIN_WAIT_ROUND_TRIP_MS = 200;

export class TaskOrchestrationSDK {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly fetchImpl: typeof fetch;
  private readonly sessionId: string | undefined;
  private discoveredTaskId: string | undefined;
  private negotiated: SdkContracts | undefined;

  constructor(options: TaskOrchestrationSdkOptions = {}) {
    const env = typeof process === 'undefined' ? undefined : process.env;
    const baseUrl = options.baseUrl ?? env?.['AH_SDK_BASE_URL'];
    const token = options.token ?? env?.['AH_SDK_TOKEN'];
    if (!baseUrl) {
      throw new Error('AH_SDK_BASE_URL is required');
    }
    if (!token) {
      throw new Error('AH_SDK_TOKEN is required');
    }
    this.baseUrl = normalizeBaseUrl(baseUrl);
    this.token = token;
    this.fetchImpl = options.fetch ?? fetch;
    this.discoveredTaskId = options.taskId;
    this.sessionId = nonBlankSession(options.sessionId ?? env?.['AH_SESSION_ID']);
  }

  async discover(): Promise<SdkCapabilities> {
    const capabilities = await this.request<SdkCapabilities>('/sdk');
    this.discoveredTaskId = capabilities.taskId;
    return capabilities;
  }

  /**
   * Negotiate the operations contract: confirm the server reads the version
   * this SDK writes, and learn which operation kinds it executes. Cached after
   * the first success.
   *
   * Throws {@link UnsupportedContract} against a server that does not speak
   * this version — including one that predates durable operations and reports
   * no `contracts` at all — so no request is sent that the server would
   * misread.
   */
  async negotiateContracts(): Promise<SdkContracts> {
    if (this.negotiated) return this.negotiated;
    const { contracts } = await this.discover();
    const versions = contracts?.operations.versions ?? [];
    if (!contracts || !versions.includes(OPERATIONS_CONTRACT_VERSION)) {
      throw new UnsupportedContract(
        `the server does not speak operations contract ${OPERATIONS_CONTRACT_VERSION}` +
          (versions.length > 0 ? ` (it reads ${versions.join(', ')})` : ' (it advertises none)'),
        'unsupported_contract_version',
        versions,
      );
    }
    this.negotiated = contracts;
    return contracts;
  }

  /**
   * Negotiate the workflow-graph contract: confirm the server reads the
   * `schemaVersion` this SDK's graph builder writes, and return the context a
   * definition must be validated against there — the node kinds and
   * expression operators the server reads and its `graphNodes`/`graphDepth`
   * limits ({@link validateWorkflowDefinition}).
   *
   * Throws {@link UnsupportedContract} against a server that does not read
   * this schema version (or predates workflow graphs), before any definition
   * is built for it.
   */
  async negotiateWorkflowGraph(): Promise<GraphValidationContext> {
    const discovered = await this.discover();
    const graph = discovered.contracts?.workflowGraph;
    const versions = graph?.schemaVersions ?? [];
    if (!graph || !versions.includes(WORKFLOW_GRAPH_SCHEMA_VERSION)) {
      throw new UnsupportedContract(
        `the server does not read workflow-graph schemaVersion ${WORKFLOW_GRAPH_SCHEMA_VERSION}` +
          (versions.length > 0 ? ` (it reads ${versions.join(', ')})` : ' (it advertises none)'),
        'unsupported_contract_version',
        versions,
      );
    }
    return {
      contract: graph,
      limits: { nodes: discovered.limits.graphNodes, depth: discovered.limits.graphDepth },
    };
  }

  /**
   * Start a durable operation under a stable key — or get back the one that
   * key already names.
   *
   * A retry with the same key and the same input returns the SAME operation
   * (`disposition: 'existing'`) and starts nothing; the same key with
   * different input throws {@link OperationRejected} `operation_key_conflict`.
   * A placement or budget refusal does not throw: the operation is recorded
   * `blocked`/`deferred` with a typed `error`, and {@link resumeOperation}
   * re-attempts it.
   *
   * A `script` request may name its asset by path (`asset: 'scripts/x.mjs'`,
   * optionally with `interpreter`); it is pinned with {@link pinScriptAsset}
   * against `options.assetRoot` BEFORE anything is sent, so an unreadable
   * file or an unknown extension costs no request at all.
   */
  async startOperation<const S extends JsonSchema = JsonSchema>(
    request: StartOperationRequest<S>,
    options: StartOperationOptions = {},
  ): Promise<StartedOperation<InferSchema<S>>> {
    const body = await resolveOperationRequest(request, options);
    const contracts = await this.negotiateContracts();
    if (!contracts.operations.kinds.includes(body.kind)) {
      throw new UnsupportedContract(
        `the server does not execute '${body.kind}' operations (it executes ${contracts.operations.kinds.join(', ') || 'none'})`,
        'unsupported_operation_kind',
        contracts.operations.kinds,
      );
    }
    const taskId = await this.taskId();
    return this.request<StartedOperation<InferSchema<S>>>(
      `/tasks/${encodeURIComponent(taskId)}/operations`,
      {
        method: 'POST',
        body: JSON.stringify({ contractVersion: OPERATIONS_CONTRACT_VERSION, ...body }),
      },
    );
  }

  /** The operation's durable record, reconciled with its execution. */
  async readOperation<R = unknown>(operationId: string): Promise<OperationRecord<R>> {
    return this.request<OperationRecord<R>>(this.operationPath(await this.taskId(), operationId));
  }

  /** Every operation of the task, optionally narrowed to one run or status. */
  async listOperations(
    filter: { runId?: string; status?: OperationStatus } = {},
  ): Promise<OperationRecord[]> {
    const taskId = await this.taskId();
    const query = new URLSearchParams();
    if (filter.runId !== undefined) query.set('runId', filter.runId);
    if (filter.status !== undefined) query.set('status', filter.status);
    const encoded = query.toString();
    const suffix = encoded.length > 0 ? `?${encoded}` : '';
    const response = await this.request<{ operations: OperationRecord[] }>(
      `/tasks/${encodeURIComponent(taskId)}/operations${suffix}`,
    );
    return response.operations;
  }

  /** What happened to the operation, in order. */
  async operationEvents(operationId: string): Promise<OperationEvent[]> {
    const response = await this.request<{ operationId: string; events: OperationEvent[] }>(
      `${this.operationPath(await this.taskId(), operationId)}/events`,
    );
    return response.events;
  }

  /**
   * Wait for the operation and return its VALIDATED result.
   *
   * Resolves only for `succeeded`. Any other settled status — failed,
   * cancelled, blocked, deferred — throws {@link OperationNotSucceeded}
   * carrying the record, because those supply no result and a caller that
   * carried on would be acting on work that did not happen. Each server-side
   * wait holds the request open up to the server's `operationWaitMs`; this
   * loops until the operation settles or `timeoutMs` passes
   * ({@link OperationWaitTimeout}).
   */
  async waitOperation<R = unknown>(
    operation: string | OperationRecord<R>,
    options: WaitOperationOptions = {},
  ): Promise<R> {
    const record = await this.waitOperationRecord<R>(operation, options);
    return record.result as R;
  }

  /**
   * {@link waitOperation}, returning the whole succeeded record. Pass the
   * record `startOperation` returned (rather than its id) to keep the result
   * type inferred from its `outputSchema`.
   */
  async waitOperationRecord<R = unknown>(
    operation: string | OperationRecord<R>,
    options: WaitOperationOptions = {},
  ): Promise<OperationRecord<R>> {
    const operationId = typeof operation === 'string' ? operation : operation.id;
    const taskId = await this.taskId();
    const deadline = options.timeoutMs === undefined ? undefined : Date.now() + options.timeoutMs;
    for (;;) {
      throwIfAborted(options.signal);
      const started = Date.now();
      // Ask the server to hold the request for the whole remaining time (or
      // its default), up to its maximum. The only thing that shrinks the
      // requested wait is the caller's own deadline.
      const remaining =
        deadline === undefined ? DEFAULT_SERVER_WAIT_MS : Math.max(0, deadline - started);
      const waitMs = Math.min(remaining, MAX_SERVER_WAIT_MS);
      const record = await this.request<OperationRecord<R>>(
        `${this.operationPath(taskId, operationId)}/wait?timeoutMs=${waitMs}`,
        options.signal ? { signal: options.signal } : {},
      );
      if (isSettledOperationStatus(record.status)) {
        if (record.status !== 'succeeded') {
          throw new OperationNotSucceeded(record as OperationRecord);
        }
        return record;
      }
      const now = Date.now();
      if (deadline !== undefined && now >= deadline) {
        throw new OperationWaitTimeout(record as OperationRecord);
      }
      // Pace an early answer. A server that answers without holding the
      // request (an older one, or a proxy that cuts long requests short)
      // would otherwise be polled as fast as the connection allows; this
      // keeps it to a handful of requests per second, and never sleeps past
      // the caller's deadline.
      let pause = MIN_WAIT_ROUND_TRIP_MS - (now - started);
      if (deadline !== undefined) pause = Math.min(pause, deadline - now);
      if (pause > 0) await sleep(pause, options.signal);
    }
  }

  /**
   * Cancel an unfinished operation, stopping its execution. Pass the ETag of
   * the record you decided on (`'*'` cancels whatever revision is current).
   */
  async cancelOperation(operationId: string, etag = '*'): Promise<OperationRecord> {
    return this.request<OperationRecord>(
      `${this.operationPath(await this.taskId(), operationId)}/cancel`,
      { method: 'POST', headers: { 'If-Match': etag } },
    );
  }

  /** Re-attempt a `blocked` or `deferred` operation's admission. */
  async resumeOperation(operationId: string, etag = '*'): Promise<OperationRecord> {
    return this.request<OperationRecord>(
      `${this.operationPath(await this.taskId(), operationId)}/resume`,
      { method: 'POST', headers: { 'If-Match': etag } },
    );
  }

  /**
   * Resolve an operation `blocked` with `effect_ambiguous`, after
   * establishing outside Agent Harbor whether its effect happened:
   * `{ outcome: 'performed', result }` settles it `succeeded`,
   * `{ outcome: 'notPerformed' }` returns it to `pending` so the effect is
   * attempted once more. Pass the ETag of the record you decided on (`'*'`
   * reconciles whatever revision is current). Any other status is refused
   * (`invalid_lifecycle_transition`).
   */
  async reconcileOperation(
    operationId: string,
    decision: ReconcileOperationRequest,
    etag = '*',
  ): Promise<OperationRecord> {
    return this.request<OperationRecord>(
      `${this.operationPath(await this.taskId(), operationId)}/reconcile`,
      { method: 'POST', headers: { 'If-Match': etag }, body: JSON.stringify(decision) },
    );
  }

  /**
   * Negotiate the workflow-run contract (GW4): confirm the server runs
   * workflow graphs under the contract version this SDK writes. Throws
   * {@link UnsupportedContract} against a server that does not, or that
   * predates workflow runs, before anything is sent.
   */
  async negotiateWorkflowRuns(): Promise<NonNullable<SdkContracts['workflowRuns']>> {
    const { contracts } = await this.discover();
    const runs = contracts?.workflowRuns;
    const versions = runs?.versions ?? [];
    if (!runs || !versions.includes(WORKFLOW_RUN_CONTRACT_VERSION)) {
      throw new UnsupportedContract(
        `the server does not run workflow graphs under contract ${WORKFLOW_RUN_CONTRACT_VERSION}` +
          (versions.length > 0 ? ` (it reads ${versions.join(', ')})` : ' (it advertises none)'),
        'unsupported_contract_version',
        versions,
      );
    }
    return runs;
  }

  /**
   * Start a durable run of a workflow graph under a stable key — or get back
   * the run that key already names.
   *
   * The definition is validated FIRST with this SDK's port of the server's
   * validator, against the negotiated workflow-graph contract and the asset
   * bundle; a definition it refuses throws {@link WorkflowDefinitionRejected}
   * and costs no request. The server validates again (it is the authority),
   * pins the definition and its assets for the run, and lowers it into rounds
   * of node instances, each operation node an operation of the task. A retry
   * with the same key and the same definition, assets and input returns the
   * SAME run (`disposition: 'existing'`); a different request under the key
   * throws {@link OperationRejected} `operation_key_conflict`.
   */
  async startWorkflowRun<O = unknown>(
    graph: WorkflowRunGraph,
    options: StartWorkflowRunOptions,
  ): Promise<StartWorkflowRunResponse<O>> {
    await this.negotiateWorkflowRuns();
    const context = await this.negotiateWorkflowGraph();
    const assets = workflowRunAssets(graph.assets);
    const diagnostics = validateWorkflowDefinition(graph.definition, {
      ...context,
      assets: new Map(Object.entries(assets)),
    });
    if (diagnostics.length > 0) throw new WorkflowDefinitionRejected(diagnostics);
    const body: Record<string, unknown> = {
      contractVersion: WORKFLOW_RUN_CONTRACT_VERSION,
      key: options.key,
      definition: graph.definition,
    };
    if (Object.keys(assets).length > 0) body['assets'] = assets;
    if (options.input !== undefined) body['input'] = options.input;
    const taskId = await this.taskId();
    return this.request<StartWorkflowRunResponse<O>>(
      `/tasks/${encodeURIComponent(taskId)}/workflow-runs`,
      { method: 'POST', body: JSON.stringify(body) },
    );
  }

  /**
   * The run and every node instance it materialized. Reading a run brings it
   * up to date: what its operations got to is folded in and whatever became
   * ready is started.
   */
  async readWorkflowRun<O = unknown>(runId: string): Promise<WorkflowRunView<O>> {
    return this.request<WorkflowRunView<O>>(this.workflowRunPath(await this.taskId(), runId));
  }

  /** Every workflow run of the task. */
  async listWorkflowRuns(): Promise<WorkflowRunRecord[]> {
    const taskId = await this.taskId();
    const response = await this.request<WorkflowRunList>(
      `/tasks/${encodeURIComponent(taskId)}/workflow-runs`,
    );
    return response.runs;
  }

  /**
   * Wait for the run to SUCCEED and return its view. Any other settled
   * status — failed, cancelled, or blocked — throws
   * {@link WorkflowRunNotSucceeded} carrying the view; the caller's own
   * deadline throws {@link WorkflowRunWaitTimeout}. Paced like
   * {@link waitOperationRecord}.
   */
  async waitWorkflowRunView<O = unknown>(
    run: string | { id: string },
    options: WaitOperationOptions = {},
  ): Promise<WorkflowRunView<O>> {
    const runId = typeof run === 'string' ? run : run.id;
    const taskId = await this.taskId();
    const deadline = options.timeoutMs === undefined ? undefined : Date.now() + options.timeoutMs;
    for (;;) {
      throwIfAborted(options.signal);
      const started = Date.now();
      const remaining =
        deadline === undefined ? DEFAULT_SERVER_WAIT_MS : Math.max(0, deadline - started);
      const waitMs = Math.min(remaining, MAX_SERVER_WAIT_MS);
      const view = await this.request<WorkflowRunView<O>>(
        `${this.workflowRunPath(taskId, runId)}/wait?timeoutMs=${waitMs}`,
        options.signal ? { signal: options.signal } : {},
      );
      if (isSettledWorkflowRunStatus(view.run.status)) {
        if (view.run.status !== 'succeeded') {
          throw new WorkflowRunNotSucceeded(view as WorkflowRunView);
        }
        return view;
      }
      const now = Date.now();
      if (deadline !== undefined && now >= deadline) {
        throw new WorkflowRunWaitTimeout(view as WorkflowRunView);
      }
      let pause = MIN_WAIT_ROUND_TRIP_MS - (now - started);
      if (deadline !== undefined) pause = Math.min(pause, deadline - now);
      if (pause > 0) await sleep(pause, options.signal);
    }
  }

  /** {@link waitWorkflowRunView}, returning the succeeded run's `output`. */
  async waitWorkflowRun<O = unknown>(
    run: string | { id: string },
    options: WaitOperationOptions = {},
  ): Promise<O | undefined> {
    const view = await this.waitWorkflowRunView<O>(run, options);
    return view.run.output;
  }

  /**
   * Cancel an unfinished run: it stops every node it still has in flight and
   * settles `cancelled` once none can act. Pass the run's ETag (`'*'` cancels
   * whatever revision is current); a terminal run answers
   * `invalid_lifecycle_transition`.
   */
  async cancelWorkflowRun(runId: string, etag = '*'): Promise<WorkflowRunView> {
    return this.request<WorkflowRunView>(
      `${this.workflowRunPath(await this.taskId(), runId)}/cancel`,
      { method: 'POST', headers: { 'If-Match': etag } },
    );
  }

  private workflowRunPath(taskId: string, runId: string): string {
    return `/tasks/${encodeURIComponent(taskId)}/workflow-runs/${encodeURIComponent(runId)}`;
  }

  /**
   * Deliver an event that `wait` operations correlate by name and
   * correlation key. Delivering the same `eventId` again is recognised as a
   * duplicate (`disposition: 'existing'`); the same id with different content
   * throws {@link OperationRejected} `operation_key_conflict`, and a full
   * buffer throws `event_buffer_full` (retryable — the server sends
   * `Retry-After`). The contract is negotiated first, as for operations.
   */
  async deliverWaitEvent(input: DeliverWaitEventInput): Promise<DeliverWaitEventResponse> {
    await this.negotiateContracts();
    const taskId = await this.taskId();
    const body: Record<string, unknown> = {
      contractVersion: OPERATIONS_CONTRACT_VERSION,
      event: input.event,
      eventId: input.eventId,
      payload: input.payload ?? null,
    };
    if (input.correlation !== undefined) body['correlation'] = input.correlation;
    return this.request<DeliverWaitEventResponse>(
      `/tasks/${encodeURIComponent(taskId)}/wait-events`,
      { method: 'POST', body: JSON.stringify(body) },
    );
  }

  /** The task's buffered and consumed wait events. */
  async listWaitEvents(): Promise<WaitEventRecord[]> {
    const taskId = await this.taskId();
    const response = await this.request<WaitEventList>(
      `/tasks/${encodeURIComponent(taskId)}/wait-events`,
    );
    return response.events;
  }

  private operationPath(taskId: string, operationId: string): string {
    return `/tasks/${encodeURIComponent(taskId)}/operations/${encodeURIComponent(operationId)}`;
  }

  async spawnSession<const S extends JsonSchema = JsonSchema>(
    request: SpawnSessionRequest<S>,
  ): Promise<TaskSessionInfo<InferSchema<S>>> {
    const taskId = await this.taskId();
    return this.request<TaskSessionInfo<InferSchema<S>>>(
      `/tasks/${encodeURIComponent(taskId)}/sub-sessions`,
      {
        method: 'POST',
        body: JSON.stringify(request),
      },
    );
  }

  /** Read the durable lifecycle state for a spawned session. */
  async readSession(sessionId: string, signal?: AbortSignal): Promise<TaskSessionInfo> {
    return this.request<TaskSessionInfo>(`/sessions/${encodeURIComponent(sessionId)}`, {
      ...(signal ? { signal } : {}),
    });
  }

  /**
   * Declare what this session produced.
   *
   * The callee's end of a declared shape. When the session was spawned with an
   * `outputSchema` the server validates synchronously and a failure comes back
   * as {@link OutputSchemaRejected} carrying the failing paths — to this
   * session, while it is still running, so it can repair its own output in the
   * context that produced it.
   *
   * Not role-gated: it writes only the calling session's own record.
   */
  async submitResult(sessionId: string, value: unknown): Promise<{ accepted: true }> {
    return this.request<{ accepted: true }>(`/sessions/${encodeURIComponent(sessionId)}/result`, {
      method: 'POST',
      body: JSON.stringify(value),
    });
  }

  async readTask(): Promise<Record<string, unknown>> {
    const taskId = await this.taskId();
    return this.request<Record<string, unknown>>(`/tasks/${encodeURIComponent(taskId)}`);
  }

  async readTaskSessions(): Promise<unknown> {
    const taskId = await this.taskId();
    return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/sessions`);
  }

  async readMilestones(): Promise<unknown> {
    const taskId = await this.taskId();
    return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/milestones`);
  }

  async readLoopState(): Promise<LoopStateRead> {
    const taskId = await this.taskId();
    return this.request<LoopStateRead>(`/tasks/${encodeURIComponent(taskId)}/loop-state`);
  }

  async writeLoopState(stateJson: unknown, etag: string): Promise<{ etag: string }> {
    const taskId = await this.taskId();
    return this.request<{ etag: string }>(`/tasks/${encodeURIComponent(taskId)}/loop-state`, {
      method: 'PUT',
      headers: { 'If-Match': etag },
      body: JSON.stringify(stateJson),
    });
  }

  /**
   * The plan, where every node has got to, and the convergence gate's count.
   *
   * Not role-gated: a reviewer reading the plan it is part of is how it learns
   * what it is reviewing. Reading is also what ADVANCES the plan — the server
   * folds in what every bound session did and starts whatever became ready, so
   * a stateless Manager's first act on waking is the same act that moves the
   * campaign forward.
   */
  async readGraph(): Promise<GraphRead> {
    const taskId = await this.taskId();
    return this.request<GraphRead>(`/tasks/${encodeURIComponent(taskId)}/graph`);
  }

  /**
   * The spend ceiling, what has gone, and what is left.
   *
   * Read it BEFORE composing a round rather than after taking a `429`: a
   * Manager that can see the ceiling coming can plan a shorter round, while one
   * that cannot has exactly two behaviours available to it — stop far too early,
   * or take a refusal in the middle of a review round and lose the round.
   *
   * Read-only. There is no `setBudget`: a Manager that wants more asks the user
   * through `feedback.ask`.
   */
  async budget(): Promise<Budget> {
    const taskId = await this.taskId();
    return this.request<Budget>(`/tasks/${encodeURIComponent(taskId)}/budget`);
  }

  /**
   * Submit the plan. Role-gated to `{manager, supervisor}`.
   *
   * A cycle is refused with `400 graph_cycle` naming the cycle. Iteration is
   * expressed by submitting a NEW graph for the next round, which keeps each
   * round individually inspectable and the scheduler's termination argument
   * trivial.
   *
   * `etag` defaults to `'*'` — the first submission of a task has nothing to
   * be concurrent with. Pass the ETag from `readGraph` for every submission
   * after that, or a second Manager's round silently replaces yours.
   */
  async putGraph(graph: TaskGraph, etag = '*'): Promise<GraphWrite> {
    const taskId = await this.taskId();
    return this.request<GraphWrite>(`/tasks/${encodeURIComponent(taskId)}/graph`, {
      method: 'PUT',
      headers: { 'If-Match': etag },
      body: JSON.stringify(graph),
    });
  }

  /**
   * Each item runs through every stage independently. **No barrier between
   * stages**: item A can be in review while item B is still implementing.
   *
   * Client-side, and that is the whole design — it emits a `TaskGraph` and
   * hands it to `putGraph`, adding no server surface of its own. It exists
   * because the shape is common enough that writing the node list by hand is
   * where the mistakes go.
   *
   * `pipeline` is the default and `parallel` is the exception, for a
   * wall-clock reason rather than a matter of taste: sub-session durations vary
   * by an order of magnitude, so a barrier costs the difference between the
   * fastest and slowest item in the round, repeated per stage, for every item.
   */
  pipeline<T>(
    items: readonly T[],
    ...stages: Array<(previous: TaskGraphNode | undefined, item: T, index: number) => TaskGraphNode>
  ): TaskGraph {
    const nodes: TaskGraphNode[] = [];
    items.forEach((item, index) => {
      let previous: TaskGraphNode | undefined;
      for (const stage of stages) {
        const node = stage(previous, item, index);
        // The edge is implied by the stage order, not written out per call —
        // an author who has to repeat `dependsOn` for every stage eventually
        // omits one, and an omitted edge is a barrier-free race rather than a
        // visible error.
        const dependsOn = node.dependsOn ?? (previous ? [previous.id] : []);
        const staged: TaskGraphNode = { ...node, dependsOn };
        nodes.push(staged);
        previous = staged;
      }
    });
    return { nodes };
  }

  /**
   * A barrier: `then` depends on all of them.
   *
   * Earn it. A barrier is right when a stage genuinely needs ALL of the
   * previous stage at once — deduplicating findings across reviewers before
   * verification, or an early exit when the total count is zero. "I need to
   * flatten the results first" is not such a case, and it is the most common
   * reason a barrier gets written.
   */
  parallel(nodes: readonly TaskGraphNode[], options?: { then?: TaskGraphNode }): TaskGraph {
    const fanOut = nodes.map(node => ({ ...node, dependsOn: node.dependsOn ?? [] }));
    const all: TaskGraphNode[] = [...fanOut];
    if (options?.then) {
      all.push({
        ...options.then,
        dependsOn: options.then.dependsOn ?? fanOut.map(node => node.id),
      });
    }
    return { nodes: all };
  }

  async appendMilestoneEntry(
    request: AppendMilestoneEntryRequest,
  ): Promise<Record<string, unknown>> {
    const taskId = await this.taskId();
    return this.request<Record<string, unknown>>(
      `/tasks/${encodeURIComponent(taskId)}/milestones/append`,
      {
        method: 'POST',
        body: JSON.stringify(request),
      },
    );
  }

  readonly memory = {
    read: async (filename: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}`,
      );
    },
    write: async (filename: string, content: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}`,
        {
          method: 'PUT',
          body: JSON.stringify({ content }),
        },
      );
    },
    append: async (filename: string, entry: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}/append`,
        {
          method: 'POST',
          body: JSON.stringify({ entry }),
        },
      );
    },
    search: async (query: string, limit = 5): Promise<MemorySearchMatch[]> => {
      const taskId = await this.taskId();
      const response = await this.request<{ results: MemorySearchMatch[] }>(
        `/tasks/${encodeURIComponent(taskId)}/memory/search`,
        {
          method: 'POST',
          body: JSON.stringify({ query, limit }),
        },
      );
      return response.results;
    },
  };

  readonly contextFiles = {
    list: async (): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/context-files`);
    },
    get: async (name: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
      );
    },
    put: async (name: string, content: string, etag?: string): Promise<unknown> => {
      const taskId = await this.taskId();
      const headers: Record<string, string> = {};
      if (etag) {
        headers['If-Match'] = etag;
      }
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
        {
          method: 'PUT',
          headers,
          body: JSON.stringify({ content }),
        },
      );
    },
    append: async (name: string, text: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}/append`,
        {
          method: 'POST',
          body: JSON.stringify({ text }),
        },
      );
    },
    remove: async (name: string): Promise<undefined> => {
      const taskId = await this.taskId();
      await this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
        {
          method: 'DELETE',
        },
      );
      return undefined;
    },
  };

  readonly feedback = {
    /**
     * Create a feedback request naming the session that asks it: the
     * request's own `sessionId`, else this SDK's session (the `sessionId`
     * option, else `AH_SESSION_ID`). With none, throws
     * {@link FeedbackSessionRequired} before calling the server.
     */
    queue: async (request: unknown): Promise<unknown> => {
      const body = (request ?? {}) as Record<string, unknown>;
      const sessionId = nonBlankSession(body['sessionId']) ?? this.sessionId;
      if (sessionId === undefined) {
        throw new FeedbackSessionRequired();
      }
      const taskId = await this.taskId();
      return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/feedback`, {
        method: 'POST',
        body: JSON.stringify({ ...body, sessionId }),
      });
    },
    ask: async (request: unknown): Promise<unknown> => this.feedback.queue(request),
    get: async (feedbackId: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}`,
      );
    },
    respond: async (feedbackId: string, response: unknown): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}/respond`,
        {
          method: 'POST',
          body: JSON.stringify(response),
        },
      );
    },
    /**
     * Record the speculative exploration of a request's candidate answers,
     * replacing the stored record. The server refuses a record the request or
     * its answer contradicts, and one that revives a pruned direction.
     */
    explore: async (feedbackId: string, exploration: FeedbackExploration): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}/exploration`,
        {
          method: 'PUT',
          body: JSON.stringify(exploration),
        },
      );
    },
    withdraw: async (feedbackId: string): Promise<undefined> => {
      const taskId = await this.taskId();
      await this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}`,
        {
          method: 'DELETE',
        },
      );
      return undefined;
    },
  };

  /**
   * Put a question to the configured providers and get every answer back.
   *
   * Unscoped by design: an ask belongs to no task's workspace, so it posts to
   * `/ask` rather than under `/tasks/:id` — which also means it needs no
   * `discover()` round-trip to learn a task id first.
   *
   * A provider that failed comes back as a result carrying `error`, not as a
   * thrown exception; a fan-out where three of four answered is a success. A
   * throw means the ask could not be attempted at all — no engine configured,
   * no providers available, or the task's ask ceiling reached (429).
   */
  async ask<const S extends JsonSchema = JsonSchema>(
    request: AskRequest<S>,
  ): Promise<AskResponse<InferSchema<S>>> {
    return this.request<AskResponse<InferSchema<S>>>('/ask', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  readonly channels = {
    notify: async (request: NotificationRequest): Promise<Record<string, unknown>> =>
      this.request<Record<string, unknown>>('/manager/notifications', {
        method: 'POST',
        body: JSON.stringify(request),
      }),
  };

  async *subscribeEvents(sessionId: string, signal?: AbortSignal): AsyncGenerator<unknown> {
    throwIfAborted(signal);
    const response = await this.rawRequest(`/sessions/${encodeURIComponent(sessionId)}/events`, {
      headers: { Accept: 'text/event-stream' },
      ...(signal ? { signal } : {}),
    });
    if (!response.body) {
      throwIfAborted(signal);
      return;
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    let cancelPromise: Promise<void> | undefined;
    const cancelReader = (reason?: unknown): Promise<void> => {
      cancelPromise ??= reader.cancel(reason).then(
        () => undefined,
        () => undefined,
      );
      return cancelPromise;
    };
    const onAbort = () => {
      void cancelReader(abortReason(signal));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
    try {
      if (signal?.aborted) {
        await cancelReader(abortReason(signal));
        throw abortReason(signal);
      }
      while (true) {
        const { value, done } = await reader.read();
        throwIfAborted(signal);
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let boundary = buffer.indexOf('\n\n');
        while (boundary >= 0) {
          const frame = buffer.slice(0, boundary);
          buffer = buffer.slice(boundary + 2);
          const data = frame
            .split('\n')
            .filter(line => line.startsWith('data:'))
            .map(line => line.slice('data:'.length).trimStart())
            .join('\n');
          if (data.length > 0) {
            yield JSON.parse(data) as unknown;
          }
          boundary = buffer.indexOf('\n\n');
        }
      }
    } finally {
      // CANCEL, not merely release the lock.
      //
      // A consumer stops reading this stream the moment its session reports a
      // terminal status event — `waitForSession` breaks out of the `for await` — which
      // runs this `finally`. Releasing the lock detaches the reader but leaves
      // the response body, and therefore the HTTP connection, open. Node keeps
      // an open socket as a live handle, so a loop that spawned six sessions
      // held six sockets that nothing would ever close and the process never
      // exited: `ah spec refine --loop rigid` did all its work, printed
      // "All selected subsystems converged." and then hung forever. Cancelling
      // closes the body and releases the lock as part of doing so.
      //
      // Swallowing the rejection is deliberate: a stream that already errored
      // (a daemon that went away mid-run) rejects here, and the caller's own
      // failure is the one worth reporting.
      signal?.removeEventListener('abort', onAbort);
      await cancelReader();
      reader.releaseLock();
    }
  }

  async pauseSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/pause`, {
      method: 'POST',
    });
  }

  async resumeSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/resume`, {
      method: 'POST',
    });
  }

  async stopSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/stop`, {
      method: 'POST',
    });
  }

  async branchSession(sessionId: string, request: unknown): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/branch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  async cancelSession(sessionId: string): Promise<undefined> {
    await this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}`, {
      method: 'DELETE',
    });
    return undefined;
  }

  async rawRequest(path: string, init: RequestInit = {}): Promise<Response> {
    const headers = new Headers(init.headers);
    headers.set('Authorization', `AhSdkToken ${this.token}`);
    if (!headers.has('Content-Type') && init.body !== undefined) {
      headers.set('Content-Type', 'application/json');
    }
    return this.fetchImpl(`${this.baseUrl}${path}`, {
      ...init,
      headers,
    });
  }

  private async taskId(): Promise<string> {
    if (!this.discoveredTaskId) {
      await this.discover();
    }
    return this.discoveredTaskId!;
  }

  private async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const response = await this.rawRequest(path, init);
    if (!response.ok) {
      throw await errorFromResponse(response);
    }
    if (response.status === 204) {
      return undefined as T;
    }
    // A success with an EMPTY body is a success, not a parse error. The REST
    // server answers several control routes — `DELETE /sessions/{id}` among
    // them — with `200` and no body, and `response.json()` rejects that with
    // "Unexpected end of JSON input": every `cancelSession` against a real
    // daemon threw after the session had in fact been cancelled. The callers
    // that swallowed the error never noticed; speculative research, which
    // must know whether an excluded branch was released, did.
    const body = await response.text();
    if (body.trim() === '') {
      return undefined as T;
    }
    return JSON.parse(body) as T;
  }
}

export function createSdk(options?: TaskOrchestrationSdkOptions): TaskOrchestrationSDK {
  return new TaskOrchestrationSDK(options);
}

export const sdk = createLazySdk();

function createLazySdk(): TaskOrchestrationSDK {
  return new Proxy({} as TaskOrchestrationSDK, {
    get(_target, property) {
      const instance = new TaskOrchestrationSDK();
      const value = Reflect.get(instance, property);
      return typeof value === 'function' ? value.bind(instance) : value;
    },
  });
}

async function errorFromResponse(response: Response): Promise<SdkError> {
  let detail: unknown;
  try {
    detail = await response.json();
  } catch {
    detail = await response.text().catch(() => response.statusText);
  }
  const message = problemDetail(detail) ?? `HTTP ${response.status}`;
  if (response.status === 400 && isGraphRejection(detail)) {
    return new GraphRejected(
      message,
      response.status,
      detail,
      detail.error,
      Array.isArray(detail.cycle) ? detail.cycle : undefined,
      typeof detail.node === 'string' ? detail.node : undefined,
    );
  }
  if (response.status === 429 && isBudgetRefusal(detail)) {
    return new BudgetExhausted(
      message,
      response.status,
      detail,
      detail.unit === 'usd' ? 'usd' : 'tokens',
      numberOr(detail.remaining, 0),
      numberOr(detail.reserved, 0),
      numberOr(detail.available, 0),
      numberOr(detail.required, 0),
    );
  }
  // Typed contract refusals (operations, workflow contracts) are matched on
  // their machine-readable code BEFORE the status-based mapping below: an
  // `input_schema_violation` is a 422 that is not a `submitResult` rejection,
  // and a `role_forbidden` is a 403 that is not a token-scope violation.
  if (isContractErrorBody(detail)) {
    return new OperationRejected(`${detail.error}: ${detail.detail}`, response.status, detail);
  }
  if (response.status === 403) {
    return new SdkScopeViolation(message, response.status, detail);
  }
  if (response.status === 412) {
    return new LoopStateConflict(message, response.status, detail);
  }
  if (response.status === 422) {
    const body = (detail ?? {}) as { errors?: SchemaViolation[]; attemptsRemaining?: number };
    const errors = Array.isArray(body.errors) ? body.errors : [];
    const attemptsRemaining =
      typeof body.attemptsRemaining === 'number' ? body.attemptsRemaining : 0;
    const summary =
      errors.length > 0
        ? errors.map(error => `${error.path}: ${error.message}`).join('; ')
        : message;
    return new OutputSchemaRejected(
      `result did not satisfy the declared schema (${attemptsRemaining} attempt(s) remaining): ${summary}`,
      response.status,
      detail,
      errors,
      attemptsRemaining,
    );
  }
  return new SdkError(message, response.status, detail);
}

function isGraphRejection(
  detail: unknown,
): detail is { error: string; cycle?: unknown; node?: unknown } {
  return (
    typeof detail === 'object' &&
    detail !== null &&
    typeof (detail as { error?: unknown }).error === 'string' &&
    (detail as { error: string }).error.startsWith('graph_')
  );
}

/**
 * A `429` that is a BUDGET refusal rather than the ask-count ceiling.
 *
 * Discriminated on the machine-readable `error` code, never on the message:
 * both refusals are `429`, and a Manager's response to them differs — one is
 * "ask the user to raise the spend ceiling", the other is "this loop is
 * looping".
 */
function isBudgetRefusal(detail: unknown): detail is {
  error: string;
  unit?: unknown;
  remaining?: unknown;
  reserved?: unknown;
  available?: unknown;
  required?: unknown;
} {
  return (
    typeof detail === 'object' &&
    detail !== null &&
    (detail as { error?: unknown }).error === 'budget_exhausted'
  );
}

function numberOr(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function problemDetail(detail: unknown): string | undefined {
  if (typeof detail === 'object' && detail !== null && 'detail' in detail) {
    const value = (detail as { detail?: unknown }).detail;
    return typeof value === 'string' ? value : undefined;
  }
  return undefined;
}

function normalizeBaseUrl(baseUrl: string): string {
  return baseUrl.replace(/\/+$/, '');
}

function abortReason(signal?: AbortSignal): Error {
  if (signal?.reason instanceof Error) return signal.reason;
  if (signal?.reason !== undefined) return new Error(String(signal.reason));
  return new Error('Session event subscription cancelled');
}

/**
 * A run's asset bundle on the wire: path → UTF-8 text. Bytes are decoded
 * strictly (invalid UTF-8 is refused, a leading BOM is kept) because the
 * server re-derives each digest from the text's UTF-8 encoding.
 */
function workflowRunAssets(assets: WorkflowRunGraph['assets']): Record<string, string> {
  const out: Record<string, string> = {};
  if (assets === undefined) return out;
  const entries: Iterable<[string, Uint8Array | string]> =
    assets instanceof Map
      ? (assets as ReadonlyMap<string, Uint8Array>).entries()
      : Object.entries(assets as Readonly<Record<string, string>>);
  for (const [path, value] of entries) {
    if (typeof value === 'string') {
      out[path] = value;
      continue;
    }
    try {
      out[path] = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(value);
    } catch (error) {
      throw new Error(`workflow asset '${path}' is not valid UTF-8`, { cause: error });
    }
  }
  return out;
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw abortReason(signal);
}

/**
 * Resolve after `ms`, or reject with the abort reason as soon as `signal`
 * aborts, so a paced wait never outlives its caller's cancellation.
 */
function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(abortReason(signal));
      return;
    }
    const onAbort = () => {
      clearTimeout(timer);
      reject(abortReason(signal));
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}
