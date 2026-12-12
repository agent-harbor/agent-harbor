/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SuggestComposer — WebUI moderated-driving **suggest-mode** composer
 * (Session-Sharing M9, `Session-Sharing.md` §"Moderated Driving
 * (Suggest-and-Approve)").
 *
 * The counterpart to the M8 co-driver InstructionsCard for a `suggest`-mode
 * grantee: instead of steering the agent directly, the participant **proposes** a
 * message that is held for an approver (unless the policy auto-approves it). The
 * composer posts to `POST /sessions/{id}/suggestions` via {@link SuggestionVM}.
 *
 * It is a thin renderer over the VM: it delegates the submit to
 * `vm.submitProposal`, surfaces the composer submission state / error, and — when
 * a proposal auto-approves on submit — shows a transient "delivered" confirmation
 * instead of the generic "sent to approver" note.
 */

import { Show, createSignal, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import { SuggestionVM } from '../../viewmodel/suggestion-vm.js';
import { ComposerTextarea } from '../common/ComposerTextarea.js';
import { sendingLabel } from './InstructionsCard.js';

export interface SuggestComposerProps {
  /** The view model backing the composer (posts the proposal). */
  vm: SuggestionVM;
  /**
   * Optional callback fired after a proposal is submitted, so the host can
   * re-sync surfaces (e.g. the approver's pending count). Receives `true` when
   * the proposal auto-approved on submit (delivered immediately).
   */
  onSubmitted?: (autoApproved: boolean) => void;
  /** Optional display-name override sent with the proposal for attribution. */
  displayName?: string;
}

export function SuggestComposer(props: SuggestComposerProps): JSX.Element {
  const [draft, setDraft] = createSignal('');
  // A transient confirmation of the last submit: 'held' (queued for approval)
  // or 'delivered' (auto-approved on submit). Cleared on the next keystroke.
  const [confirmation, setConfirmation] = createSignal<'held' | 'delivered' | null>(null);
  // Mirror the VM's composer state into a signal so the View re-renders.
  const [state, setState] = createSignal(props.vm.composerState);
  const [error, setError] = createSignal(props.vm.composerError);

  const submitting = (): boolean => state() === 'submitting';

  async function submit(): Promise<void> {
    const text = draft().trim();
    if (text.length === 0) return;
    setConfirmation(null);
    setState('submitting');
    const opts = props.displayName ? { displayName: props.displayName } : {};
    const resp = await props.vm.submitProposal(text, opts);
    setState(props.vm.composerState);
    setError(props.vm.composerError);
    if (resp) {
      setDraft('');
      setConfirmation(resp.autoApproved ? 'delivered' : 'held');
      props.onSubmitted?.(resp.autoApproved);
    }
  }

  return (
    <div class="border-t border-bdr bg-surface-overlay p-3" data-testid="suggest-composer">
      <div class="mb-1.5 flex items-center gap-2">
        <span class="text-xs font-bold tracking-wider text-brand uppercase">
          {format(t({ ctx: 'suggest-mode composer heading' })`Suggest`)}
        </span>
        <span class="text-[10px] text-muted">
          {format(t`Your proposal is held for the owner to approve before it reaches the agent.`)}
        </span>
      </div>

      <ComposerTextarea
        value={draft()}
        onInput={e => {
          setDraft(e.currentTarget.value);
          if (confirmation()) setConfirmation(null);
        }}
        onKeyDown={e => {
          if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
            e.preventDefault();
            void submit();
          }
        }}
        placeholder={format(t`Suggest an instruction for the agent…`)}
        class="block w-full rounded border border-bdr bg-transparent p-2 text-[12px] text-primary outline-none placeholder-muted focus:border-brand-primary/40"
        data-testid="suggest-composer-input"
        aria-label={format(t`Suggestion message`)}
      />

      <Show when={error()}>
        <p class="mt-1 text-[11px] text-status-error" data-testid="suggest-composer-error">
          {error()}
        </p>
      </Show>

      <Show when={confirmation() === 'held'}>
        <p class="mt-1 text-[11px] text-brand" data-testid="suggest-composer-held">
          {format(t`Suggestion sent — awaiting approval.`)}
        </p>
      </Show>
      <Show when={confirmation() === 'delivered'}>
        <p class="mt-1 text-[11px] text-status-success" data-testid="suggest-composer-delivered">
          {format(t`✓ Suggestion approved and delivered to the agent.`)}
        </p>
      </Show>

      <div class="mt-1.5 flex items-center justify-end">
        <button
          type="button"
          onClick={() => void submit()}
          disabled={draft().trim().length === 0 || submitting()}
          class="rounded border border-brand-primary/25 bg-brand-primary/5 px-3 py-1 text-[11px] font-bold text-brand transition-colors hover:bg-brand-primary/10 disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="suggest-composer-submit"
        >
          {submitting() ? sendingLabel() : format(t({ ctx: 'verb' })`Suggest`)}
        </button>
      </div>
    </div>
  );
}

export default SuggestComposer;
