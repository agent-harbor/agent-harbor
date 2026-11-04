/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password sign-in of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
 * §3.9, step 2a). The form and the request live in `~/lib/password-sign-in`.
 *
 * The password is cleared from the form at submit, so it is not left in the
 * page while the request is in flight, and it is never stored.
 *
 * When the hub requires both factors (`webui.sign-in = "password+passkey"`), the
 * password step returns a sign-in ticket held only in this page's memory, and
 * the passkey prompt follows on the same page. When the hub offers a passkey
 * alone, the form is replaced by a link to `/auth/passkey`
 * (`specs/WebUI-PRD.md`, `specs/Self-Hosted-Fleet.md` §3.9).
 */

import { createSignal, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useSearchParams } from '@solidjs/router';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import {
  isInsecureRemoteOrigin,
  passwordSignInMessage,
  submitPassword,
} from '~/lib/password-sign-in';
import { fetchSignInMethods, passkeyMessage, signInWithPasskey } from '~/lib/passkey-sign-in';
import type { SignInMethods } from '~/lib/passkey-sign-in';

function PasswordSignInForm() {
  const [searchParams] = useSearchParams();
  const [password, setPassword] = createSignal('');
  const [message, setMessage] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const insecure = () => isInsecureRemoteOrigin(new URL(window.location.href));
  // Until the hub has answered, the form is shown; a hub that offers no password
  // (`passkey` mode) replaces it with the link to the passkey page.
  const passwordOffered = () => methods()?.password !== false;

  onMount(() => {
    fetchSignInMethods()
      .then(setMethods)
      .catch(() => setMethods(null));
  });

  const signedIn = () => {
    // `next` is honoured only for a path on this document (see
    // `resolvePostLoginTarget`), so it cannot send the viewer elsewhere.
    const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
    window.location.replace(resolvePostLoginTarget('/', next));
  };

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
        signedIn();
        return;
      }
      if (outcome.kind === 'ticket') {
        // Both factors are required: the passkey prompt completes the sign-in.
        const passkey = await signInWithPasskey(outcome.ticket);
        if (passkey.kind === 'signed-in') {
          signedIn();
          return;
        }
        setMessage(passkeyMessage(passkey));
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
      <Show
        when={passwordOffered()}
        fallback={
          <p class="text-sm">
            This hub signs in with a passkey.{' '}
            <A href="/auth/passkey" class="underline">
              Sign in with a passkey
            </A>
            .
          </p>
        }
      >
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
      </Show>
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
