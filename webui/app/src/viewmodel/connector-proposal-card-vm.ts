/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Connector proposal card view-model (Department SaaS Connectors M6,
 * `specs/Department-SaaS-Connectors.md` "WebUI Surface" item 2).
 *
 * Pure presentation logic — no SolidJS imports. It turns a held write-gated
 * tool call (`GET /api/v1/proposals`, `specs/REST-Service/API.md`
 * §"Proposals") into what its card shows: the exact API parameters that run
 * on approval, the requesting session, the required authority badge, the
 * approval route, the decision and the execution receipt.
 *
 * # Read-only
 *
 * The cards decide nothing. How a WebUI may approve or reject a proposal is
 * open operator decision Q, so there are no Approve or Reject actions here.
 * The spec's "remaining role spend envelope" has no data source (decision
 * R), so the card shows only what the proposal records: each route level's
 * people and which of them cover the amount.
 */

import type {
  ConnectorProposal,
  ConnectorProposalListResponse,
  ConnectorProposalStatus,
} from '@agent-harbor/rest-client';

// =============================================================================
// Arguments
// =============================================================================

/** One leaf of a proposal's arguments. */
export interface ArgumentRow {
  /** The dotted path (`invoice.lines[0].amount`), or `(arguments)` for a scalar root. */
  path: string;
  /** The value as JSON text (strings quoted, so `"150"` and `150` differ). */
  value: string;
  /** Whether this is the field the amount was extracted from (`amount_usd` at the root). */
  isAmount: boolean;
}

/** The label of a scalar (non-object, non-array) arguments root. */
const ROOT_PATH = '(arguments)';

/** The most leaves a card renders; the rest are counted, not dropped silently. */
export const MAX_ARGUMENT_ROWS = 200;

function joinPath(prefix: string, key: string): string {
  if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) return prefix ? `${prefix}.${key}` : key;
  return `${prefix}[${JSON.stringify(key)}]`;
}

/**
 * Flatten `value` into one row per leaf, in document order. An empty object
 * or array is a leaf of its own (`{}`, `[]`), so no field disappears.
 */
export function flattenArguments(value: unknown, amountPath?: string): ArgumentRow[] {
  const rows: ArgumentRow[] = [];
  const visit = (node: unknown, path: string) => {
    if (Array.isArray(node) && node.length > 0) {
      node.forEach((item, index) => visit(item, `${path}[${index}]`));
      return;
    }
    if (node !== null && typeof node === 'object' && !Array.isArray(node)) {
      const entries = Object.entries(node as Record<string, unknown>);
      if (entries.length > 0) {
        for (const [key, child] of entries) visit(child, joinPath(path, key));
        return;
      }
    }
    const label = path === '' ? ROOT_PATH : path;
    rows.push({
      path: label,
      value: node === undefined ? 'undefined' : JSON.stringify(node),
      isAmount: amountPath !== undefined && label === amountPath,
    });
  };
  visit(value, '');
  return rows;
}

// =============================================================================
// Card
// =============================================================================

/** One level of the approval route. */
export interface RouteLevelRow {
  role: string;
  people: string[];
  covering: string[];
  /** Whether approvers were notified at this level. */
  notified: boolean;
}

/** The state of the effect, reduced to what the card distinguishes. */
export type ExecutionTone = 'idle' | 'running' | 'done' | 'failed' | 'unknown';

/** What a proposal card shows. */
export interface ProposalCard {
  id: string;
  extension: string;
  department: string;
  tool: string;
  summary: string;
  /** The required authority badge (`spend.approve`, …). */
  approvalCategory: string;
  status: ConnectorProposalStatus;
  amountUsd?: number | undefined;
  sessionId?: string | undefined;
  createdAt: string;
  artifactPath: string;
  supportingDocuments: string[];
  arguments: ArgumentRow[];
  /** Leaves beyond {@link MAX_ARGUMENT_ROWS}. */
  hiddenArgumentCount: number;
  routeOutcome: string;
  routeLevels: RouteLevelRow[];
  decision?: { by: string; at: string; note?: string | undefined } | undefined;
  escalations: Array<{ from: string; to?: string | undefined; at: string }>;
  execution: {
    state: string;
    tone: ExecutionTone;
    retryable?: boolean | undefined;
    reason?: string | undefined;
    receipt?:
      | {
          outcome: string;
          idempotencyKey: string;
          httpStatus?: number | undefined;
          attempts: number;
          at: string;
          /** The receiver's answer as indented JSON. */
          response: string;
        }
      | undefined;
  };
}

/** The amount field the server extracts for an `amount_usd` proposal. */
const AMOUNT_PATH = 'amount_usd';

/** Reduce an execution state to the tone the card colours it with. */
export function executionTone(state: string): ExecutionTone {
  switch (state) {
    case 'not_started':
      return 'idle';
    case 'executing':
      return 'running';
    case 'executed':
      return 'done';
    case 'failed':
      return 'failed';
    default:
      // `ambiguous`, or a state this client does not know.
      return 'unknown';
  }
}

/** Build the card of one proposal. */
export function proposalCard(proposal: ConnectorProposal): ProposalCard {
  // The arguments are shown as they will run. The amount row is marked only
  // when the arguments carry the conventional root `amount_usd` field and the
  // proposal recorded an amount: the policy's `amount_field` is not part of
  // the proposal, so other amount paths are shown, not guessed.
  const amountPath = proposal.amount_usd !== undefined ? AMOUNT_PATH : undefined;
  const all = flattenArguments(proposal.arguments, amountPath);
  const { routing, execution } = proposal;
  return {
    id: proposal.id,
    extension: proposal.extension,
    department: proposal.department,
    tool: proposal.tool,
    summary: proposal.summary,
    approvalCategory: proposal.approval_category,
    status: proposal.status,
    amountUsd: proposal.amount_usd,
    sessionId: proposal.session_id,
    createdAt: proposal.created_at,
    artifactPath: proposal.artifact_path,
    supportingDocuments: proposal.supporting_documents ?? [],
    arguments: all.slice(0, MAX_ARGUMENT_ROWS),
    hiddenArgumentCount: Math.max(0, all.length - MAX_ARGUMENT_ROWS),
    routeOutcome: routing.outcome,
    routeLevels: routing.levels.map((level, index) => ({
      role: level.role,
      people: level.people,
      covering: level.covering,
      notified: routing.notify_level === index,
    })),
    decision: proposal.decision
      ? {
          by: proposal.decision.person ?? proposal.decision.subject,
          at: proposal.decision.at,
          note: proposal.decision.note,
        }
      : undefined,
    escalations: (proposal.escalations ?? []).map(escalation => ({
      from: escalation.from_person ?? escalation.from_subject,
      to: escalation.to_role,
      at: escalation.at,
    })),
    execution: {
      state: execution.state,
      tone: executionTone(execution.state),
      retryable: execution.retryable,
      reason: execution.reason,
      receipt: execution.receipt
        ? {
            outcome: execution.receipt.outcome,
            idempotencyKey: execution.receipt.idempotency_key,
            httpStatus: execution.receipt.status,
            attempts: execution.receipt.attempts,
            at: execution.receipt.at,
            response: JSON.stringify(execution.receipt.response, null, 2) ?? 'null',
          }
        : undefined,
    },
  };
}

// =============================================================================
// Queue
// =============================================================================

/** The queue's status filter: one decision state, or every proposal. */
export type ProposalQueueFilter = ConnectorProposalStatus | 'all';

/** The filters in display order. */
export const PROPOSAL_QUEUE_FILTERS: readonly ProposalQueueFilter[] = [
  'pending',
  'approved',
  'rejected',
  'all',
];

/** Loads proposals. */
export type ListConnectorProposals = (query: {
  status?: ConnectorProposalStatus | undefined;
}) => Promise<ConnectorProposalListResponse>;

/** What a load of the queue produced. */
export type ProposalQueueState =
  | { kind: 'loaded'; cards: ProposalCard[] }
  /** The server serves no proposals (a multi-tenant server answers 404). */
  | { kind: 'unavailable' }
  | { kind: 'error'; message: string };

/** The HTTP status of a client error, when it carries one. */
function errorStatus(error: unknown): number | undefined {
  if (error !== null && typeof error === 'object' && 'status' in error) {
    const status = (error as { status: unknown }).status;
    return typeof status === 'number' ? status : undefined;
  }
  return undefined;
}

/** Load the queue for `filter`. Never rejects: failures are states. */
export async function loadProposalQueue(
  list: ListConnectorProposals,
  filter: ProposalQueueFilter,
): Promise<ProposalQueueState> {
  try {
    const response = await list(filter === 'all' ? {} : { status: filter });
    return { kind: 'loaded', cards: response.proposals.map(proposalCard) };
  } catch (error) {
    if (errorStatus(error) === 404) return { kind: 'unavailable' };
    return {
      kind: 'error',
      message: error instanceof Error ? error.message : 'Failed to load proposals',
    };
  }
}
