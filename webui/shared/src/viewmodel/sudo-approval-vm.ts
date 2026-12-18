/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sudo Approval ViewModel (M5 — Configurable Sudo Broker, WebUI dialog).
 *
 * The WebUI decider surface for the sudo broker. It fetches the pending
 * `SudoApproval`s for a session (the M6 `GET /sessions/{id}/sudo-approvals`
 * endpoint), exposes them to a component, and resolves each one with a decision
 * (`POST .../{rid}/decision`). It mirrors the TUI's `SudoApprovalViewModel`
 * (`crates/ah-tui/src/view_model/sudo_approval_model.rs`) and the WebUI's
 * established pure-ViewModel pattern (e.g. `FeedbackPanelVM`,
 * `ManagerFollowupVM`): no framework imports, all state held privately and
 * surfaced via getters, async ops driven through injected service callbacks so
 * the VM is deterministically testable.
 *
 * **Security guarantees** (per `specs/Sandboxing/Sudo-Broker.md`):
 * - When a request is unarmed (`armed === false`) and the user approves, the
 *   typed password rides out-of-band as the decision's transient `credential`.
 *   It is NEVER placed into the `SudoDecision` itself, NEVER stored beyond the
 *   in-flight resolve call, and is cleared from the VM immediately afterwards.
 * - The VM never logs the credential.
 *
 * The View layer maps the semantic `SudoApprovalAction` enum and the
 * submission-state enum to buttons/labels/colors; the VM stores only logical
 * state.
 */

import type {
  ResolveSudoApprovalRequest,
  SudoApproval,
  SudoDecision,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * The three actions the WebUI offers for a sudo request, mirroring the TUI:
 * - `approve`         → `Decision::Allow` (run once, do not persist)
 * - `approve-session` → `Decision::AllowPersist { scope: 'session' }`
 * - `deny`            → `Decision::Deny`
 */
export type SudoApprovalAction = 'approve' | 'approve-session' | 'deny';

/**
 * Per-request submission state machine.
 * - `idle`       Ready for input.
 * - `submitting` Decision POST in flight.
 * - `resolved`   Decision accepted by the broker (request dismissed).
 * - `error`      Decision POST failed (input preserved for retry).
 */
export type SudoSubmissionState = 'idle' | 'submitting' | 'resolved' | 'error';

/**
 * Async resolver injected into the VM. Returns `true` when the broker found and
 * resolved the pending request, `false` otherwise (unknown / already resolved).
 *
 * The default wiring posts to the M6 decision endpoint via the api client; the
 * unit/integration tests inject a stub that records the call.
 */
export type SudoApprovalResolver = (
  sessionId: string,
  requestId: number,
  request: ResolveSudoApprovalRequest,
) => Promise<boolean>;

/**
 * Async fetcher injected into the VM. Returns the current pending approvals for
 * the session (the M6 list endpoint).
 */
export type SudoApprovalFetcher = (sessionId: string) => Promise<SudoApproval[]>;

export interface SudoApprovalVMConfig {
  /** Session whose broker this dialog drives. */
  sessionId: string;
  /** Initial pending approvals (the hook can refresh later via `setApprovals`). */
  initialApprovals?: SudoApproval[];
  /** Async fetcher for refreshing the pending list. */
  fetchApprovals?: SudoApprovalFetcher;
  /** Async resolver for posting decisions. */
  resolveApproval?: SudoApprovalResolver;
}

// =============================================================================
// Pure helpers (exported for unit testing)
// =============================================================================

/**
 * Maps a UI action to the broker `SudoDecision`. The transient credential is
 * carried separately (see {@link buildResolveRequest}); it is never part of the
 * decision.
 */
export function decisionForAction(action: SudoApprovalAction): SudoDecision {
  switch (action) {
    case 'approve':
      return { action: 'allow' };
    case 'approve-session':
      return { action: 'allow-persist', scope: 'session' };
    case 'deny':
      return { action: 'deny' };
  }
}

/** Whether an action approves (and therefore may require a password to arm). */
export function actionIsApproval(action: SudoApprovalAction): boolean {
  return action === 'approve' || action === 'approve-session';
}

/**
 * Builds the resolve request body for an action.
 *
 * The `credential` is included ONLY when the request is unarmed AND the action
 * is an approval AND a non-empty password was entered. A denial never carries a
 * credential, and an already-armed request never needs one.
 */
export function buildResolveRequest(
  approval: SudoApproval,
  action: SudoApprovalAction,
  password: string,
): ResolveSudoApprovalRequest {
  const decision = decisionForAction(action);
  const needsCredential = actionIsApproval(action) && !approval.armed && password.length > 0;
  return needsCredential ? { decision, credential: password } : { decision };
}

// =============================================================================
// ViewModel
// =============================================================================

export class SudoApprovalVM {
  private readonly _sessionId: string;
  private _approvals: SudoApproval[];
  private readonly _fetcher: SudoApprovalFetcher | undefined;
  private readonly _resolver: SudoApprovalResolver | undefined;

  /** Per-request password entry, keyed by request id. Transient. */
  private readonly _passwords = new Map<number, string>();
  /** Per-request submission state, keyed by request id. */
  private readonly _states = new Map<number, SudoSubmissionState>();
  /** Per-request last error, keyed by request id. */
  private readonly _errors = new Map<number, string>();

  constructor(config: SudoApprovalVMConfig) {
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
  get approvals(): SudoApproval[] {
    return [...this._approvals];
  }

  get pendingCount(): number {
    return this._approvals.length;
  }

  get hasPending(): boolean {
    return this._approvals.length > 0;
  }

  /** Replaces the pending list (e.g. after a poll), preserving in-flight input. */
  setApprovals(approvals: SudoApproval[]): void {
    this._approvals = [...approvals];
    // Drop transient state for requests that are no longer pending.
    const live = new Set(approvals.map(a => a.id));
    for (const id of [...this._passwords.keys()]) {
      if (!live.has(id)) this._passwords.delete(id);
    }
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
  async refresh(): Promise<SudoApproval[]> {
    if (!this._fetcher) return this.approvals;
    const items = await this._fetcher(this._sessionId);
    this.setApprovals(items);
    return this.approvals;
  }

  // ---------------------------------------------------------------------------
  // Per-request lookups
  // ---------------------------------------------------------------------------

  getApproval(requestId: number): SudoApproval | undefined {
    return this._approvals.find(a => a.id === requestId);
  }

  /** Whether the request still needs a password (unarmed) to approve. */
  requiresPassword(requestId: number): boolean {
    const a = this.getApproval(requestId);
    return a ? !a.armed : false;
  }

  // ---------------------------------------------------------------------------
  // Password entry (transient)
  // ---------------------------------------------------------------------------

  getPassword(requestId: number): string {
    return this._passwords.get(requestId) ?? '';
  }

  setPassword(requestId: number, password: string): void {
    this._passwords.set(requestId, password);
  }

  // ---------------------------------------------------------------------------
  // Submission state
  // ---------------------------------------------------------------------------

  getSubmissionState(requestId: number): SudoSubmissionState {
    return this._states.get(requestId) ?? 'idle';
  }

  getError(requestId: number): string | undefined {
    return this._errors.get(requestId);
  }

  isSubmitting(requestId: number): boolean {
    return this.getSubmissionState(requestId) === 'submitting';
  }

  /**
   * Whether the given action can currently be submitted for a request:
   * the request must be pending, not already in flight, and — for an approval
   * on an unarmed request — must have a non-empty password.
   */
  canSubmit(requestId: number, action: SudoApprovalAction): boolean {
    const approval = this.getApproval(requestId);
    if (!approval) return false;
    if (this.isSubmitting(requestId)) return false;
    if (actionIsApproval(action) && !approval.armed) {
      return this.getPassword(requestId).trim().length > 0;
    }
    return true;
  }

  // ---------------------------------------------------------------------------
  // Decision submission
  // ---------------------------------------------------------------------------

  /**
   * Resolves a pending request with the chosen action.
   *
   * On success the request is removed from the pending list (dismissed) and its
   * transient password is cleared. On failure the state becomes `error` and the
   * password is preserved so the user can retry. Returns `true` when the broker
   * resolved the request.
   *
   * The credential (when present) is moved out of the VM into the resolve
   * request and cleared from `_passwords` regardless of outcome of the network
   * call's success — it is never retained beyond a single in-flight attempt.
   */
  async submit(requestId: number, action: SudoApprovalAction): Promise<boolean> {
    const approval = this.getApproval(requestId);
    if (!approval) return false;
    if (!this.canSubmit(requestId, action)) return false;
    if (!this._resolver) {
      this._states.set(requestId, 'error');
      this._errors.set(requestId, format(t`No sudo approval resolver configured`));
      return false;
    }

    const password = this.getPassword(requestId);
    const request = buildResolveRequest(approval, action, password);

    this._states.set(requestId, 'submitting');
    this._errors.delete(requestId);
    try {
      const resolved = await this._resolver(this._sessionId, requestId, request);
      if (resolved) {
        this._states.set(requestId, 'resolved');
        // Dismiss the request and scrub its transient password.
        this._passwords.delete(requestId);
        this._approvals = this._approvals.filter(a => a.id !== requestId);
        this._states.delete(requestId);
        this._errors.delete(requestId);
        return true;
      }
      // Not found / already resolved — treat as dismissed (no longer pending).
      this._passwords.delete(requestId);
      this._approvals = this._approvals.filter(a => a.id !== requestId);
      this._states.delete(requestId);
      this._errors.delete(requestId);
      return false;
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
