/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The step-up prompt (SDS6): shown when the daemon refuses a history read
 * with `step-up-required`, because the read budget is spent or the history
 * needs a step-up for every read. The user confirms with one of the methods
 * the daemon lists; on success the caller reads again. Until then secrets
 * stay masked and the content is not shown.
 *
 * `specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking and audit as
 * implemented (SDS6)".
 */

import { For, Show, createSignal, type JSX } from 'solid-js';

import {
  type StepUpMethod,
  type StepUpRequirement,
  type StepUpResult,
  stepUpMethodLabel,
  stepUpWithOsPresence,
  stepUpWithPassphrase,
  stepUpWithPasskey,
} from '../../lib/data-access';

export interface StepUpPromptProps {
  requirement: StepUpRequirement;
  /** Called after a granted step-up; the caller reads again. */
  onGranted: () => void;
  onDismiss: () => void;
}

export function StepUpPrompt(props: StepUpPromptProps): JSX.Element {
  const [passphrase, setPassphrase] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  const has = (method: StepUpMethod) => props.requirement.methods.includes(method);

  async function attempt(run: () => Promise<StepUpResult>) {
    if (busy()) return;
    setBusy(true);
    setError(null);
    try {
      const result = await run();
      if (result.ok) {
        setPassphrase('');
        props.onGranted();
      } else {
        setError(result.reason);
      }
    } catch (failure) {
      setError(String(failure));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-4"
      data-testid="step-up-prompt"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="step-up-title"
        class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-5 shadow-xl"
      >
        <h2 id="step-up-title" class="text-base font-semibold text-primary">
          Confirm it is you to keep reading your history
        </h2>
        <p class="mt-2 text-sm text-secondary" data-testid="step-up-detail">
          {props.requirement.detail}
        </p>
        <p class="mt-2 text-xs text-secondary">
          Secrets in your history stay masked until you confirm, and every read is recorded in the
          audit log.
        </p>

        <Show when={props.requirement.methods.length === 0}>
          <p class="mt-3 text-sm text-primary" data-testid="step-up-no-method">
            No way to confirm is set up yet. Set a history passphrase with{' '}
            <code class="font-mono">ah chat-history passphrase set</code>.
          </p>
        </Show>

        <Show when={has('history-passphrase')}>
          <form
            class="mt-4 space-y-2"
            onSubmit={event => {
              event.preventDefault();
              const value = passphrase();
              void attempt(() => stepUpWithPassphrase(value));
            }}
          >
            <label class="block text-xs font-medium text-secondary" for="step-up-passphrase">
              {stepUpMethodLabel('history-passphrase')}
            </label>
            <input
              id="step-up-passphrase"
              type="password"
              autocomplete="current-password"
              class="w-full rounded border border-bdr bg-surface-page px-2 py-1.5 text-sm"
              data-testid="step-up-passphrase-input"
              value={passphrase()}
              onInput={event => setPassphrase(event.currentTarget.value)}
              disabled={busy()}
            />
            <button
              type="submit"
              class="rounded bg-brand px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
              data-testid="step-up-submit"
              disabled={busy() || passphrase().length === 0}
            >
              Confirm
            </button>
          </form>
        </Show>

        <div class="mt-3 flex flex-col gap-2">
          <For each={(['os-user-presence', 'passkey'] as const).filter(has)}>
            {method => (
              <button
                type="button"
                class="rounded border border-bdr px-3 py-1.5 text-left text-sm text-primary disabled:opacity-50"
                data-testid={`step-up-${method}`}
                disabled={busy()}
                onClick={() =>
                  void attempt(() =>
                    method === 'passkey' ? stepUpWithPasskey() : stepUpWithOsPresence(),
                  )
                }
              >
                {stepUpMethodLabel(method)}
              </button>
            )}
          </For>
        </div>

        <Show when={error()}>
          <p role="alert" class="mt-3 text-sm text-red-600" data-testid="step-up-error">
            {error()}
          </p>
        </Show>

        <div class="mt-4 flex items-center justify-between text-xs">
          <a
            href="/audit/data-sources"
            class="text-brand underline"
            data-testid="step-up-audit-link"
          >
            Review recent reads
          </a>
          <button
            type="button"
            class="text-secondary underline"
            data-testid="step-up-dismiss"
            onClick={() => props.onDismiss()}
          >
            Not now
          </button>
        </div>
      </div>
    </div>
  );
}
