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
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';

import {
  type StepUpMethod,
  type StepUpRequirement,
  type StepUpResult,
  stepUpMethodLabel,
  stepUpWithOsPresence,
  stepUpWithPassphrase,
  stepUpWithPasskey,
} from '../../lib/data-access';

/** The command that sets a history passphrase (a command: never localized). */
const SET_PASSPHRASE_COMMAND = 'ah chat-history passphrase set';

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
    <Modal
      title={format(t`Confirm it is you to keep reading your history`)}
      onClose={() => props.onDismiss()}
      dismissible={!busy()}
      size="sm"
      backdropTestId="step-up-prompt"
      footerStart={
        <a href="/audit/data-sources" class="text-brand underline" data-testid="step-up-audit-link">
          {format(t`Review recent reads`)}
        </a>
      }
      footer={
        <button
          type="button"
          class="btn btn-secondary"
          data-testid="step-up-dismiss"
          onClick={() => props.onDismiss()}
        >
          {format(t`Not now`)}
        </button>
      }
    >
      <p class="text-sm text-secondary" data-testid="step-up-detail" dir="auto">
        {props.requirement.detail}
      </p>
      <p class="mt-2 text-xs text-secondary">
        {format(
          t`Secrets in your history stay masked until you confirm, and every read is recorded in the audit log.`,
        )}
      </p>

      <Show when={props.requirement.methods.length === 0}>
        <p class="mt-3 text-sm text-primary" data-testid="step-up-no-method">
          {format(t`No way to confirm is set up yet. Set a history passphrase with this command:`)}{' '}
          <code class="font-mono" dir="ltr">
            {SET_PASSPHRASE_COMMAND}
          </code>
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
          <div class="flex gap-2">
            <input
              id="step-up-passphrase"
              type="password"
              autocomplete="current-password"
              class="min-w-0 flex-1 rounded-md border border-bdr-interactive bg-surface-input px-3 py-1.5 text-sm text-primary focus:border-brand-primary focus:outline-none focus-ring"
              data-testid="step-up-passphrase-input"
              value={passphrase()}
              onInput={event => setPassphrase(event.currentTarget.value)}
              disabled={busy()}
            />
            <button
              type="submit"
              class="btn btn-primary"
              data-testid="step-up-submit"
              disabled={busy() || passphrase().length === 0}
            >
              {format(t({ ctx: 'verb' })`Confirm`)}
            </button>
          </div>
        </form>
      </Show>

      <div class="mt-3 flex flex-col gap-2">
        <For each={(['os-user-presence', 'passkey'] as const).filter(has)}>
          {method => (
            <button
              type="button"
              class="btn btn-secondary justify-start"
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
        <p
          role="alert"
          class="mt-3 text-sm text-status-error"
          data-testid="step-up-error"
          dir="auto"
        >
          {error()}
        </p>
      </Show>
    </Modal>
  );
}
