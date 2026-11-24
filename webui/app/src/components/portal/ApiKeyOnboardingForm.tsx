/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ApiKeyOnboardingForm (specs/Account-Onboarding.md OB6).
 *
 * The Add-account step for a provider whose preferred onboarding method is
 * `api_key` (Kimi, Z.ai GLM, MiniMax): one input per field the method
 * declares, a "where to get your key" link, and the server's verdict inline.
 * The server checks the key with the provider and stores it only if
 * accepted (`POST /api/v1/accounts`).
 *
 * Never-render-secret: the inputs are uncontrolled. Their values are read
 * into a plain object on input and sent once; nothing binds a value back
 * into the DOM. After every submit, accepted or refused, the form is reset,
 * so a key does not linger in the page.
 */

import { createSignal, For, Show } from 'solid-js';
import type { CreateAccountRequest, CreateAccountResponse } from '@agent-harbor/rest-client';

import {
  createAccountRequest,
  describeCreated,
  missingFields,
  type OnboardingFormModel,
} from '../../viewmodel/onboarding-vm';

export interface ApiKeyOnboardingFormProps {
  /** The canonical provider key. */
  provider: string;
  /** The provider's display name. */
  displayName: string;
  /** The key form the descriptor declares. */
  form: Extract<OnboardingFormModel, { kind: 'api_key' }>;
  /** Submit the request (the route calls `apiClient.createAccount`). */
  onSubmit: (request: CreateAccountRequest) => Promise<CreateAccountResponse>;
  /** Close the step. */
  onCancel: () => void;
}

const INPUT_CLASS =
  'w-full rounded-md border border-white/15 bg-white/5 px-3 py-1.5 text-sm text-heading ' +
  'focus:border-blue-500/60 focus:outline-none';

export function ApiKeyOnboardingForm(props: ApiKeyOnboardingFormProps) {
  let formRef: HTMLFormElement | undefined;
  // Not reactive on purpose: nothing renders these values.
  let values: Record<string, string> = {};
  let label = '';
  const [busy, setBusy] = createSignal(false);
  const [done, setDone] = createSignal<string | null>(null);
  const [failure, setFailure] = createSignal<string | null>(null);

  const forget = () => {
    values = {};
    formRef?.reset();
  };

  const submit = async (event: Event) => {
    event.preventDefault();
    setDone(null);
    setFailure(null);
    const missing = missingFields(props.form, values);
    if (missing.length > 0) {
      setFailure(`Fill in: ${missing.join(', ')}.`);
      return;
    }
    setBusy(true);
    try {
      const request = createAccountRequest(props.provider, props.form, values, label);
      const response = await props.onSubmit(request);
      setDone(describeCreated(response));
    } catch (error) {
      // The server's refusal names the field or dashboard, never the key.
      setFailure(error instanceof Error ? error.message : String(error));
    } finally {
      forget();
      label = '';
      setBusy(false);
    }
  };

  return (
    <form
      ref={formRef}
      class="space-y-3 rounded-lg border border-white/10 bg-white/5 p-4"
      data-testid="add-account-key-form"
      autocomplete="off"
      onSubmit={submit}
    >
      <div>
        <p class="text-base font-semibold text-heading">
          Add your {props.displayName} {props.form.title}
        </p>
        <p class="mt-1 text-xs text-secondary">
          Agent Harbor checks the key with {props.displayName} and stores it only if it is accepted.
          It is never shown again.
        </p>
        <Show when={props.form.helpUrl}>
          {href => (
            <a
              class="mt-1 inline-block text-xs text-blue-300 underline"
              href={href()}
              target="_blank"
              rel="noopener noreferrer"
              data-testid="add-account-key-help"
            >
              Where do I get my key?
            </a>
          )}
        </Show>
      </div>

      <For each={props.form.fields}>
        {field => (
          <label class="block space-y-1">
            <span class="text-xs font-medium text-heading">
              {field.label}
              <Show when={field.required}>
                <span class="text-secondary"> (required)</span>
              </Show>
            </span>
            <input
              class={INPUT_CLASS}
              type={field.inputType}
              name={field.name}
              autocomplete={field.inputType === 'password' ? 'new-password' : 'off'}
              spellcheck={false}
              data-testid={`add-account-field-${field.name}`}
              onInput={event => {
                values[field.name] = event.currentTarget.value;
              }}
            />
          </label>
        )}
      </For>

      <label class="block space-y-1">
        <span class="text-xs font-medium text-heading">
          Account label <span class="text-secondary">(optional; defaults to the provider)</span>
        </span>
        <input
          class={INPUT_CLASS}
          type="text"
          name="label"
          autocomplete="off"
          data-testid="add-account-label"
          onInput={event => {
            label = event.currentTarget.value;
          }}
        />
      </label>

      <Show when={failure()}>
        <p
          role="alert"
          class="rounded-md border border-status-error/40 bg-status-error/10 px-3 py-2 text-xs text-primary"
          data-testid="add-account-key-error"
        >
          {failure()}
        </p>
      </Show>
      <Show when={done()}>
        <p
          role="status"
          class="rounded-md border border-status-success/40 bg-status-success/10 px-3 py-2 text-xs text-primary"
          data-testid="add-account-key-done"
        >
          {done()}
        </p>
      </Show>

      <div class="flex gap-2">
        <button
          type="submit"
          class="rounded-md bg-blue-600 px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
          disabled={busy()}
          data-testid="add-account-key-submit"
        >
          {busy() ? 'Checking…' : 'Check and add'}
        </button>
        <button
          type="button"
          class="rounded-md border border-white/15 px-3 py-1.5 text-sm text-secondary"
          onClick={() => {
            forget();
            props.onCancel();
          }}
        >
          {done() ? 'Close' : 'Cancel'}
        </button>
      </div>
    </form>
  );
}
