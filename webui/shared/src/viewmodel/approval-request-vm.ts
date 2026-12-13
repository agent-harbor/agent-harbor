/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Approval Request ViewModel (specs/Interactive-Login-Requests.md § Approval
 * requests and session capabilities, APR-AREQ1 and APR-AREQ2).
 *
 * The WebUI decider surface for an {@link ApprovalRequest}: the step an agent
 * wants to take (a message, an offer, a payment, ...) that waits for a person
 * holding the request's Organizational-Context category. The inbox item of kind
 * `approval_request` carries only a summary; this VM holds the full request
 * (the step's exact content, evidence, expiry and category) loaded from
 * `GET /api/v1/approval-requests` and drives the three decisions through
 * `POST /api/v1/approval-requests/{id}/decision`:
 *
 *   - approve                 the step goes ahead as written;
 *   - edit and approve        a step with text only: the person's text is what
 *                             the agent sends;
 *   - reject with a reason    the reason is required.
 *
 * A granted step in its cancel window (`pendingGrant`, APR-AREQ4) needs no
 * decision: the card offers only to cancel it
 * (`POST /api/v1/approval-requests/{id}/withdraw`).
 *
 * Same pure-ViewModel pattern as `login-request-vm.ts`: no framework imports,
 * state private behind getters, REST calls injected so the VM is deterministic
 * under test. The server decides who may approve (grant check, audit); a
 * refusal comes back as an error the card shows and the request stays.
 */

import type { ApprovalDecisionRequest, ApprovalRequest } from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

/** What the person is doing on a request's card. */
export type ApprovalMode = 'idle' | 'editing' | 'rejecting';

/** Async refresher: the `pending` approval requests. */
export type ApprovalRequestFetcher = () => Promise<ApprovalRequest[]>;

/** Async decider: POST a decision, resolving when the server accepted it. */
export type ApprovalDecider = (
  requestId: string,
  decision: ApprovalDecisionRequest,
) => Promise<unknown>;

/** Async canceller of a granted step in its cancel window (withdraw). */
export type ApprovalWithdrawer = (requestId: string) => Promise<unknown>;

export interface ApprovalRequestVMConfig {
  initialRequests?: ApprovalRequest[];
  fetchRequests?: ApprovalRequestFetcher;
  decideRequest?: ApprovalDecider;
  withdrawRequest?: ApprovalWithdrawer;
}

// =============================================================================
// Pure helpers (exported for the View and for unit tests)
// =============================================================================

/** Whether the step has text a person may edit before approving. */
export function isEditableStep(request: ApprovalRequest): boolean {
  return typeof request.step.text === 'string' && request.step.text.length > 0;
}

/**
 * Whether the request is a step settled without a person and waiting out its
 * cancel window: by a session grant (`pendingGrant`, APR-AREQ4) or by the
 * workspace policy (`pendingPolicy`, APR-AREQ9). It needs no decision; it can
 * be cancelled until it runs.
 */
export function isGrantedStep(request: ApprovalRequest): boolean {
  return request.pendingGrant !== undefined || request.pendingPolicy !== undefined;
}

/** When a settled step runs unless cancelled. */
export function settledRunsAt(request: ApprovalRequest): string | undefined {
  return request.pendingPolicy?.runsAt ?? request.pendingGrant?.runsAt;
}

/**
 * What settled the step, for the card (APR-AREQ11): "Settled by policy" with
 * the policy revision and the entry's key, or "Settled by grant" with the
 * grant; `undefined` while a person must decide.
 */
export function settledByLabel(request: ApprovalRequest): string | undefined {
  const policy = request.pendingPolicy?.settlement ?? request.decision?.policy;
  if (request.pendingPolicy || request.decision?.kind === 'policy') {
    if (!policy) return format(t`Settled by policy`);
    // Pre-formatted so English keeps its ungrouped digits.
    const revision = String(policy.revision);
    const key = policy.key;
    return format(
      t({
        comment:
          'revision: the policy revision number; key: the key of the policy entry that applied',
      })`Settled by policy (revision ${revision}, key ${key})`,
    );
  }
  const grant = request.pendingGrant?.grantId ?? request.coveredBy;
  if (grant !== undefined)
    return format(
      t({ comment: 'grant: the identifier of the session grant' })`Settled by grant ${grant}`,
    );
  return undefined;
}

/**
 * Time left until `expiresAt`, as `"1h 5m"`, `"4m 10s"`, `"30s"`; `"expired"`
 * once passed; `undefined` when the request has no expiry or it is not a date.
 */
export function formatTimeLeft(expiresAt: string | undefined, nowMs: number): string | undefined {
  if (!expiresAt) return undefined;
  const at = Date.parse(expiresAt);
  if (Number.isNaN(at)) return undefined;
  const seconds = Math.floor((at - nowMs) / 1000);
  if (seconds <= 0) return format(t({ ctx: 'time left' })`expired`);
  // Days are unbounded: pre-formatted so English keeps its ungrouped digits.
  const days = String(Math.floor(seconds / 86_400));
  const hours = Math.floor((seconds % 86_400) / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);
  const secs = seconds % 60;
  if (seconds >= 86_400) {
    return hours > 0
      ? format(
          t({
            comment: 'Time left. days, hours: whole days and hours ("d", "h" abbreviate them)',
          })`${days}d ${hours}h`,
        )
      : format(t({ comment: 'Time left. days: whole days ("d" abbreviates days)' })`${days}d`);
  }
  if (hours > 0) {
    return minutes > 0
      ? format(
          t({
            comment:
              'Time left. hours, minutes: whole hours and minutes ("h", "m" abbreviate them)',
          })`${hours}h ${minutes}m`,
        )
      : format(t({ comment: 'Time left. hours: whole hours ("h" abbreviates hours)' })`${hours}h`);
  }
  if (minutes > 0) {
    return secs > 0
      ? format(
          t({
            comment:
              'Time left. minutes, secs: whole minutes and seconds ("m", "s" abbreviate them)',
          })`${minutes}m ${secs}s`,
        )
      : format(
          t({
            comment: 'Time left. minutes: whole minutes ("m" abbreviates minutes)',
          })`${minutes}m`,
        );
  }
  return format(
    t({ comment: 'Time left. secs: whole seconds ("s" abbreviates seconds)' })`${secs}s`,
  );
}

/** An amount in minor units, e.g. `1250` + `USD` → `"12.50 USD"`. */
export function formatAmount(
  amountMinor: number | undefined,
  currency?: string,
): string | undefined {
  if (amountMinor === undefined) return undefined;
  const major = Math.trunc(amountMinor / 100);
  const minor = String(Math.abs(amountMinor % 100)).padStart(2, '0');
  return `${major}.${minor}${currency ? ` ${currency}` : ''}`;
}

// =============================================================================
// ViewModel
// =============================================================================

interface Draft {
  mode: ApprovalMode;
  text: string;
  reason: string;
  submitting: boolean;
  error?: string;
}

export class ApprovalRequestVM {
  private _requests: ApprovalRequest[];
  private readonly _fetcher: ApprovalRequestFetcher | undefined;
  private readonly _decider: ApprovalDecider | undefined;
  private readonly _withdrawer: ApprovalWithdrawer | undefined;
  private readonly _drafts = new Map<string, Draft>();

  constructor(config: ApprovalRequestVMConfig = {}) {
    this._requests = config.initialRequests ? [...config.initialRequests] : [];
    this._fetcher = config.fetchRequests;
    this._decider = config.decideRequest;
    this._withdrawer = config.withdrawRequest;
  }

  // ---- Request set ----------------------------------------------------------

  /** The surfaced requests (a copy), oldest first so the longest-waiting leads. */
  get requests(): ApprovalRequest[] {
    return [...this._requests].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  }

  get hasPending(): boolean {
    return this._requests.length > 0;
  }

  /**
   * Replaces the set from a fresh fetch. A person's unsent edit or reason for a
   * request that is still present survives the refresh; drafts of requests that
   * left the set are dropped.
   */
  setRequests(requests: ApprovalRequest[]): void {
    // Keep the previous object for an unchanged request so the card's keyed
    // list does not rebuild the node (and drop focus in the editor) on each poll.
    const previous = new Map(this._requests.map(r => [r.id, r]));
    this._requests = requests
      .filter(r => r.status === 'pending')
      .map(r => {
        const before = previous.get(r.id);
        return before && JSON.stringify(before) === JSON.stringify(r) ? before : r;
      });
    const live = new Set(this._requests.map(r => r.id));
    for (const id of [...this._drafts.keys()]) {
      if (!live.has(id)) this._drafts.delete(id);
    }
  }

  async refresh(): Promise<ApprovalRequest[]> {
    if (!this._fetcher) return this.requests;
    this.setRequests(await this._fetcher());
    return this.requests;
  }

  getRequest(requestId: string): ApprovalRequest | undefined {
    return this._requests.find(r => r.id === requestId);
  }

  // ---- Per-request card state ----------------------------------------------

  private draft(requestId: string): Draft {
    let draft = this._drafts.get(requestId);
    if (!draft) {
      draft = { mode: 'idle', text: '', reason: '', submitting: false };
      this._drafts.set(requestId, draft);
    }
    return draft;
  }

  getMode(requestId: string): ApprovalMode {
    return this._drafts.get(requestId)?.mode ?? 'idle';
  }

  getEditText(requestId: string): string {
    return this._drafts.get(requestId)?.text ?? '';
  }

  getReason(requestId: string): string {
    return this._drafts.get(requestId)?.reason ?? '';
  }

  getError(requestId: string): string | undefined {
    return this._drafts.get(requestId)?.error;
  }

  isSubmitting(requestId: string): boolean {
    return this._drafts.get(requestId)?.submitting ?? false;
  }

  /** Open the editor, seeded with the agent's text. Only a text step, not a granted one. */
  beginEdit(requestId: string): boolean {
    const request = this.getRequest(requestId);
    if (!request || !isEditableStep(request) || isGrantedStep(request)) return false;
    const draft = this.draft(requestId);
    if (draft.submitting) return false;
    draft.mode = 'editing';
    draft.text = request.step.text ?? '';
    delete draft.error;
    return true;
  }

  setEditText(requestId: string, text: string): void {
    if (this.getMode(requestId) === 'editing') this.draft(requestId).text = text;
  }

  beginReject(requestId: string): boolean {
    const request = this.getRequest(requestId);
    if (!request || isGrantedStep(request)) return false;
    const draft = this.draft(requestId);
    if (draft.submitting) return false;
    draft.mode = 'rejecting';
    delete draft.error;
    return true;
  }

  setReason(requestId: string, reason: string): void {
    if (this.getMode(requestId) === 'rejecting') this.draft(requestId).reason = reason;
  }

  /** Close the editor or the reason box without deciding. */
  discard(requestId: string): void {
    const draft = this._drafts.get(requestId);
    if (!draft || draft.submitting) return;
    this._drafts.delete(requestId);
  }

  // ---- Decisions ------------------------------------------------------------

  /** Approve as written. Returns whether the server accepted it. */
  approve(requestId: string): Promise<boolean> {
    return this.submit(requestId, () => ({ decision: 'approve' }));
  }

  /**
   * Approve with the edited text. Text equal to the agent's is a plain approval
   * (nothing was edited); an empty text is refused before any request is made.
   */
  approveEdited(requestId: string): Promise<boolean> {
    return this.submit(requestId, request => {
      const edited = this.getEditText(requestId);
      if (edited.trim().length === 0) return format(t`The edited text cannot be empty.`);
      return edited === request.step.text
        ? { decision: 'approve' }
        : { decision: 'approve', editedText: edited };
    });
  }

  /** Reject with the typed reason, which is required. */
  reject(requestId: string): Promise<boolean> {
    return this.submit(requestId, () => {
      const reason = this.getReason(requestId).trim();
      if (reason.length === 0) return format(t`A rejection needs a reason.`);
      return { decision: 'reject', reason };
    });
  }

  /** Cancel a granted or policy-settled step in its cancel window (withdraw). */
  async cancelGrant(requestId: string): Promise<boolean> {
    const request = this.getRequest(requestId);
    if (!request || !isGrantedStep(request)) return false;
    const draft = this.draft(requestId);
    if (draft.submitting) return false;
    if (!this._withdrawer) {
      draft.error = format(t`No approval-request withdrawer configured`);
      return false;
    }
    draft.submitting = true;
    delete draft.error;
    try {
      await this._withdrawer(requestId);
      this.remove(requestId);
      return true;
    } catch (err) {
      draft.submitting = false;
      draft.error = err instanceof Error ? err.message : String(err);
      return false;
    }
  }

  /** Remove a request from the surfaced set. */
  dismiss(requestId: string): void {
    this.remove(requestId);
  }

  private remove(requestId: string): void {
    this._requests = this._requests.filter(r => r.id !== requestId);
    this._drafts.delete(requestId);
  }

  /**
   * Build the decision body (a string is a validation message), POST it, and on
   * success drop the request. On failure keep the card with the server's message
   * (a refusal for a missing grant, or a request that is no longer pending).
   */
  private async submit(
    requestId: string,
    build: (request: ApprovalRequest) => ApprovalDecisionRequest | string,
  ): Promise<boolean> {
    const request = this.getRequest(requestId);
    if (!request) return false;
    if (isGrantedStep(request) || request.status !== 'pending') return false;
    const draft = this.draft(requestId);
    if (draft.submitting) return false;
    if (!this._decider) {
      draft.error = format(t`No approval-request decider configured`);
      return false;
    }
    const body = build(request);
    if (typeof body === 'string') {
      draft.error = body;
      return false;
    }
    draft.submitting = true;
    delete draft.error;
    try {
      await this._decider(requestId, body);
      this.remove(requestId);
      return true;
    } catch (err) {
      draft.submitting = false;
      draft.error = err instanceof Error ? err.message : String(err);
      return false;
    }
  }
}
