/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Versioned wire contracts for durable operations, workflow graphs and the
 * workflow registry — `specs/Graph-Workflows.md` §"Shared operation API" and
 * §"Graph definition and builder" (milestone GW1).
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
  operations: { versions: number[]; kinds: OperationKind[]; lifecycle: string[] };
  workflowGraph: { schemaVersions: number[]; nodeKinds: string[]; expressionOperators: string[] };
  workflowRegistry: { versions: number[] };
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

/** The body of `startOperation`; `contractVersion` is filled in by the SDK. */
export type StartOperationRequest<S extends JsonSchema = JsonSchema> = SessionOperationRequest<S>;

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

export type OperationReceiptKind = 'session_dispatched' | 'session_adopted' | 'session_recovered';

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
  createdBy: { role: string; subject: string };
  createdAt: string;
  updatedAt: string;
  settledAt?: string;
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
  | 'resumed';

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
      prompt: string;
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
