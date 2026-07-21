/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SuggestionApprovalCard — the bespoke WebUI moderated-driving approver surface
 * (Session-Sharing M9). Renders each pending `Suggestion` from the approval queue
 * with the suggester's attribution + the proposed body and the three approver
 * actions from `Session-Sharing.md` §"Moderated Driving (Suggest-and-Approve)":
 *
 *   "<suggester> suggested: '<body>'"
 *   [ Approve ] [ Edit & Approve ] [ Dismiss ]
 *
 * "Edit & Approve" opens an inline composer seeded with the proposed body; the
 * edited text is delivered as `editedBody`. "Dismiss" opens an inline optional
 * reason composer. Only on approval is the proposal ever delivered to the agent
 * (the trust-elevation gate); a dismiss never reaches it.
 *
 * This View is a thin renderer over {@link SuggestionApprovalVM}: it delegates
 * every decision to the VM and re-reads VM state after each mutation via a render
 * tick (the established WebUI VM-binding idiom, matching `DomainApprovalCard`).
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import type { Suggestion } from '@agent-harbor/rest-client';
import { SuggestionApprovalVM } from '../../../viewmodel/suggestion-approval-vm.js';

// =============================================================================
// View-layer presentation helpers (text lives in the View, not the VM)
// =============================================================================

/**
 * Attribution line for a proposal. Kept in the View layer because it is
 * user-facing copy (i18n-translatable), per the WebUI ViewModel guidelines.
 */
export function suggesterAttribution(suggestion: Suggestion): string {
  const category = suggestion.category?.trim();
  const base = `${suggestion.suggesterDisplay} suggested`;
  return category ? `${base} (${category})` : base;
}

// =============================================================================
// Props
// =============================================================================

export interface SuggestionApprovalCardProps {
  /** The view model driving this dialog. */
  vm: SuggestionApprovalVM;
  /**
   * Optional callback fired after a proposal is resolved (approve /
   * edit-and-approve / dismiss), so the host can refresh other surfaces (e.g. the
   * presence-strip pending count). Receives the resolved proposal id.
   */
  onResolved?: (suggestionId: string) => void;
}

// =============================================================================
// Component
// =============================================================================

export function SuggestionApprovalCard(props: SuggestionApprovalCardProps): JSX.Element {
  // Render tick: bump after each VM mutation so the View re-reads VM getters.
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(t => t + 1);
  };

  // Reactive view over the VM's pending list (re-read on every tick).
  const suggestions = (): Suggestion[] => {
    void tick();
    return props.vm.suggestions;
  };

  async function runApprove(id: string): Promise<void> {
    await props.vm.approve(id);
    bump();
    props.onResolved?.(id);
  }

  async function runApproveEdited(id: string): Promise<void> {
    await props.vm.approveEdited(id);
    bump();
    props.onResolved?.(id);
  }

  async function runDismiss(id: string): Promise<void> {
    await props.vm.dismiss(id);
    bump();
    props.onResolved?.(id);
  }

  function onEditInput(id: string, value: string): void {
    props.vm.setEditBody(id, value);
    bump();
  }

  function onReasonInput(id: string, value: string): void {
    props.vm.setReason(id, value);
    bump();
  }

  function toggle(id: string, action: 'edit' | 'dismiss'): void {
    if (action === 'edit') props.vm.startEditing(id);
    else props.vm.startDismissing(id);
    bump();
  }

  function cancel(id: string): void {
    props.vm.cancel(id);
    bump();
  }

  return (
    <div data-testid="suggestion-approval-dialog">
      <Show
        when={suggestions().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="suggestion-approval-empty">
            No pending moderated-driving proposals.
          </div>
        }
      >
        <For each={suggestions()}>
          {suggestion => {
            const mode = (): ReturnType<SuggestionApprovalVM['getMode']> => {
              void tick();
              return props.vm.getMode(suggestion.id);
            };
            const submitting = (): boolean => {
              void tick();
              return props.vm.isSubmitting(suggestion.id);
            };
            const error = (): string | undefined => {
              void tick();
              return props.vm.getError(suggestion.id);
            };
            const editBody = (): string => {
              void tick();
              return props.vm.getEditBody(suggestion.id);
            };
            const reason = (): string => {
              void tick();
              return props.vm.getReason(suggestion.id);
            };
            const canSubmit = (): boolean => {
              void tick();
              return props.vm.canSubmit(suggestion.id);
            };

            return (
              <div
                class="mb-3 rounded-lg border border-cyan-500/40 bg-cyan-950/20 px-4 py-3"
                data-testid="suggestion-approval-item"
                data-suggestion-id={suggestion.id}
              >
                {/* Header + suggester attribution */}
                <div class="mb-2 flex items-center gap-2">
                  <svg
                    class="h-4 w-4 flex-shrink-0 text-cyan-400"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M8 12h.01M12 12h.01M16 12h.01M21 12c0 4.418-4.03 8-9 8a9.86 9.86 0 01-4-.8L3 20l1.395-3.72C3.512 15.042 3 13.574 3 12c0-4.418 4.03-8 9-8s9 3.582 9 8z"
                    />
                  </svg>
                  <span
                    class="text-sm font-medium text-cyan-300"
                    data-testid="suggestion-approval-attribution"
                  >
                    {suggesterAttribution(suggestion)}
                  </span>
                </div>

                {/* Proposed body */}
                <p
                  class="mb-3 text-sm whitespace-pre-wrap break-words text-primary"
                  data-testid="suggestion-approval-body"
                >
                  {suggestion.body}
                </p>

                {/* Inline edit composer (edit-and-approve) */}
                <Show when={mode() === 'editing'}>
                  <div class="mb-3">
                    <label
                      class="mb-1 block text-xs font-medium tracking-wider text-muted uppercase"
                      for={`suggestion-edit-${suggestion.id}`}
                    >
                      Edit before approving
                    </label>
                    <textarea
                      id={`suggestion-edit-${suggestion.id}`}
                      rows={3}
                      value={editBody()}
                      disabled={submitting()}
                      onInput={e => onEditInput(suggestion.id, e.currentTarget.value)}
                      class="w-full resize-none rounded-lg border border-bdr bg-surface-hover px-3 py-2 text-sm text-primary placeholder-muted focus:border-cyan-500/50 focus:ring-1 focus:ring-cyan-500/30 focus:outline-none"
                      data-testid="suggestion-approval-edit-input"
                    />
                  </div>
                </Show>

                {/* Inline optional dismiss-reason composer */}
                <Show when={mode() === 'dismissing'}>
                  <div class="mb-3">
                    <label
                      class="mb-1 block text-xs font-medium tracking-wider text-muted uppercase"
                      for={`suggestion-reason-${suggestion.id}`}
                    >
                      Reason (optional)
                    </label>
                    <input
                      id={`suggestion-reason-${suggestion.id}`}
                      type="text"
                      value={reason()}
                      disabled={submitting()}
                      onInput={e => onReasonInput(suggestion.id, e.currentTarget.value)}
                      placeholder="Why is this being dismissed?"
                      class="w-full rounded-lg border border-bdr bg-surface-hover px-3 py-2 text-sm text-primary placeholder-muted focus:border-red-500/50 focus:ring-1 focus:ring-red-500/30 focus:outline-none"
                      data-testid="suggestion-approval-reason-input"
                    />
                  </div>
                </Show>

                {/* Error */}
                <Show when={error()}>
                  <p class="mb-2 text-xs text-red-400" data-testid="suggestion-approval-error">
                    {error()}
                  </p>
                </Show>

                {/* Actions */}
                <div class="flex flex-wrap gap-2" data-testid="suggestion-approval-actions">
                  <Show when={mode() === 'idle'}>
                    <button
                      type="button"
                      disabled={!canSubmit()}
                      onClick={() => void runApprove(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-emerald-500/40 bg-emerald-500/20 px-3 py-1.5 text-sm font-medium text-emerald-300 transition-all duration-200 hover:bg-emerald-500/30 focus-visible:ring-2 focus-visible:ring-emerald-400 focus-visible:outline-none disabled:cursor-not-allowed disabled:border-bdr disabled:bg-surface-hover disabled:text-muted"
                      data-testid="suggestion-approval-approve"
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      disabled={!canSubmit()}
                      onClick={() => toggle(suggestion.id, 'edit')}
                      class="cursor-pointer rounded-lg border border-cyan-500/40 bg-cyan-500/20 px-3 py-1.5 text-sm font-medium text-cyan-300 transition-all duration-200 hover:bg-cyan-500/30 focus-visible:ring-2 focus-visible:ring-cyan-400 focus-visible:outline-none disabled:cursor-not-allowed disabled:border-bdr disabled:bg-surface-hover disabled:text-muted"
                      data-testid="suggestion-approval-edit"
                    >
                      Edit &amp; Approve
                    </button>
                    <button
                      type="button"
                      disabled={!canSubmit()}
                      onClick={() => toggle(suggestion.id, 'dismiss')}
                      class="cursor-pointer rounded-lg border border-red-500/40 bg-red-500/20 px-3 py-1.5 text-sm font-medium text-red-300 transition-all duration-200 hover:bg-red-500/30 focus-visible:ring-2 focus-visible:ring-red-400 focus-visible:outline-none disabled:cursor-not-allowed disabled:border-bdr disabled:bg-surface-hover disabled:text-muted"
                      data-testid="suggestion-approval-dismiss"
                    >
                      Dismiss
                    </button>
                  </Show>

                  <Show when={mode() === 'editing'}>
                    <button
                      type="button"
                      disabled={!canSubmit()}
                      onClick={() => void runApproveEdited(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-emerald-500/40 bg-emerald-500/20 px-3 py-1.5 text-sm font-medium text-emerald-300 transition-all duration-200 hover:bg-emerald-500/30 focus-visible:ring-2 focus-visible:ring-emerald-400 focus-visible:outline-none disabled:cursor-not-allowed disabled:border-bdr disabled:bg-surface-hover disabled:text-muted"
                      data-testid="suggestion-approval-approve-edited"
                    >
                      Approve edited
                    </button>
                    <button
                      type="button"
                      disabled={submitting()}
                      onClick={() => cancel(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-muted transition-all duration-200 hover:bg-surface focus-visible:outline-none"
                      data-testid="suggestion-approval-edit-cancel"
                    >
                      Cancel
                    </button>
                  </Show>

                  <Show when={mode() === 'dismissing'}>
                    <button
                      type="button"
                      disabled={!canSubmit()}
                      onClick={() => void runDismiss(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-red-500/40 bg-red-500/20 px-3 py-1.5 text-sm font-medium text-red-300 transition-all duration-200 hover:bg-red-500/30 focus-visible:ring-2 focus-visible:ring-red-400 focus-visible:outline-none disabled:cursor-not-allowed disabled:border-bdr disabled:bg-surface-hover disabled:text-muted"
                      data-testid="suggestion-approval-dismiss-confirm"
                    >
                      Confirm dismiss
                    </button>
                    <button
                      type="button"
                      disabled={submitting()}
                      onClick={() => cancel(suggestion.id)}
                      class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-muted transition-all duration-200 hover:bg-surface focus-visible:outline-none"
                      data-testid="suggestion-approval-dismiss-cancel"
                    >
                      Cancel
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

export default SuggestionApprovalCard;
