/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SuggestComposer — the moderated-driving *suggest* composer (Session-Sharing
 * M9). A suggest-mode grantee composes a proposal here; on submit the host wires
 * it to `POST /sessions/{id}/suggestions` (via the rest-client's
 * `submitSuggestion`). The proposal is NOT delivered to the agent directly — it
 * enters the approval queue (the trust-elevation gate). This composer mirrors the
 * co-driver InstructionsCard shape used in the shared viewer but sends a
 * *suggestion* rather than a direct drive message.
 */

import { createSignal, Show, type JSX } from 'solid-js';

export interface SuggestComposerProps {
  /**
   * Submit a proposal. The host binds this to `apiClient.submitSuggestion`. May
   * be async; while it settles the composer shows a submitting state.
   */
  onSubmit: (text: string) => void | Promise<void>;
  /** Optional placeholder for the textarea. */
  placeholder?: string;
}

export function SuggestComposer(props: SuggestComposerProps): JSX.Element {
  const [draft, setDraft] = createSignal('');
  const [submitting, setSubmitting] = createSignal(false);

  const canSubmit = (): boolean => draft().trim().length > 0 && !submitting();

  async function handleSubmit(): Promise<void> {
    const text = draft().trim();
    if (text.length === 0 || submitting()) return;
    setSubmitting(true);
    try {
      await props.onSubmit(text);
      setDraft('');
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div class="border-t border-bdr bg-surface-overlay p-3" data-testid="suggest-composer">
      <div class="mb-1.5 text-[11px] font-semibold tracking-wider text-cyan-400 uppercase">
        Suggest to the agent
      </div>
      <textarea
        value={draft()}
        disabled={submitting()}
        onInput={e => setDraft(e.currentTarget.value)}
        onKeyDown={e => {
          if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
            e.preventDefault();
            void handleSubmit();
          }
        }}
        placeholder={props.placeholder ?? 'Propose an instruction for the agent…'}
        rows={2}
        class="w-full resize-none rounded border border-bdr bg-transparent p-2 text-[12px] text-primary outline-none placeholder-muted focus:border-cyan-500/40"
        data-testid="suggest-composer-input"
        aria-label="Suggestion to the agent"
      />
      <div class="mt-1.5 flex items-center justify-between">
        <span class="text-[10px] text-muted">
          Your proposal is queued for the owner to <span class="font-mono">approve</span> before the
          agent sees it
        </span>
        <button
          type="button"
          onClick={() => void handleSubmit()}
          disabled={!canSubmit()}
          class="rounded border border-cyan-900/50 bg-cyan-900/10 px-3 py-1 text-[11px] font-bold text-cyan-400 transition-colors hover:bg-cyan-900/20 disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="suggest-composer-submit"
        >
          <Show when={submitting()} fallback="Suggest">
            Sending…
          </Show>
        </button>
      </div>
    </div>
  );
}

export default SuggestComposer;
