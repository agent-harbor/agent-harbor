/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SuggestionCard — WebUI moderated-driving **approver** card (Session-Sharing M9,
 * `Session-Sharing.md` §"Moderated Driving (Suggest-and-Approve)").
 *
 * The bespoke approver surface: it renders each `pending` proposal in the
 * approver's task-details view with the suggester attribution, the proposed
 * message body, and three inline actions:
 *
 *   - **Approve**  → deliver the proposal verbatim to the agent
 *                    (`POST .../{sid}/approve`).
 *   - **Edit**     → open an inline editor seeded with the body; **Approve edit**
 *                    delivers the modified text (edit-and-approve, nested
 *                    attribution `[from: X (suggested), approved by Y]`).
 *   - **Dismiss**  → resolve without delivering (`POST .../{sid}/dismiss`).
 *
 * It is the moderated-driving analog of {@link DomainApprovalCard} /
 * {@link LoginRequiredCard}: a thin renderer over {@link SuggestionVM} that
 * delegates every decision to the VM and re-reads VM state after each mutation
 * via a render tick (the established WebUI VM-binding idiom).
 */

import { For, Show, createSignal, type Accessor, type JSX } from 'solid-js';

import type { Suggestion } from '@agent-harbor/rest-client';
import { format, t, tn } from '../../../l10n';
import { SuggestionVM, suggesterAttribution } from '../../../viewmodel/suggestion-vm.js';
import { approvalActionLabel, approvingLabel, cancelLabel } from './card-labels.js';

// =============================================================================
// Props
// =============================================================================

export interface SuggestionCardProps {
  /** The view model driving the card(s). */
  vm: SuggestionVM;
  /**
   * Optional callback fired after a proposal is resolved (approved / dismissed),
   * so the host can re-sync other surfaces. Receives the resolved proposal id.
   */
  onResolved?: (suggestionId: string) => void;
  /**
   * Optional reactive revision the card folds into its VM reads. The host hook
   * passes its poll-driven `suggestions` signal so that when the backend queue
   * changes, the card re-reads and re-renders without a re-mount. Purely a
   * re-render trigger; the VM remains the source of truth.
   */
  revision?: Accessor<unknown>;
}

// =============================================================================
// Component
// =============================================================================

export function SuggestionCard(props: SuggestionCardProps): JSX.Element {
  // Render tick: bump after each VM mutation so the View re-reads VM getters.
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(n => n + 1);
  };
  const gate = (): void => {
    void tick();
    void props.revision?.();
  };

  // Inline dismiss-reason composer state. When the approver clicks Dismiss, the
  // card enters a "dismissing" mode for that proposal — revealing an optional
  // reason `<textarea>` + confirm/cancel — instead of resolving immediately. The
  // entered reason is passed to `vm.dismiss(id, reason)` on confirm. Only one
  // proposal is in dismissing mode at a time; these signals are reactive on
  // their own (no render tick needed).
  const [dismissingId, setDismissingId] = createSignal<string | null>(null);
  const [dismissReason, setDismissReason] = createSignal('');

  const suggestions = (): Suggestion[] => {
    gate();
    return props.vm.suggestions.filter(s => s.status === 'pending');
  };

  async function approve(id: string): Promise<void> {
    await props.vm.approve(id);
    bump();
    props.onResolved?.(id);
  }

  function beginDismiss(id: string): void {
    setDismissReason('');
    setDismissingId(id);
  }

  function cancelDismiss(): void {
    setDismissingId(null);
    setDismissReason('');
  }

  async function confirmDismiss(id: string): Promise<void> {
    const trimmed = dismissReason().trim();
    await props.vm.dismiss(id, trimmed.length > 0 ? trimmed : undefined);
    setDismissingId(null);
    setDismissReason('');
    bump();
    props.onResolved?.(id);
  }

  function beginEdit(id: string): void {
    props.vm.beginEdit(id);
    bump();
  }

  function cancelEdit(id: string): void {
    props.vm.cancelEdit(id);
    bump();
  }

  function setEditText(id: string, text: string): void {
    props.vm.setEditText(id, text);
    bump();
  }

  return (
    <div data-testid="suggestion-approver-dialog">
      <Show
        when={suggestions().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="suggestion-empty">
            {format(t`No pending suggestions.`)}
          </div>
        }
      >
        {/* Pending-count header (the approver-surface pending-proposal count). */}
        <div class="mb-2 flex items-center gap-2" data-testid="suggestion-pending-header">
          <span class="text-xs font-bold tracking-wider text-brand uppercase">
            {format(t`Suggestions`)}
          </span>
          <SuggestionPendingBadge count={suggestions().length} />
        </div>

        <For each={suggestions()}>
          {suggestion => {
            const submitting = (): boolean => {
              gate();
              return props.vm.isSubmitting(suggestion.id);
            };
            const error = (): string | undefined => {
              gate();
              return props.vm.getError(suggestion.id);
            };
            const editing = (): boolean => {
              gate();
              return props.vm.isEditing(suggestion.id);
            };
            const editText = (): string => {
              gate();
              return props.vm.getEditText(suggestion.id);
            };
            const canDecide = (): boolean => {
              gate();
              return props.vm.canDecide(suggestion.id);
            };
            const dismissing = (): boolean => dismissingId() === suggestion.id;

            return (
              <div
                class="mb-3 rounded-lg border border-brand-primary/40 bg-brand-primary/5 px-4 py-3"
                data-testid="suggestion-item"
                data-suggestion-id={suggestion.id}
                data-status={suggestion.status}
              >
                {/* Header — SUGGESTION label + suggester attribution. */}
                <div class="mb-2 flex items-center gap-2">
                  <span
                    class="h-2 w-2 flex-shrink-0 rounded-full bg-brand-primary"
                    aria-hidden="true"
                  />
                  <span
                    class="text-xs font-bold tracking-wider text-brand uppercase"
                    data-testid="suggestion-label"
                  >
                    {format(t`SUGGESTION`)}
                  </span>
                  <span
                    class="ms-1 rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                    data-testid="suggestion-suggester"
                  >
                    {suggesterAttribution(suggestion)}
                  </span>
                </div>

                {/* Proposed body — read view, or the inline editor when editing. */}
                <Show
                  when={editing()}
                  fallback={
                    <p
                      class="mb-3 text-sm break-words whitespace-pre-wrap text-primary"
                      dir="auto"
                      data-testid="suggestion-body"
                    >
                      {suggestion.body}
                    </p>
                  }
                >
                  <textarea
                    value={editText()}
                    onInput={e => setEditText(suggestion.id, e.currentTarget.value)}
                    rows={3}
                    class="mb-3 w-full resize-none rounded border border-brand-primary/40 bg-transparent p-2 text-sm text-primary outline-none placeholder-muted focus:border-brand-primary"
                    data-testid="suggestion-edit-input"
                    aria-label={format(t`Edit suggestion before approving`)}
                    dir="auto"
                  />
                </Show>

                {/* Inline decision error (kept for retry). */}
                <Show when={error()}>
                  <p class="mb-2 text-xs text-status-error" data-testid="suggestion-error">
                    {error()}
                  </p>
                </Show>

                {/* Inline optional dismiss-reason composer (dismissing mode). */}
                <Show when={dismissing()}>
                  <div class="mb-3">
                    <label
                      class="mb-1 block text-xs font-medium tracking-wider text-muted uppercase"
                      for={`suggestion-dismiss-reason-${suggestion.id}`}
                    >
                      {format(t`Reason (optional)`)}
                    </label>
                    <textarea
                      id={`suggestion-dismiss-reason-${suggestion.id}`}
                      value={dismissReason()}
                      disabled={submitting()}
                      onInput={e => setDismissReason(e.currentTarget.value)}
                      rows={2}
                      placeholder={format(t`Why is this being dismissed?`)}
                      dir="auto"
                      class="w-full resize-none rounded border border-status-error/40 bg-transparent p-2 text-sm text-primary outline-none placeholder-muted focus:border-status-error"
                      data-testid="suggestion-dismiss-reason"
                      aria-label={format(t`Dismiss reason (optional)`)}
                    />
                  </div>
                </Show>

                {/* Actions. */}
                <div class="flex flex-wrap gap-2" data-testid="suggestion-actions">
                  {/* Dismissing: confirm/cancel the inline reason composer. */}
                  <Show when={dismissing()}>
                    <button
                      type="button"
                      disabled={!canDecide()}
                      onClick={() => void confirmDismiss(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-status-error/40 bg-status-error/20 px-3 py-1.5 text-sm font-medium text-status-error-text transition-colors hover:bg-status-error/30 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-dismiss-confirm"
                    >
                      {submitting() ? format(t`Dismissing…`) : format(t`Confirm dismiss`)}
                    </button>
                    <button
                      type="button"
                      disabled={submitting()}
                      onClick={() => cancelDismiss()}
                      class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-secondary transition-colors hover:text-primary disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-dismiss-cancel"
                    >
                      {cancelLabel()}
                    </button>
                  </Show>

                  {/* Editing: approve-edit / cancel. */}
                  <Show when={editing() && !dismissing()}>
                    <button
                      type="button"
                      disabled={!canDecide()}
                      onClick={() => void approve(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm font-medium text-status-success-text transition-colors hover:bg-status-success/30 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-approve-edit"
                    >
                      {submitting() ? approvingLabel() : format(t`Approve edit`)}
                    </button>
                    <button
                      type="button"
                      onClick={() => cancelEdit(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-secondary transition-colors hover:text-primary"
                      data-testid="suggestion-edit-cancel"
                    >
                      {cancelLabel()}
                    </button>
                  </Show>

                  {/* Idle: approve / edit / dismiss. */}
                  <Show when={!editing() && !dismissing()}>
                    <button
                      type="button"
                      disabled={!canDecide()}
                      onClick={() => void approve(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm font-medium text-status-success-text transition-colors hover:bg-status-success/30 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-approve"
                    >
                      {submitting() ? approvingLabel() : approvalActionLabel('approve')}
                    </button>
                    <button
                      type="button"
                      disabled={!canDecide()}
                      onClick={() => beginEdit(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-secondary transition-colors hover:text-primary disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-edit"
                    >
                      {format(t({ ctx: 'verb' })`Edit`)}
                    </button>
                    <button
                      type="button"
                      disabled={!canDecide()}
                      onClick={() => beginDismiss(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-status-error/40 bg-status-error/20 px-3 py-1.5 text-sm font-medium text-status-error-text transition-colors hover:bg-status-error/30 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="suggestion-dismiss"
                    >
                      {format(t({ ctx: 'verb' })`Dismiss`)}
                    </button>
                  </Show>
                </div>
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
}

// =============================================================================
// Pending-count badge
// =============================================================================

/**
 * A small pending-proposal count badge — the moderated-driving pending-count
 * indicator surfaced beside the approver surface (and reusable in the presence
 * strip). Renders nothing when the count is zero.
 */
export function SuggestionPendingBadge(props: { count: number }): JSX.Element {
  const pendingLabel = () => {
    const count = props.count;
    return format(
      tn(
        '{$count} pending suggestion',
        '{$count} pending suggestions',
        { count },
        {
          comment: 'count: the number of suggestions waiting for a decision',
        },
      ),
    );
  };
  return (
    <Show when={props.count > 0}>
      <span
        class="inline-flex min-w-[1.25rem] items-center justify-center rounded-full border border-brand-primary/40 bg-brand-primary/20 px-1.5 py-0.5 text-[11px] font-bold text-brand"
        data-testid="suggestion-pending-badge"
        aria-label={pendingLabel()}
      >
        {props.count}
      </span>
    </Show>
  );
}

export default SuggestionCard;
