/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Domain Approval ViewModel (EG1 — Configurable Egress Broker, WebUI dialog).
 *
 * The WebUI decider surface for the egress (domain) broker, the analog of
 * {@link SudoApprovalVM}. It fetches the pending `DomainApproval`s for a session
 * (the `GET /sessions/{id}/domain-approvals` endpoint), exposes them to a
 * component, and resolves each one with a decision (`POST .../{rid}/decision`).
 * It mirrors the TUI's `DomainApprovalViewModel`
 * (`crates/ah-tui/src/view_model/domain_approval_model.rs`) and the established
 * pure-ViewModel pattern: no framework imports, all state held privately and
 * surfaced via getters, async ops driven through injected service callbacks so
 * the VM is deterministically testable.
 *
 * Unlike the sudo VM there is NO password / credential handling: a domain grant
 * needs no OS credential (the broker widens the resolver allowlist over a
 * capability channel the guest never holds), so the resolve body is just the
 * decision.
 *
 * The View layer maps the semantic `DomainApprovalAction` enum and the
 * submission-state enum to buttons/labels/colors; the VM stores only logical
 * state.
 */

import type {
  DomainApproval,
  DomainDecision,
  ResolveDomainApprovalRequest,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * The three actions the WebUI offers for a domain request, mirroring the TUI:
 * - `approve`         → `Decision::Allow` (open once, do not persist)
 * - `approve-session` → `Decision::AllowPersist { scope: 'session' }`
 * - `deny`            → `Decision::Deny`
 */
export type DomainApprovalAction = 'approve' | 'approve-session' | 'deny';

/**
 * Per-request submission state machine.
 * - `idle`       Ready for input.
 * - `submitting` Decision POST in flight.
 * - `resolved`   Decision accepted by the broker (request dismissed).
 * - `error`      Decision POST failed (input preserved for retry).
 */
export type DomainSubmissionState = 'idle' | 'submitting' | 'resolved' | 'error';

/**
 * Async resolver injected into the VM. Returns `true` when the broker found and
 * resolved the pending request, `false` otherwise (unknown / already resolved).
 */
export type DomainApprovalResolver = (
  sessionId: string,
  requestId: number,
  request: ResolveDomainApprovalRequest,
) => Promise<boolean>;

/**
 * Async fetcher injected into the VM. Returns the current pending approvals for
 * the session (the list endpoint).
 */
export type DomainApprovalFetcher = (sessionId: string) => Promise<DomainApproval[]>;

export interface DomainApprovalVMConfig {
  /** Session whose broker this dialog drives. */
  sessionId: string;
  /** Initial pending approvals (the hook can refresh later via `setApprovals`). */
  initialApprovals?: DomainApproval[];
  /** Async fetcher for refreshing the pending list. */
  fetchApprovals?: DomainApprovalFetcher;
  /** Async resolver for posting decisions. */
  resolveApproval?: DomainApprovalResolver;
}

// =============================================================================
// Pure helpers (exported for unit testing)
// =============================================================================

/** Maps a UI action to the broker `DomainDecision`. */
export function decisionForAction(action: DomainApprovalAction): DomainDecision {
  switch (action) {
    case 'approve':
      return { action: 'allow' };
    case 'approve-session':
      return { action: 'allow-persist', scope: 'session' };
    case 'deny':
      return { action: 'deny' };
  }
}

/** Whether an action approves (opens egress). */
export function actionIsApproval(action: DomainApprovalAction): boolean {
  return action === 'approve' || action === 'approve-session';
}

/**
 * Builds the resolve request body for an action. A domain grant carries no
 * credential, so the body is just the decision.
 */
export function buildResolveRequest(
  _approval: DomainApproval,
  action: DomainApprovalAction,
): ResolveDomainApprovalRequest {
  return { decision: decisionForAction(action) };
}

// =============================================================================
// ViewModel
// =============================================================================

export class DomainApprovalVM {
  private readonly _sessionId: string;
  private _approvals: DomainApproval[];
  private readonly _fetcher: DomainApprovalFetcher | undefined;
  private readonly _resolver: DomainApprovalResolver | undefined;

  /** Per-request submission state, keyed by request id. */
  private readonly _states = new Map<number, DomainSubmissionState>();
  /** Per-request last error, keyed by request id. */
  private readonly _errors = new Map<number, string>();

  constructor(config: DomainApprovalVMConfig) {
    this._sessionId = config.sessionId;
    this._approvals = config.initialApprovals ? [...config.initialApprovals] : [];
    this._fetcher = config.fetchApprovals;
    this._resolver = config.resolveApproval;
  }

  // ---------------------------------------------------------------------------
  // Pending approvals
  // ---------------------------------------------------------------------------

  get sessionId(): string {
    return this._sessionId;
  }

  /** Current pending approvals (a copy to prevent external mutation). */
  get approvals(): DomainApproval[] {
    return [...this._approvals];
  }

  get pendingCount(): number {
    return this._approvals.length;
  }

  get hasPending(): boolean {
    return this._approvals.length > 0;
  }

  /** Replaces the pending list (e.g. after a poll), preserving in-flight input. */
  setApprovals(approvals: DomainApproval[]): void {
    this._approvals = [...approvals];
    // Drop transient state for requests that are no longer pending.
    const live = new Set(approvals.map(a => a.id));
    for (const id of [...this._states.keys()]) {
      if (!live.has(id)) this._states.delete(id);
    }
    for (const id of [...this._errors.keys()]) {
      if (!live.has(id)) this._errors.delete(id);
    }
  }

  /**
   * Refreshes the pending list from the injected fetcher. No-op when no fetcher
   * was configured. Returns the refreshed list.
   */
  async refresh(): Promise<DomainApproval[]> {
    if (!this._fetcher) return this.approvals;
    const items = await this._fetcher(this._sessionId);
    this.setApprovals(items);
    return this.approvals;
  }

  // ---------------------------------------------------------------------------
  // Per-request lookups
  // ---------------------------------------------------------------------------

  getApproval(requestId: number): DomainApproval | undefined {
    return this._approvals.find(a => a.id === requestId);
  }

  // ---------------------------------------------------------------------------
  // Submission state
  // ---------------------------------------------------------------------------

  getSubmissionState(requestId: number): DomainSubmissionState {
    return this._states.get(requestId) ?? 'idle';
  }

  getError(requestId: number): string | undefined {
    return this._errors.get(requestId);
  }

  isSubmitting(requestId: number): boolean {
    return this.getSubmissionState(requestId) === 'submitting';
  }

  /**
   * Whether the given action can currently be submitted for a request: the
   * request must be pending and not already in flight. A domain request needs no
   * credential, so any of the three actions is always submittable when idle.
   */
  canSubmit(requestId: number, _action: DomainApprovalAction): boolean {
    const approval = this.getApproval(requestId);
    if (!approval) return false;
    if (this.isSubmitting(requestId)) return false;
    return true;
  }

  // ---------------------------------------------------------------------------
  // Decision submission
  // ---------------------------------------------------------------------------

  /**
   * Resolves a pending request with the chosen action.
   *
   * On success the request is removed from the pending list (dismissed). On
   * failure the state becomes `error` so the user can retry. Returns `true` when
   * the broker resolved the request.
   */
  async submit(requestId: number, action: DomainApprovalAction): Promise<boolean> {
    const approval = this.getApproval(requestId);
    if (!approval) return false;
    if (!this.canSubmit(requestId, action)) return false;
    if (!this._resolver) {
      this._states.set(requestId, 'error');
      this._errors.set(requestId, format(t`No domain approval resolver configured`));
      return false;
    }

    const request = buildResolveRequest(approval, action);

    this._states.set(requestId, 'submitting');
    this._errors.delete(requestId);
    try {
      const resolved = await this._resolver(this._sessionId, requestId, request);
      // Whether resolved or already-gone, the request is no longer pending.
      this._approvals = this._approvals.filter(a => a.id !== requestId);
      this._states.delete(requestId);
      this._errors.delete(requestId);
      return resolved;
    } catch (err) {
      this._states.set(requestId, 'error');
      this._errors.set(requestId, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  /** Convenience wrappers mirroring the TUI's three actions. */
  approve(requestId: number): Promise<boolean> {
    return this.submit(requestId, 'approve');
  }

  approveForSession(requestId: number): Promise<boolean> {
    return this.submit(requestId, 'approve-session');
  }

  deny(requestId: number): Promise<boolean> {
    return this.submit(requestId, 'deny');
  }
}
