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
 * # Deciding (operator decision Q)
 *
 * A pending card offers **Approve & Execute** and **Reject with Feedback**
 * (`specs/Department-SaaS-Connectors.md` "WebUI Surface"). On a single-user
 * server the WebUI decides as the local owner: in the Electron app with the
 * GUI token the app adds, and in a plain browser with its session cookie,
 * which the server accepts from the WebUI's own page (`Sec-Fetch-Site:
 * same-origin`, which the browser adds, and `X-AH-Requested-With: webui`,
 * which the REST client sends); see § Approval Proposals, "The WebUI decides
 * as the local owner". A refusal (an expired session, say) is shown on the
 * card.
 * The decision logic is here ({@link decideProposal}, {@link feedbackError},
 * {@link approveConfirmation}); the component only renders it.
 *
 * # The role spend envelope
 *
 * Operator decision R: the envelope is a per-request ceiling with no
 * cumulative ledger (`specs/Organizational-Context.md`), so there is no
 * remaining balance. The card shows what the `Proposal` contract carries:
 * for a proposal with an amount, whether each route level's role envelope
 * covers it (`routing.levels[].role_covers`); the contract carries no
 * envelope figure, so none is shown.
 */

import type {
  ConnectorProposal,
  ConnectorProposalListResponse,
  ConnectorProposalStatus,
} from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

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
const rootPath = (): string =>
  format(
    t({
      comment:
        'Shown in the parameter-path column in place of a path when the whole call takes one plain value.',
    })`(arguments)`,
  );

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
    const label = path === '' ? rootPath() : path;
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
  /** Whether the role's own per-request `[spend]` envelope covers the amount. */
  roleCovers: boolean;
  /** Whether approvers were notified at this level. */
  notified: boolean;
}

/** One route level's role spend envelope, as the card states it. */
export interface RoleEnvelopeRow {
  role: string;
  covers: boolean;
  /** "finance_lead's per-request envelope covers $150.00", or "does not cover". */
  label: string;
}

/**
 * What the card says about the role spend envelope: none applies (no amount,
 * or a workspace with no org configuration), or each level's coverage.
 */
export type SpendEnvelopeSummary =
  | { kind: 'not-applicable'; reason: string }
  | { kind: 'per-request'; amountUsd: number; levels: RoleEnvelopeRow[] };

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
  /** The role spend envelope (operator decision R). */
  spendEnvelope: SpendEnvelopeSummary;
  decision?:
    | {
        by: string;
        at: string;
        note?: string | undefined;
        /** How the local owner proved it ("the desktop app"), when recorded. */
        credential?: string | undefined;
      }
    | undefined;
  /** Whether the card offers Approve & Execute and Reject with Feedback. */
  decidable: boolean;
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

/** The routing level of a category with no chain: its people are the grant's holders. */
const GRANT_HOLDERS_LEVEL = '(grant holders)';

function formatUsd(amount: number): string {
  return new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(amount);
}

/**
 * The role spend envelope of a proposal: the per-request ceiling each route
 * level's role carries, as far as the contract records it (whether it covers
 * the amount). The grant-holders level has no role, so no role envelope.
 */
export function spendEnvelope(proposal: ConnectorProposal): SpendEnvelopeSummary {
  const amount = proposal.amount_usd;
  if (amount === undefined) {
    return {
      kind: 'not-applicable',
      reason: format(t`No amount: no spend envelope applies to this call`),
    };
  }
  if (proposal.routing.outcome === 'unrestricted') {
    return {
      kind: 'not-applicable',
      reason: format(
        t`No spend envelopes are configured (a workspace without an org); the owner approves`,
      ),
    };
  }
  const shown = formatUsd(amount);
  return {
    kind: 'per-request',
    amountUsd: amount,
    levels: proposal.routing.levels
      .filter(level => level.role !== GRANT_HOLDERS_LEVEL)
      .map(level => {
        const covers = level.role_covers === true;
        const role = level.role;
        return {
          role,
          covers,
          label: covers
            ? format(
                t({
                  comment:
                    'The first placeholder is an org role identifier (finance_lead), the second a USD amount.',
                })`${role}'s per-request envelope covers ${shown}`,
              )
            : format(
                t({
                  comment:
                    'The first placeholder is an org role identifier (finance_lead), the second a USD amount.',
                })`${role}'s per-request envelope does not cover ${shown}`,
              ),
        };
      }),
  };
}

/**
 * The card's name for a decision's `credential` (how the local owner proved
 * it); an unknown one is shown as sent.
 */
export function credentialLabel(credential: string | undefined): string | undefined {
  switch (credential) {
    case undefined:
      return undefined;
    case 'approver_token':
      return format(
        t({
          comment:
            'Completes "Decided by … with …": the owner decided with the approver credential of the `ah proposals` command.',
        })`the approver credential (ah proposals)`,
      );
    case 'gui_token':
      return format(
        t({
          comment: 'Completes "Decided by … with …": the owner decided from the desktop app.',
        })`the desktop app`,
      );
    case 'webui_session':
      return format(
        t({
          comment: 'Completes "Decided by … with …": the owner decided from the WebUI.',
        })`the WebUI`,
      );
    default:
      return credential;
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
      roleCovers: level.role_covers === true,
      notified: routing.notify_level === index,
    })),
    spendEnvelope: spendEnvelope(proposal),
    decision: proposal.decision
      ? {
          by: proposal.decision.person ?? proposal.decision.subject,
          at: proposal.decision.at,
          note: proposal.decision.note,
          credential: credentialLabel(proposal.decision.credential),
        }
      : undefined,
    decidable: proposal.status === 'pending',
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
      message: error instanceof Error ? error.message : format(t`Failed to load proposals`),
    };
  }
}

// =============================================================================
// Decisions (operator decision Q)
// =============================================================================

/** Decides proposals: `approveConnectorProposal` / `rejectConnectorProposal`. */
export interface DecideConnectorProposals {
  approve: (id: string, request: { note?: string }) => Promise<ConnectorProposal>;
  reject: (id: string, note: string) => Promise<ConnectorProposal>;
}

/** What the card asks the server for. */
export type ProposalDecisionRequest =
  | { verdict: 'approve'; note?: string | undefined }
  | { verdict: 'reject'; feedback: string };

/** What a decision produced. Never a rejected promise: failures are states. */
export type ProposalDecisionOutcome =
  /** The server's answer, rebuilt as a card. */
  | { kind: 'decided'; card: ProposalCard }
  /**
   * Refused. `reload` when the queue no longer matches what the card shows
   * (another decision came first), so the queue should be loaded again.
   */
  | { kind: 'refused'; status?: number | undefined; message: string; reload: boolean };

/**
 * Why the feedback cannot be sent, or `undefined` when it can. The server
 * requires a non-blank note to reject (`400`), so the action stays disabled
 * until there is one.
 */
export function feedbackError(feedback: string): string | undefined {
  return feedback.trim() === ''
    ? format(
        t({
          comment:
            'Why a rejection cannot be sent yet: the feedback, which goes to the agent, is blank.',
        })`Say why, for the agent that proposed it`,
      )
    : undefined;
}

/** The confirmation an approval asks for: the call runs as soon as it is approved. */
export function approveConfirmation(card: ProposalCard): string {
  const tool = card.tool;
  if (card.amountUsd === undefined) {
    return format(
      t({
        comment: 'The placeholder is the connector tool identifier the approval runs.',
      })`Approve and run ${tool} now? It runs once, exactly as shown.`,
    );
  }
  const amount = formatUsd(card.amountUsd);
  return format(
    t({
      comment: 'The first placeholder is the connector tool identifier, the second a USD amount.',
    })`Approve and run ${tool} for ${amount} now? It runs once, exactly as shown.`,
  );
}

/** The server's reason, when the error carries one beyond its status line. */
function errorDetail(error: unknown): string | undefined {
  if (error !== null && typeof error === 'object') {
    // `ApiClientError.apiError`: the server's Problem+JSON body.
    const body = (error as { apiError?: { detail?: unknown } }).apiError;
    if (body && typeof body.detail === 'string' && body.detail !== '') {
      return body.detail;
    }
  }
  return error instanceof Error && error.message !== '' ? error.message : undefined;
}

/** What a refusal says, by status, followed by the server's reason. */
export function refusalMessage(status: number | undefined, detail: string | undefined): string {
  const lead = (() => {
    switch (status) {
      case 400:
        return format(t`The server refused the request`);
      case 401:
      case 403:
        return format(t`Not allowed to decide this proposal`);
      case 404:
        return format(t`This proposal is not served here`);
      case 409:
        return format(t`Already decided: another decision came first`);
      case 422:
        return format(t`It cannot run: no integration action is registered for the tool`);
      default:
        return format(t`The decision failed`);
    }
  })();
  if (!detail) return lead;
  return format(
    t({
      comment:
        'A refused decision: the card sentence (Not allowed to decide this proposal, say), then the server reason, verbatim.',
    })`${lead}: ${detail}`,
  );
}

/**
 * Send a decision. A reject with blank feedback is refused here, without a
 * request, as the server would refuse it.
 */
export async function decideProposal(
  services: DecideConnectorProposals,
  id: string,
  request: ProposalDecisionRequest,
): Promise<ProposalDecisionOutcome> {
  if (request.verdict === 'reject') {
    const problem = feedbackError(request.feedback);
    if (problem) return { kind: 'refused', message: problem, reload: false };
  }
  try {
    const proposal =
      request.verdict === 'approve'
        ? await services.approve(id, request.note?.trim() ? { note: request.note.trim() } : {})
        : await services.reject(id, request.feedback.trim());
    return { kind: 'decided', card: proposalCard(proposal) };
  } catch (error) {
    const status = errorStatus(error);
    return {
      kind: 'refused',
      status,
      message: refusalMessage(status, errorDetail(error)),
      reload: status === 409 || status === 404,
    };
  }
}
