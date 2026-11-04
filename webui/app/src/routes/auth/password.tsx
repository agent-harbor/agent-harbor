/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password sign-in of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
 * §3.9, step 2a). The form and the request live in `~/lib/password-sign-in`.
 *
 * The password is cleared from the form at submit, so it is not left in the
 * page while the request is in flight, and it is never stored. Passkeys are not
 * offered here (step 2b, `specs/WebUI-PRD.md`).
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import {
  isInsecureRemoteOrigin,
  passwordSignInMessage,
  submitPassword,
} from '~/lib/password-sign-in';

function PasswordSignInForm() {
  const [searchParams] = useSearchParams();
  const [password, setPassword] = createSignal('');
  const [message, setMessage] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const insecure = () => isInsecureRemoteOrigin(new URL(window.location.href));

  const onSubmit = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy()) {
      return;
    }
    const value = password();
    setPassword('');
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await submitPassword(value);
      if (outcome.kind === 'signed-in') {
        // `next` is honoured only for a path on this document (see
        // `resolvePostLoginTarget`), so it cannot send the viewer elsewhere.
        const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
        window.location.replace(resolvePostLoginTarget('/', next));
        return;
      }
      setMessage(passwordSignInMessage(outcome));
    } catch {
      setMessage('The hub could not be reached. Try again.');
    } finally {
      setBusy(false);
    }
  };

  return (
    <main class="mx-auto flex max-w-sm flex-col gap-4 p-6">
      <h1 class="text-xl font-semibold">Sign in to the Agent Harbor hub</h1>
      <Show when={insecure()}>
        <p role="alert" class="text-sm">
          This page is not encrypted. The password would cross the network unprotected. Open the hub
          over HTTPS, or on this computer at localhost.
        </p>
      </Show>
      <form class="flex flex-col gap-3" onSubmit={onSubmit}>
        <label class="flex flex-col gap-1 text-sm" for="webui-password">
          Password
          <input
            id="webui-password"
            name="password"
            type="password"
            autocomplete="current-password"
            required
            disabled={busy()}
            value={password()}
            onInput={event => setPassword(event.currentTarget.value)}
            class="rounded border px-2 py-1"
          />
        </label>
        <button type="submit" disabled={busy()} class="rounded border px-3 py-1">
          Sign in
        </button>
      </form>
      <Show when={message()}>
        {text => (
          <p role="alert" class="text-sm">
            {text()}
          </p>
        )}
      </Show>
    </main>
  );
}

export default function PasswordSignInRoute() {
  return (
    <>
      <Title>Sign In - Agent Harbor</Title>
      <PasswordSignInForm />
    </>
  );
}
