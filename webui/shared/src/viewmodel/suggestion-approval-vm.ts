/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Suggestion Approval ViewModel (Session-Sharing M9 — Moderated Driving, the
 * bespoke WebUI approver surface).
 *
 * The WebUI decider surface for the moderated-driving approval queue: it fetches
 * the pending `Suggestion`s for a session (`GET /sessions/{id}/suggestions`),
 * exposes them to a component, and resolves each one — **approve** (deliver the
 * proposal verbatim), **edit-and-approve** (deliver an edited body), or
 * **dismiss** (never deliver, optional reason). It mirrors the established
 * pure-ViewModel pattern of {@link DomainApprovalVM}/{@link SudoApprovalVM}: no
 * framework imports, all state held privately and surfaced via getters, async
 * ops driven through injected service callbacks so the VM is deterministically
 * testable.
 *
 * Each pending proposal has a small per-request UI **mode** state machine so the
 * View can toggle between the compact action row, an inline edit composer, and an
 * inline dismiss-reason composer without holding any of that state itself.
 */

import type { Suggestion } from '@agent-harbor/rest-client';

// =============================================================================
// Types
// =============================================================================

/**
 * The per-proposal interaction mode.
 * - `idle`       Showing the compact [Approve] [Edit & Approve] [Dismiss] row.
 * - `editing`    Showing the edit composer for edit-and-approve.
 * - `dismissing` Showing the optional dismiss-reason composer.
 */
export type SuggestionMode = 'idle' | 'editing' | 'dismissing';

/**
 * Per-proposal submission state machine.
 * - `idle`       Ready for input.
 * - `submitting` Decision POST in flight.
 * - `error`      Decision POST failed (input preserved for retry).
 */
export type SuggestionSubmissionState = 'idle' | 'submitting' | 'error';

/** Async resolver for an approve / edit-and-approve. Returns whether it delivered. */
export type SuggestionApproveResolver = (
  sessionId: string,
  suggestionId: string,
  options: { editedBody?: string; approverName?: string },
) => Promise<boolean>;

/** Async resolver for a dismiss. Returns whether the proposal was resolved. */
export type SuggestionDismissResolver = (
  sessionId: string,
  suggestionId: string,
  options: { reason?: string },
) => Promise<boolean>;

/** Async fetcher for the pending queue (the list endpoint). */
export type SuggestionFetcher = (sessionId: string) => Promise<Suggestion[]>;

export interface SuggestionApprovalVMConfig {
  /** Session whose approval queue this dialog drives. */
  sessionId: string;
  /** Initial pending proposals (the hook can refresh later via `setSuggestions`). */
  initialSuggestions?: Suggestion[];
  /** Async fetcher for refreshing the pending list. */
  fetchSuggestions?: SuggestionFetcher;
  /** Async resolver for approve / edit-and-approve. */
  approveSuggestion?: SuggestionApproveResolver;
  /** Async resolver for dismiss. */
  dismissSuggestion?: SuggestionDismissResolver;
  /** The approver's display name, sent as `approverName` on approve. */
  approverName?: string;
}

// =============================================================================
// ViewModel
// =============================================================================

export class SuggestionApprovalVM {
  private readonly _sessionId: string;
  private _suggestions: Suggestion[];
  private readonly _fetcher: SuggestionFetcher | undefined;
  private readonly _approve: SuggestionApproveResolver | undefined;
  private readonly _dismiss: SuggestionDismissResolver | undefined;
  private readonly _approverName: string | undefined;

  /** Per-proposal submission state, keyed by proposal id. */
  private readonly _states = new Map<string, SuggestionSubmissionState>();
  /** Per-proposal last error, keyed by proposal id. */
  private readonly _errors = new Map<string, string>();
  /** Per-proposal UI mode, keyed by proposal id. */
  private readonly _modes = new Map<string, SuggestionMode>();
  /** Per-proposal edit-composer draft, keyed by proposal id. */
  private readonly _editBodies = new Map<string, string>();
  /** Per-proposal dismiss-reason draft, keyed by proposal id. */
  private readonly _reasons = new Map<string, string>();

  constructor(config: SuggestionApprovalVMConfig) {
    this._sessionId = config.sessionId;
    this._suggestions = config.initialSuggestions ? [...config.initialSuggestions] : [];
    this._fetcher = config.fetchSuggestions;
    this._approve = config.approveSuggestion;
    this._dismiss = config.dismissSuggestion;
    this._approverName = config.approverName;
  }

  // ---------------------------------------------------------------------------
  // Pending proposals
  // ---------------------------------------------------------------------------

  get sessionId(): string {
    return this._sessionId;
  }

  /** Current pending proposals (a copy to prevent external mutation). */
  get suggestions(): Suggestion[] {
    return [...this._suggestions];
  }

  get pendingCount(): number {
    return this._suggestions.length;
  }

  get hasPending(): boolean {
    return this._suggestions.length > 0;
  }

  /** Replaces the pending list (e.g. after a poll), preserving in-flight input. */
  setSuggestions(suggestions: Suggestion[]): void {
    this._suggestions = [...suggestions];
    // Drop transient state for proposals that are no longer pending.
    const live = new Set(suggestions.map(s => s.id));
    for (const map of [this._states, this._errors, this._modes, this._editBodies, this._reasons]) {
      for (const id of [...map.keys()]) {
        if (!live.has(id)) map.delete(id);
      }
    }
  }

  /**
   * Refreshes the pending list from the injected fetcher. No-op when no fetcher
   * was configured. Returns the refreshed list.
   */
  async refresh(): Promise<Suggestion[]> {
    if (!this._fetcher) return this.suggestions;
    const items = await this._fetcher(this._sessionId);
    this.setSuggestions(items);
    return this.suggestions;
  }

  getSuggestion(id: string): Suggestion | undefined {
    return this._suggestions.find(s => s.id === id);
  }

  // ---------------------------------------------------------------------------
  // Per-proposal UI mode
  // ---------------------------------------------------------------------------

  getMode(id: string): SuggestionMode {
    return this._modes.get(id) ?? 'idle';
  }

  isEditing(id: string): boolean {
    return this.getMode(id) === 'editing';
  }

  isDismissing(id: string): boolean {
    return this.getMode(id) === 'dismissing';
  }

  /** Opens the edit composer, seeding the draft with the proposed body. */
  startEditing(id: string): void {
    const s = this.getSuggestion(id);
    if (!s) return;
    if (!this._editBodies.has(id)) {
      this._editBodies.set(id, s.editedBody ?? s.body);
    }
    this._modes.set(id, 'editing');
  }

  /** Opens the dismiss-reason composer. */
  startDismissing(id: string): void {
    if (!this.getSuggestion(id)) return;
    this._modes.set(id, 'dismissing');
  }

  /** Returns to the compact action row. */
  cancel(id: string): void {
    this._modes.set(id, 'idle');
  }

  getEditBody(id: string): string {
    const draft = this._editBodies.get(id);
    if (draft !== undefined) return draft;
    const s = this.getSuggestion(id);
    return s ? (s.editedBody ?? s.body) : '';
  }

  setEditBody(id: string, value: string): void {
    this._editBodies.set(id, value);
  }

  getReason(id: string): string {
    return this._reasons.get(id) ?? '';
  }

  setReason(id: string, value: string): void {
    this._reasons.set(id, value);
  }

  // ---------------------------------------------------------------------------
  // Submission state
  // ---------------------------------------------------------------------------

  getSubmissionState(id: string): SuggestionSubmissionState {
    return this._states.get(id) ?? 'idle';
  }

  getError(id: string): string | undefined {
    return this._errors.get(id);
  }

  isSubmitting(id: string): boolean {
    return this.getSubmissionState(id) === 'submitting';
  }

  /** A proposal can be resolved when it is pending and not already in flight. */
  canSubmit(id: string): boolean {
    if (!this.getSuggestion(id)) return false;
    return !this.isSubmitting(id);
  }

  // ---------------------------------------------------------------------------
  // Decision submission
  // ---------------------------------------------------------------------------

  /** Approve the proposal verbatim. */
  approve(id: string): Promise<boolean> {
    return this.resolveApprove(id, undefined);
  }

  /**
   * Approve the proposal with the edit-composer draft as the delivered body
   * (edit-and-approve). Falls back to a verbatim approve when the draft is empty.
   */
  approveEdited(id: string): Promise<boolean> {
    const edited = this.getEditBody(id).trim();
    return this.resolveApprove(id, edited.length > 0 ? edited : undefined);
  }

  /** Dismiss the proposal with the reason-composer draft (if any). */
  dismiss(id: string): Promise<boolean> {
    const reason = this.getReason(id).trim();
    return this.resolveDismiss(id, reason.length > 0 ? reason : undefined);
  }

  private async resolveApprove(id: string, editedBody: string | undefined): Promise<boolean> {
    const s = this.getSuggestion(id);
    if (!s || !this.canSubmit(id)) return false;
    if (!this._approve) {
      this._states.set(id, 'error');
      this._errors.set(id, 'No suggestion approve resolver configured');
      return false;
    }
    const options: { editedBody?: string; approverName?: string } = {};
    if (editedBody !== undefined) options.editedBody = editedBody;
    if (this._approverName !== undefined) options.approverName = this._approverName;

    this._states.set(id, 'submitting');
    this._errors.delete(id);
    try {
      const delivered = await this._approve(this._sessionId, id, options);
      this.drop(id);
      return delivered;
    } catch (err) {
      this._states.set(id, 'error');
      this._errors.set(id, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  private async resolveDismiss(id: string, reason: string | undefined): Promise<boolean> {
    const s = this.getSuggestion(id);
    if (!s || !this.canSubmit(id)) return false;
    if (!this._dismiss) {
      this._states.set(id, 'error');
      this._errors.set(id, 'No suggestion dismiss resolver configured');
      return false;
    }
    const options: { reason?: string } = {};
    if (reason !== undefined) options.reason = reason;

    this._states.set(id, 'submitting');
    this._errors.delete(id);
    try {
      const resolved = await this._dismiss(this._sessionId, id, options);
      this.drop(id);
      return resolved;
    } catch (err) {
      this._states.set(id, 'error');
      this._errors.set(id, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  /** Removes a resolved proposal and its transient state from the queue. */
  private drop(id: string): void {
    this._suggestions = this._suggestions.filter(s => s.id !== id);
    this._states.delete(id);
    this._errors.delete(id);
    this._modes.delete(id);
    this._editBodies.delete(id);
    this._reasons.delete(id);
  }
}
