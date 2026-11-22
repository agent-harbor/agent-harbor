/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Versioned wire contracts for durable operations, workflow graphs and the
 * workflow registry — `specs/Graph-Workflows.md` §"Shared operation API" and
 * §"Graph definition and builder" (milestones GW1 and GW2).
 *
 * The authoritative definition is the Rust contract crate
 * (`crates/ah-rest-api-contract/src/workflow.rs`); these types mirror it field
 * for field so a TypeScript program, a graph builder and the WebUI read the
 * same shapes the server writes. Each contract carries its own version, and a
 * client negotiates against `GET /sdk` → `contracts` before it sends anything:
 * a server that ignored a field it did not know would run work its author
 * believed was constrained, which is the misreading negotiation prevents.
 */

import type { JsonSchema, RequiredFeature, SubSessionRole } from './index.js';

/** The operations contract version this SDK writes. */
export const OPERATIONS_CONTRACT_VERSION = 1;
/** The `schemaVersion` a workflow definition written by this SDK carries. */
export const WORKFLOW_GRAPH_SCHEMA_VERSION = 1;
/** The registry revision contract version this SDK reads. */
export const WORKFLOW_REGISTRY_CONTRACT_VERSION = 1;
/** The workflow-run contract version this SDK writes (GW4). */
export const WORKFLOW_RUN_CONTRACT_VERSION = 1;

// ---------------------------------------------------------------------------
// Capability negotiation
// ---------------------------------------------------------------------------

/** The operation vocabulary of contract version 1. */
export type OperationKind =
  | 'session'
  | 'script'
  | 'workflow'
  | 'integration'
  | 'observation'
  | 'wait';

/**
 * `GET /sdk` → `contracts`. `operations.kinds` is what the server can
 * EXECUTE, which is narrower than {@link OperationKind}: a kind it does not
 * advertise is refused before anything is recorded.
 */
export interface SdkContracts {
  /** `lifecycle` lists the explicit actions: `cancel`, `resume`, `reconcile`. */
  operations: { versions: number[]; kinds: OperationKind[]; lifecycle: string[] };
  workflowGraph: { schemaVersions: number[]; nodeKinds: string[]; expressionOperators: string[] };
  workflowRegistry: { versions: number[] };
  /**
   * Durable workflow-graph runs (GW4). Absent on a server that predates them.
   * `builtinGates` are the completion gates the server evaluates itself
   * (`review`); any other `commandGate` names a registered workflow command.
   */
  workflowRuns?: { versions: number[]; lifecycle: string[]; builtinGates: string[] };
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/**
 * Where a key is resolved: the same key under a different run or pinned
 * definition revision is a different operation.
 */
export interface OperationScope {
  runId?: string;
  definitionRevision?: string;
}

/**
 * A `session` operation: LAUNCH a sub-session of `role` with `prompt`, or
 * ADOPT an existing one (`adoptSessionId`) started through `spawnSession` or a
 * task-graph node, by its existing identity, instead of launching a duplicate.
 *
 * As on a graph node, nothing here names an agent, model, executor or sandbox;
 * the server refuses a request that does (`policy_violation`).
 */
export interface SessionOperationRequest<S extends JsonSchema = JsonSchema> {
  kind: 'session';
  /** Stable key. A retry with the same key and input returns the same operation. */
  key: string;
  scope?: OperationScope;
  input?: unknown;
  inputSchema?: JsonSchema;
  outputSchema?: S;
  outputRepairAttempts?: number;
  role?: SubSessionRole;
  prompt?: string;
  requires?: RequiredFeature[];
  tier?: string;
  timeoutMinutes?: number;
  parentSessionIds?: string[];
  adoptSessionId?: string;
}

/** The interpreter a script asset is run with. The vocabulary is closed. */
export type ScriptInterpreter = 'node' | 'python' | 'bash' | 'sh';

export const SCRIPT_INTERPRETERS: readonly ScriptInterpreter[] = ['node', 'python', 'bash', 'sh'];

/**
 * The interpreter an asset path's extension implies, if any — the mirror of
 * Rust `ScriptInterpreter::infer`: `.mjs`/`.js`/`.cjs` → node, `.py` →
 * python, `.sh`/`.bash` → bash. Anything else (including `sh`, which no
 * extension implies) must be named explicitly.
 */
export function inferScriptInterpreter(path: string): ScriptInterpreter | undefined {
  const dot = path.lastIndexOf('.');
  if (dot < 0) return undefined;
  switch (path.slice(dot + 1)) {
    case 'mjs':
    case 'js':
    case 'cjs':
      return 'node';
    case 'py':
      return 'python';
    case 'sh':
    case 'bash':
      return 'bash';
    default:
      return undefined;
  }
}

/**
 * A script asset, PINNED: the request carries the exact bytes that will run
 * and their digest. The executor runs these bytes from the operation's
 * durable record — never from the task workspace — and the content is part of
 * the operation's identity, so the same key with different bytes is a key
 * conflict.
 */
export interface ScriptAsset {
  /** Relative `/`-separated path. Descriptive identity only: the server reads nothing from it. */
  path: string;
  /** `sha256:<hex>` of `content`'s UTF-8 bytes. */
  digest: string;
  interpreter: ScriptInterpreter;
  content: string;
}

/**
 * A `script` operation: run a pinned script asset as an execution session of
 * the task. The script reads its input from the file `AH_OPERATION_INPUT`
 * names and writes its JSON result to the file `AH_OPERATION_OUTPUT` names;
 * its stdout/stderr are log data only.
 */
export interface ScriptOperationRequest<S extends JsonSchema = JsonSchema> {
  kind: 'script';
  key: string;
  scope?: OperationScope;
  asset: ScriptAsset;
  description?: string;
  input?: unknown;
  inputSchema?: JsonSchema;
  outputSchema?: S;
  requires?: RequiredFeature[];
  timeoutSeconds?: number;
  /**
   * Declares that running the script again is safe even after a partial run.
   * Without it, a run interrupted by an executor crash leaves the operation
   * `blocked` with `effect_ambiguous` until it is reconciled.
   */
  idempotent?: boolean;
  parentSessionIds?: string[];
}

/** A `workflow` operation: invoke a workflow command registered in the server configuration. */
export interface WorkflowOperationRequest<S extends JsonSchema = JsonSchema> {
  kind: 'workflow';
  key: string;
  scope?: OperationScope;
  /** The registered command's name. */
  command: string;
  /** Appended after the registration's own fixed arguments. */
  args?: string[];
  input?: unknown;
  inputSchema?: JsonSchema;
  outputSchema?: S;
  requires?: RequiredFeature[];
  timeoutSeconds?: number;
  parentSessionIds?: string[];
}

/**
 * An `integration` operation: perform a registered integration action. Its
 * target, method and credential are fixed by the registration; the request
 * supplies only the payload (`input`).
 */
export interface IntegrationOperationRequest<S extends JsonSchema = JsonSchema> {
  kind: 'integration';
  key: string;
  scope?: OperationScope;
  /** The registered action's name. */
  action: string;
  input?: unknown;
  inputSchema?: JsonSchema;
  outputSchema?: S;
}

/** What a `wait` operation suspends on, durably. Internally tagged on `on`. */
export type WaitUntil =
  | { on: 'deadline'; at: string }
  | { on: 'event'; event: string; correlation?: string }
  | { on: 'operation'; operationId: string }
  | { on: 'humanResponse'; question: string; options?: string[] };

/** A `wait` operation. Registering the wait is creating the operation. */
export interface WaitOperationRequest<S extends JsonSchema = JsonSchema> {
  kind: 'wait';
  key: string;
  scope?: OperationScope;
  until: WaitUntil;
  timeoutSeconds?: number;
  outputSchema?: S;
}

/**
 * Every executable operation request body as it goes on the wire, minus
 * `contractVersion`, which the SDK fills in.
 */
export type CreateOperationRequest<S extends JsonSchema = JsonSchema> =
  | SessionOperationRequest<S>
  | ScriptOperationRequest<S>
  | WorkflowOperationRequest<S>
  | IntegrationOperationRequest<S>
  | WaitOperationRequest<S>;

/**
 * A `script` request whose asset is named by path instead of pinned inline:
 * the SDK reads the file, digests it and settles the interpreter (from
 * `interpreter`, or the extension) before sending a full {@link ScriptAsset}.
 */
export interface ScriptPathOperationRequest<S extends JsonSchema = JsonSchema>
  extends Omit<ScriptOperationRequest<S>, 'asset'> {
  /** Resolved against `assetRoot` (default: the current directory) and sent as given. */
  asset: string;
  /** Overrides extension inference. Not sent itself: it becomes `asset.interpreter`. */
  interpreter?: ScriptInterpreter;
}

/** The body of `startOperation`; `contractVersion` is filled in by the SDK. */
export type StartOperationRequest<S extends JsonSchema = JsonSchema> =
  | CreateOperationRequest<S>
  | ScriptPathOperationRequest<S>;

/**
 * `POST /tasks/{taskId}/operations/{operationId}/reconcile` — resolve an
 * operation `blocked` with `effect_ambiguous`. `performed` settles it
 * `succeeded` with `result` (validated against its `outputSchema`);
 * `notPerformed` returns it to `pending` so the effect is attempted once more.
 */
export type ReconcileOperationRequest =
  | { outcome: 'performed'; result?: unknown }
  | { outcome: 'notPerformed' };

/** `POST /tasks/{taskId}/wait-events` body. */
export interface DeliverWaitEventRequest {
  contractVersion: number;
  event: string;
  /** The producer's stable identity for the event: redelivery is recognised, not buffered twice. */
  eventId: string;
  correlation?: string;
  payload: unknown;
}

/** One buffered (or consumed) wait event, as the server holds it. */
export interface WaitEventRecord {
  eventId: string;
  event: string;
  correlation?: string;
  payload: unknown;
  receivedAt: string;
  /** The wait operation that consumed the event, once one has. */
  consumedBy?: string;
  consumedAt?: string;
}

export interface DeliverWaitEventResponse {
  /** `created` (201) when this call buffered the event; `existing` (200) for a duplicate. */
  disposition: 'created' | 'existing';
  event: WaitEventRecord;
}

/** `GET /tasks/{taskId}/wait-events`. */
export interface WaitEventList {
  events: WaitEventRecord[];
}

/**
 * `succeeded`, `failed` and `cancelled` are terminal. `blocked` (placement)
 * and `deferred` (budget) are settled but resumable. Only `succeeded` carries
 * a result.
 */
export type OperationStatus =
  | 'pending'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'blocked'
  | 'deferred';

export const TERMINAL_OPERATION_STATUSES: readonly OperationStatus[] = [
  'succeeded',
  'failed',
  'cancelled',
];

export const SETTLED_OPERATION_STATUSES: readonly OperationStatus[] = [
  ...TERMINAL_OPERATION_STATUSES,
  'blocked',
  'deferred',
];

export function isSettledOperationStatus(status: OperationStatus): boolean {
  return SETTLED_OPERATION_STATUSES.includes(status);
}

export type OperationReceiptKind =
  | 'session_dispatched'
  | 'session_adopted'
  | 'session_recovered'
  | 'execution_reported'
  | 'effect_performed'
  | 'effect_reconciled'
  | 'event_consumed'
  | 'feedback_requested';

/** Durable evidence that an effect happened, and what it is called. */
export interface OperationReceipt {
  kind: OperationReceiptKind;
  reference: string;
  attempt: number;
  recordedAt: string;
}

export interface OperationRecord<R = unknown> {
  contractVersion: number;
  id: string;
  taskId: string;
  key: string;
  scope: OperationScope;
  kind: OperationKind;
  status: OperationStatus;
  inputDigest: string;
  request: Record<string, unknown>;
  revision: number;
  attempts: number;
  sessionId?: string;
  /** The execution contract (`ctr_…`) the bound session was admitted and launches under. */
  executionContract?: string;
  /** ABSENT unless `status` is `succeeded`. */
  result?: R;
  error?: ContractErrorBody;
  receipts: OperationReceipt[];
  /** What this operation runs, pinned when it was created. */
  pinned?: PinnedExecution;
  createdBy: { role: string; subject: string };
  createdAt: string;
  updatedAt: string;
  settledAt?: string;
}

/**
 * The pinned identity of what an operation executes: the script asset's
 * path, or the registered command's or action's name, with its digest.
 * Recovery and retries run exactly this.
 */
export interface PinnedExecution {
  name: string;
  digest: string;
  interpreter?: string;
  idempotent: boolean;
  outputSchema?: JsonSchema;
}

export interface StartedOperation<R = unknown> {
  disposition: 'created' | 'existing';
  operation: OperationRecord<R>;
}

export type OperationEventKind =
  | 'intent_recorded'
  | 'dispatch_claimed'
  | 'dispatched'
  | 'adopted'
  | 'recovered'
  | 'admission_deferred'
  | 'placement_blocked'
  | 'dispatch_failed'
  | 'succeeded'
  | 'failed'
  | 'cancel_requested'
  | 'cancelled'
  | 'resumed'
  | 'execution_reported'
  | 'execution_interrupted'
  | 'retry_scheduled'
  | 'effect_performed'
  | 'effect_ambiguous'
  | 'effect_reconciled'
  | 'wait_registered'
  | 'event_consumed'
  | 'feedback_requested'
  | 'feedback_withdrawn'
  | 'wait_timed_out';

export interface OperationEvent {
  seq: number;
  at: string;
  kind: OperationEventKind;
  attempt?: number;
  sessionId?: string;
  detail?: string;
}

// ---------------------------------------------------------------------------
// Typed errors
// ---------------------------------------------------------------------------

/** Every typed contract error code, in Rust `ContractErrorCode::ALL` order. */
export const CONTRACT_ERROR_CODES = [
  'unsupported_contract_version',
  'unsupported_operation_kind',
  'invalid_operation',
  'schema_invalid',
  'input_schema_violation',
  'output_schema_violation',
  'output_missing',
  'asset_unavailable',
  'policy_violation',
  'role_forbidden',
  'operation_key_conflict',
  'operation_not_found',
  'precondition_failed',
  'invalid_lifecycle_transition',
  'session_not_adoptable',
  'placement_unsatisfied',
  'budget_exhausted',
  'dispatch_failed',
  'execution_failed',
  'cancelled',
  'operation_limit_exceeded',
  'effect_ambiguous',
  'wait_timed_out',
  'event_buffer_full',
  'not_registered',
  'run_not_found',
  'condition_unknown',
  'completion_gate_unmet',
] as const;

export type ContractErrorCode = (typeof CONTRACT_ERROR_CODES)[number];

/** The body of every refused operation request, and a record's `error`. */
export interface ContractErrorBody {
  error: ContractErrorCode;
  detail: string;
  field?: string;
  node?: string;
  supported?: string[];
  violations?: Array<{ path: string; message: string }>;
  unmet?: Array<{ name: string; reason: string }>;
  budget?: {
    unit: string;
    remaining?: number;
    reserved: number;
    available?: number;
    required: number;
  };
  operationId?: string;
  existingInputDigest?: string;
  requestedInputDigest?: string;
}

export function isContractErrorBody(detail: unknown): detail is ContractErrorBody {
  return (
    typeof detail === 'object' &&
    detail !== null &&
    typeof (detail as { error?: unknown }).error === 'string' &&
    typeof (detail as { detail?: unknown }).detail === 'string' &&
    (CONTRACT_ERROR_CODES as readonly string[]).includes((detail as { error: string }).error)
  );
}

// ---------------------------------------------------------------------------
// Workflow graph (schemaVersion 1)
// ---------------------------------------------------------------------------

/** A pure expression in the versioned operator vocabulary. No closures. */
export type Expression =
  | { op: 'ref'; path: string }
  | { op: 'literal'; value: unknown }
  | { op: 'eq' | 'ne' | 'lt' | 'le' | 'gt' | 'ge'; left: Expression; right: Expression }
  | { op: 'and' | 'or'; args: Expression[] }
  | { op: 'not'; arg: Expression }
  | { op: 'exists'; path: string }
  | { op: 'length'; arg: Expression };

export type InputBindings = Record<string, Expression>;

export interface WorkflowRef {
  name: string;
  revision: string;
}

export type JoinPolicy =
  | { mode: 'all'; onFailed?: 'fail' | 'exclude' }
  | { mode: 'any' }
  | { mode: 'quorum'; count: number; onFailed?: 'fail' | 'exclude' };

export type WaitCondition =
  | { on: 'deadline'; at: Expression }
  | { on: 'event'; event: string; correlation?: Expression }
  | { on: 'operation'; node: string }
  | { on: 'humanResponse'; question: string };

export type WorkflowNode =
  | {
      kind: 'session';
      id: string;
      role: SubSessionRole;
      /** A fixed prompt, or an expression (of type string) computing one when the node is admitted. */
      prompt: string | Expression;
      input?: InputBindings;
      outputSchema?: JsonSchema;
      requires?: RequiredFeature[];
      tier?: string;
    }
  | {
      kind: 'script';
      id: string;
      asset: string;
      description?: string;
      input?: InputBindings;
      outputSchema?: JsonSchema;
    }
  | {
      kind: 'workflow';
      id: string;
      workflow: WorkflowRef;
      input?: InputBindings;
      outputSchema?: JsonSchema;
    }
  | { kind: 'action'; id: string; action: string; input?: InputBindings; outputSchema?: JsonSchema }
  | {
      kind: 'observe';
      id: string;
      observation: string;
      input?: InputBindings;
      outputSchema?: JsonSchema;
    }
  | { kind: 'sequence'; id: string; steps: WorkflowNode[] }
  | {
      kind: 'condition';
      id: string;
      test: Expression;
      whenTrue?: WorkflowNode;
      whenFalse?: WorkflowNode;
    }
  | { kind: 'parallel'; id: string; branches: WorkflowNode[]; join: JoinPolicy }
  | {
      kind: 'forEach';
      id: string;
      items: Expression;
      as: string;
      itemKey: string;
      body: WorkflowNode;
      maxConcurrency?: number;
    }
  | { kind: 'wait'; id: string; until: WaitCondition; timeoutSeconds?: number }
  | {
      kind: 'repeatUntil';
      id: string;
      body: WorkflowNode;
      until: Expression;
      maxIterations: number;
      carried?: Array<{ name: string; initial: Expression; next: Expression }>;
    }
  | { kind: 'extension'; id: string; extension: string; version: string; payload?: unknown };

export interface AssetRef {
  path: string;
  digest: string;
  interpreter?: string;
  adapterVersion?: string;
  requiredCapabilities?: string[];
}

export interface WorkflowDefinition {
  id: string;
  schemaVersion: number;
  description?: string;
  inputSchema?: JsonSchema;
  outputSchema?: JsonSchema;
  body: WorkflowNode;
  output?: Expression;
  assets?: AssetRef[];
  policies?: {
    completion?:
      | { kind: 'outputPredicate'; predicate: Expression }
      | { kind: 'commandGate'; gate: string };
    resources?: {
      maxIterations?: number;
      maxConcurrency?: number;
      maxDurationSeconds?: number;
      maxDepth?: number;
      maxCostTokens?: number;
    };
  };
}

/** Editor layout, kept beside a definition and never inside it. */
export interface WorkflowLayout {
  nodes?: Record<string, { x: number; y: number }>;
  collapsed?: string[];
}

/** One immutable revision of a registered workflow. */
export interface WorkflowRevision {
  contractVersion: number;
  name: string;
  revision: string;
  definitionDigest: string;
  definition: WorkflowDefinition;
  layout?: WorkflowLayout;
  parentRevision?: string;
  publishedAt: string;
  publishedBy?: string;
  provenance?: { authoringSessionId?: string; campaignFingerprint?: string; sourcePath?: string };
}

// ---------------------------------------------------------------------------
// Workflow runs (GW4) — mirror of `crates/ah-rest-api-contract/src/workflow_run.rs`
// ---------------------------------------------------------------------------

/** `POST /tasks/{taskId}/workflow-runs`. */
export interface StartWorkflowRunRequest {
  contractVersion: number;
  /** The caller's stable name for this run within the task. */
  key: string;
  /** The raw definition; the server validates it against `assets`. */
  definition: unknown;
  /** Asset path → UTF-8 bytes of every asset the definition lists. */
  assets?: Record<string, string>;
  input?: unknown;
  /**
   * The agent (a bare agent name) the run's `session` nodes launch when a node
   * names no `tier`. Part of the run's identity. Absent: the task's own agent.
   */
  agent?: string;
}

/** Where a run has got to. `blocked` is settled but not terminal. */
export type WorkflowRunStatus = 'running' | 'blocked' | 'succeeded' | 'failed' | 'cancelled';

export const TERMINAL_WORKFLOW_RUN_STATUSES: readonly WorkflowRunStatus[] = [
  'succeeded',
  'failed',
  'cancelled',
];

/** Terminal, or blocked: what a run wait returns on. */
export function isSettledWorkflowRunStatus(status: WorkflowRunStatus): boolean {
  return status === 'blocked' || TERMINAL_WORKFLOW_RUN_STATUSES.includes(status);
}

export type NodeInstanceStatus =
  | 'pending'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'skipped'
  | 'cancelled'
  | 'blocked'
  | 'deferred';

/** One loop frame an instance runs in. */
export type InstanceFrame =
  | { loop: 'iteration'; node: string; iteration: number }
  | { loop: 'item'; node: string; key: string };

export interface BudgetShortfall {
  unit: string;
  remaining?: number;
  reserved: number;
  available?: number;
  required: number;
}

/** Why a run is blocked. */
export interface RunBlocker {
  code: ContractErrorCode;
  detail: string;
  nodeId?: string;
  instanceId?: string;
  budget?: BudgetShortfall;
}

export interface RunLineageEntry {
  taskId: string;
  runId: string;
  nodeId: string;
  instanceId: string;
}

export interface RoundRecord {
  round: number;
  repeatNode?: string;
  repeatInstance?: string;
  iteration?: number;
  startedAt: string;
  settledAt?: string;
  status?: NodeInstanceStatus;
}

export interface RunBudgets {
  iterationsUsed: number;
  maxIterations?: number;
  runningOperations: number;
  maxConcurrency?: number;
  costTokensUsed?: number;
  maxCostTokens?: number;
  deadline?: string;
}

export interface UncountedReviewerEvidence {
  instanceId: string;
  nodeId: string;
  status: NodeInstanceStatus;
  reason: string;
}

export interface ReviewGateEvidence {
  round?: number;
  cleanReviewers: string[];
  dirtyReviewers: string[];
  uncountedReviewers: UncountedReviewerEvidence[];
  requiredCleanReviewers: number;
}

export interface CompletionEvidence {
  /** `none`, `outputPredicate` or `commandGate` (`output` while the output is unknown). */
  policy: string;
  gate?: string;
  passed?: boolean;
  detail: string;
  review?: ReviewGateEvidence;
  gateInstance?: string;
}

export type RunEventKind =
  | 'run_started'
  | 'round_started'
  | 'round_settled'
  | 'instance_materialized'
  | 'instance_admitted'
  | 'instance_settled'
  | 'decision_recorded'
  | 'budget_exhausted'
  | 'blocked'
  | 'unblocked'
  | 'gate_evaluated'
  | 'cancel_requested'
  | 'run_settled';

export interface RunEvent {
  seq: number;
  at: string;
  kind: RunEventKind;
  instanceId?: string;
  nodeId?: string;
  detail?: string;
}

/** The durable run resource. */
export interface WorkflowRunRecord<O = unknown> {
  contractVersion: number;
  id: string;
  taskId: string;
  key: string;
  definitionDigest: string;
  definition: WorkflowDefinition;
  requestDigest: string;
  status: WorkflowRunStatus;
  revision: number;
  input: unknown;
  /** The agent the run's session nodes launch when a node names no tier. */
  agent?: string;
  /** Present ONLY when the run succeeded. */
  output?: O;
  error?: ContractErrorBody;
  blockers?: RunBlocker[];
  lineage?: RunLineageEntry[];
  depth: number;
  rounds: RoundRecord[];
  budgets: RunBudgets;
  completion?: CompletionEvidence;
  events: RunEvent[];
  createdBy: { role: string; subject: string };
  createdAt: string;
  updatedAt: string;
  settledAt?: string;
}

/** One materialized node instance. */
export interface NodeInstanceRecord {
  id: string;
  runId: string;
  nodeId: string;
  kind: string;
  path: string;
  frames?: InstanceFrame[];
  parentId?: string;
  round: number;
  iteration?: number;
  itemKey?: string;
  attempt: number;
  status: NodeInstanceStatus;
  operationId?: string;
  sessionId?: string;
  input?: unknown;
  result?: unknown;
  error?: ContractErrorBody;
  decision?: unknown;
  state?: unknown;
  revision: number;
  createdAt: string;
  updatedAt: string;
  settledAt?: string;
}

/**
 * The graph schema version a run's node instances are a projection of: the
 * task graph scheduler's versioned node union (version 1 is the legacy,
 * session-only graph `putGraph` accepts and `readGraph` returns).
 */
export const WORKFLOW_RUN_GRAPH_SCHEMA_VERSION = 2;

/** A run and every node instance it materialized, in materialization order. */
export interface WorkflowRunView<O = unknown> {
  graphSchemaVersion: number;
  run: WorkflowRunRecord<O>;
  nodes: NodeInstanceRecord[];
}

export interface StartWorkflowRunResponse<O = unknown> {
  disposition: 'created' | 'existing';
  graphSchemaVersion: number;
  run: WorkflowRunRecord<O>;
  nodes: NodeInstanceRecord[];
}

export interface WorkflowRunList {
  runs: WorkflowRunRecord[];
}
