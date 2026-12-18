/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Suggestion (Moderated Driving) ViewModel — Session-Sharing M9
 * (`Session-Sharing.md` §"Moderated Driving (Suggest-and-Approve)").
 *
 * The WebUI **approver** decider surface: it holds the pending proposals for a
 * session (the `GET /sessions/{id}/suggestions` queue), exposes them to the
 * {@link SuggestionCard}, and resolves each one either by **approving**
 * (verbatim or **edit-and-approve** with an edited body → delivered to the
 * agent) or **dismissing** it (never delivered). The moderated-driving analog of
 * {@link DomainApprovalVM}.
 *
 * It also drives the {@link SuggestComposer} for a `suggest`-mode participant:
 * `submitProposal(text)` posts a new proposal (which is held for an approver
 * unless the policy auto-approves it).
 *
 * It mirrors the established pure-ViewModel pattern (see `domain-approval-vm.ts`
 * / `login-request-vm.ts`): no framework imports, all state held privately and
 * surfaced via getters, async ops driven through injected service callbacks so
 * the VM is deterministically testable. The View layer maps semantic state to
 * labels/colors/controls; the VM stores only logical state (including the
 * per-proposal inline-edit buffer).
 */

import type {
  Suggestion,
  SubmitSuggestionRequest,
  SubmitSuggestionResponse,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Per-proposal submission state machine.
 * - `idle`        Ready for a decision.
 * - `submitting`  Approve / dismiss POST in flight.
 * - `error`       Decision POST failed (proposal kept for retry).
 */
export type SuggestionSubmissionState = 'idle' | 'submitting' | 'error';

/** Composer (suggest-mode) submission state machine. */
export type ComposerState = 'idle' | 'submitting' | 'error';

/**
 * Async fetcher injected into the VM. Returns the current pending proposals for
 * the session (the list endpoint).
 */
export type SuggestionFetcher = (sessionId: string) => Promise<Suggestion[]>;

/**
 * Async approver injected into the VM. Delivers the proposal (verbatim, or the
 * `editedBody` when edit-and-approving). Returns the resolved proposal.
 */
export type SuggestionApprover = (
  sessionId: string,
  suggestionId: string,
  editedBody: string | undefined,
) => Promise<Suggestion>;

/**
 * Async dismisser injected into the VM. Dismisses the proposal (never
 * delivered). Returns the resolved proposal.
 */
export type SuggestionDismisser = (
  sessionId: string,
  suggestionId: string,
  reason: string | undefined,
) => Promise<Suggestion>;

/**
 * Async submitter injected into the VM for the suggest-mode composer. Posts a
 * new proposal and returns the submit response (including whether it
 * auto-approved on submit).
 */
export type SuggestionSubmitter = (
  sessionId: string,
  body: SubmitSuggestionRequest,
) => Promise<SubmitSuggestionResponse>;

export interface SuggestionVMConfig {
  /** Session whose proposal queue this drives. */
  sessionId: string;
  /** Initial pending proposals (the hook can refresh later via `setSuggestions`). */
  initialSuggestions?: Suggestion[];
  /** Async fetcher for refreshing the pending list. */
  fetchSuggestions?: SuggestionFetcher;
  /** Async approver for approve / edit-and-approve. */
  approveSuggestion?: SuggestionApprover;
  /** Async dismisser for dismiss. */
  dismissSuggestion?: SuggestionDismisser;
  /** Async submitter for the suggest-mode composer. */
  submitSuggestion?: SuggestionSubmitter;
}

// =============================================================================
// Pure helpers (exported for View reuse / unit testing)
// =============================================================================

/**
 * The attribution shown on a proposal card (`Alice (guest)`). When the proposal
 * carries an org-context request `category`, it is surfaced as a trailing
 * `(<category>)` suffix (`Alice (guest) (refactor)`).
 */
export function suggesterAttribution(suggestion: Suggestion): string {
  const name = suggestion.suggesterDisplay;
  // The kind is the server's participant-kind key (`guest`), shown as it is.
  const kind = suggestion.suggesterKind;
  const category = suggestion.category?.trim();
  if (kind && category) {
    return format(
      t({
        comment:
          'name: the suggester display name; kind: their participant kind (guest); category: the request category',
      })`${name} (${kind}) (${category})`,
    );
  }
  if (kind) {
    return format(
      t({
        comment: 'name: the suggester display name; kind: their participant kind (guest)',
      })`${name} (${kind})`,
    );
  }
  if (category) {
    return format(
      t({
        comment: 'name: the suggester display name; category: the request category',
      })`${name} (${category})`,
    );
  }
  return name;
}

/** Whether a proposal is still awaiting an approval decision. */
export function isPendingSuggestion(suggestion: Suggestion): boolean {
  return suggestion.status === 'pending';
}

// =============================================================================
// ViewModel
// =============================================================================

export class SuggestionVM {
  private readonly _sessionId: string;
  private _suggestions: Suggestion[];
  private readonly _fetcher: SuggestionFetcher | undefined;
  private readonly _approver: SuggestionApprover | undefined;
  private readonly _dismisser: SuggestionDismisser | undefined;
  private readonly _submitter: SuggestionSubmitter | undefined;

  /** Per-proposal decision-submission state, keyed by proposal id. */
  private readonly _states = new Map<string, SuggestionSubmissionState>();
  /** Per-proposal last error, keyed by proposal id. */
  private readonly _errors = new Map<string, string>();
  /** Per-proposal inline-edit buffer (present while editing), keyed by id. */
  private readonly _editBuffers = new Map<string, string>();

  /** Composer state for the suggest-mode participant. */
  private _composerState: ComposerState = 'idle';
  private _composerError: string | undefined;

  constructor(config: SuggestionVMConfig) {
    this._sessionId = config.sessionId;
    this._suggestions = config.initialSuggestions ? [...config.initialSuggestions] : [];
    this._fetcher = config.fetchSuggestions;
    this._approver = config.approveSuggestion;
    this._dismisser = config.dismissSuggestion;
    this._submitter = config.submitSuggestion;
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

  /** Count of proposals still awaiting a decision (the pending-count badge). */
  get pendingCount(): number {
    return this._suggestions.filter(isPendingSuggestion).length;
  }

  get hasPending(): boolean {
    return this.pendingCount > 0;
  }

  /** Replaces the pending list (e.g. after a poll), preserving in-flight state. */
  setSuggestions(suggestions: Suggestion[]): void {
    this._suggestions = [...suggestions];
    const live = new Set(suggestions.map(s => s.id));
    for (const id of [...this._states.keys()]) {
      if (!live.has(id)) this._states.delete(id);
    }
    for (const id of [...this._errors.keys()]) {
      if (!live.has(id)) this._errors.delete(id);
    }
    for (const id of [...this._editBuffers.keys()]) {
      if (!live.has(id)) this._editBuffers.delete(id);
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

  getSuggestion(suggestionId: string): Suggestion | undefined {
    return this._suggestions.find(s => s.id === suggestionId);
  }

  // ---------------------------------------------------------------------------
  // Decision state
  // ---------------------------------------------------------------------------

  getSubmissionState(suggestionId: string): SuggestionSubmissionState {
    return this._states.get(suggestionId) ?? 'idle';
  }

  getError(suggestionId: string): string | undefined {
    return this._errors.get(suggestionId);
  }

  isSubmitting(suggestionId: string): boolean {
    return this.getSubmissionState(suggestionId) === 'submitting';
  }

  /** Whether a decision can be submitted (proposal present, none in flight). */
  canDecide(suggestionId: string): boolean {
    const suggestion = this.getSuggestion(suggestionId);
    if (!suggestion) return false;
    if (this.isSubmitting(suggestionId)) return false;
    return true;
  }

  // ---------------------------------------------------------------------------
  // Inline edit buffer (edit-and-approve)
  // ---------------------------------------------------------------------------

  /** Whether the given proposal is currently in inline-edit mode. */
  isEditing(suggestionId: string): boolean {
    return this._editBuffers.has(suggestionId);
  }

  /** The current inline-edit buffer text (empty string if not editing). */
  getEditText(suggestionId: string): string {
    return this._editBuffers.get(suggestionId) ?? '';
  }

  /**
   * Enters inline-edit mode, seeding the buffer with the proposal's current
   * body. No-op if the proposal is unknown.
   */
  beginEdit(suggestionId: string): void {
    const suggestion = this.getSuggestion(suggestionId);
    if (!suggestion) return;
    this._editBuffers.set(suggestionId, suggestion.editedBody ?? suggestion.body);
  }

  /** Updates the inline-edit buffer text. */
  setEditText(suggestionId: string, text: string): void {
    this._editBuffers.set(suggestionId, text);
  }

  /** Discards the inline-edit buffer (leaves edit mode without approving). */
  cancelEdit(suggestionId: string): void {
    this._editBuffers.delete(suggestionId);
  }

  // ---------------------------------------------------------------------------
  // Approve / dismiss
  // ---------------------------------------------------------------------------

  /**
   * Approves a pending proposal, delivering it to the agent. When the proposal
   * is in inline-edit mode (or an explicit `editedBody` differing from the
   * original is provided), it becomes **edit-and-approve** — the edited text is
   * delivered instead. On success the proposal is removed from the pending list.
   * On failure the state becomes `error` for retry. Returns `true` when the
   * approve was delivered.
   */
  async approve(suggestionId: string, editedBody?: string): Promise<boolean> {
    const suggestion = this.getSuggestion(suggestionId);
    if (!suggestion) return false;
    if (!this.canDecide(suggestionId)) return false;
    if (!this._approver) {
      this._states.set(suggestionId, 'error');
      this._errors.set(suggestionId, format(t`No suggestion approver configured`));
      return false;
    }

    // Resolve the effective edited body: an explicit argument wins; otherwise
    // the inline-edit buffer (when editing) supplies it. A body equal to the
    // original proposal is treated as a verbatim approve (no `editedBody`).
    const buffered = this.isEditing(suggestionId) ? this.getEditText(suggestionId) : undefined;
    const candidate = editedBody ?? buffered;
    const effectiveEdited =
      candidate !== undefined && candidate !== suggestion.body ? candidate : undefined;

    this._states.set(suggestionId, 'submitting');
    this._errors.delete(suggestionId);
    try {
      await this._approver(this._sessionId, suggestionId, effectiveEdited);
      this._removeResolved(suggestionId);
      return true;
    } catch (err) {
      this._states.set(suggestionId, 'error');
      this._errors.set(suggestionId, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  /**
   * Dismisses a pending proposal (never delivered). On success the proposal is
   * removed from the pending list. On failure the state becomes `error` for
   * retry. Returns `true` when the dismiss was accepted.
   */
  async dismiss(suggestionId: string, reason?: string): Promise<boolean> {
    const suggestion = this.getSuggestion(suggestionId);
    if (!suggestion) return false;
    if (!this.canDecide(suggestionId)) return false;
    if (!this._dismisser) {
      this._states.set(suggestionId, 'error');
      this._errors.set(suggestionId, format(t`No suggestion dismisser configured`));
      return false;
    }

    this._states.set(suggestionId, 'submitting');
    this._errors.delete(suggestionId);
    try {
      await this._dismisser(this._sessionId, suggestionId, reason);
      this._removeResolved(suggestionId);
      return true;
    } catch (err) {
      this._states.set(suggestionId, 'error');
      this._errors.set(suggestionId, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  private _removeResolved(suggestionId: string): void {
    this._suggestions = this._suggestions.filter(s => s.id !== suggestionId);
    this._states.delete(suggestionId);
    this._errors.delete(suggestionId);
    this._editBuffers.delete(suggestionId);
  }

  // ---------------------------------------------------------------------------
  // Composer (suggest-mode participant)
  // ---------------------------------------------------------------------------

  get composerState(): ComposerState {
    return this._composerState;
  }

  get composerError(): string | undefined {
    return this._composerError;
  }

  get isComposerSubmitting(): boolean {
    return this._composerState === 'submitting';
  }

  /**
   * Submits a new proposal for the session (suggest-mode composer). The message
   * is held for an approver unless the policy auto-approves it. Returns the
   * submit response on success (so the View can surface an auto-approved
   * confirmation), or `undefined` on failure (with `composerError` set).
   */
  async submitProposal(
    text: string,
    opts: { displayName?: string; category?: string } = {},
  ): Promise<SubmitSuggestionResponse | undefined> {
    const input = text.trim();
    if (input.length === 0) return undefined;
    if (this.isComposerSubmitting) return undefined;
    if (!this._submitter) {
      this._composerState = 'error';
      this._composerError = format(t`No suggestion submitter configured`);
      return undefined;
    }

    const body: SubmitSuggestionRequest = { input };
    if (opts.displayName) body.displayName = opts.displayName;
    if (opts.category) body.category = opts.category;

    this._composerState = 'submitting';
    this._composerError = undefined;
    try {
      const resp = await this._submitter(this._sessionId, body);
      this._composerState = 'idle';
      return resp;
    } catch (err) {
      this._composerState = 'error';
      this._composerError = err instanceof Error ? err.message : String(err);
      return undefined;
    }
  }
}
