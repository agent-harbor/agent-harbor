/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Passkey (WebAuthn) sign-in and enrolment of the OSS single-user hub
 * (`specs/Self-Hosted-Fleet.md` §3.9, step 2b). The ceremony lives in
 * `~/lib/passkey-sign-in`; this page offers it.
 *
 * Sign-in needs no session. Enrolment needs a WebUI session, so a browser that
 * has not signed in gets the hub's refusal, and the page says to sign in first.
 * A passkey is offered only on an `https` origin or on localhost, because a
 * browser runs WebAuthn only in a secure context.
 */

import { createSignal, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useSearchParams } from '@solidjs/router';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import {
  enrolPasskey,
  fetchSignInMethods,
  passkeyContextAllows,
  passkeyMessage,
  signInWithPasskey,
} from '~/lib/passkey-sign-in';
import type { SignInMethods } from '~/lib/passkey-sign-in';

function PasskeyForm() {
  const [searchParams] = useSearchParams();
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const [message, setMessage] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [nickname, setNickname] = createSignal('');
  const secure = () => passkeyContextAllows(new URL(window.location.href), window.isSecureContext);

  onMount(() => {
    fetchSignInMethods()
      .then(setMethods)
      .catch(() => setMessage('The hub could not be reached. Try again.'));
  });

  const onSignIn = async () => {
    if (busy()) {
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await signInWithPasskey();
      if (outcome.kind === 'signed-in') {
        // `next` is honoured only for a path on this document.
        const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
        window.location.replace(resolvePostLoginTarget('/', next));
        return;
      }
      setMessage(passkeyMessage(outcome));
    } catch {
      setMessage('The hub could not be reached. Try again.');
    } finally {
      setBusy(false);
    }
  };

  const onEnrol = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy()) {
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await enrolPasskey(nickname().trim() || 'passkey');
      if (outcome.kind === 'enrolled') {
        setNickname('');
        setMessage('The passkey is added. You can now sign in with it.');
      } else if (outcome.kind === 'failed' && outcome.status === 401) {
        setMessage('Sign in with your password first, then add a passkey.');
      } else if (outcome.kind === 'failed' && outcome.status === 404) {
        setMessage('Passkeys are not set up on this hub.');
      } else if (outcome.kind === 'refused') {
        setMessage(outcome.message);
      } else if (outcome.kind === 'cancelled') {
        setMessage('The passkey prompt was closed. Nothing was added.');
      } else {
        setMessage('Adding the passkey failed. Try again.');
      }
    } catch {
      setMessage('The hub could not be reached. Try again.');
    } finally {
      setBusy(false);
    }
  };

  return (
    <main class="mx-auto flex max-w-sm flex-col gap-4 p-6">
      <h1 class="text-xl font-semibold">Sign in with a passkey</h1>
      <Show when={!secure()}>
        <p role="alert" class="text-sm">
          A passkey needs this page to be opened over HTTPS, or on this computer at localhost. Open
          the hub over HTTPS to use a passkey.
        </p>
      </Show>
      <Show when={methods() && !methods()?.passkey && !methods()?.enrol}>
        <p class="text-sm">Passkey sign-in is not set up on this hub.</p>
      </Show>
      <Show when={methods()?.mode === 'password+passkey'}>
        <p class="text-sm">
          This hub requires your password and a passkey.{' '}
          <A href="/auth/password" class="underline">
            Sign in with your password
          </A>
          , then confirm with your passkey.
        </p>
      </Show>
      <Show when={secure() && methods()?.passkey && methods()?.mode !== 'password+passkey'}>
        <button type="button" disabled={busy()} onClick={onSignIn} class="rounded border px-3 py-1">
          Sign in with a passkey
        </button>
      </Show>
      <Show when={secure() && methods()?.enrol}>
        <form class="flex flex-col gap-3 border-t pt-4" onSubmit={onEnrol}>
          <h2 class="text-base font-semibold">Add a passkey to this hub</h2>
          <p class="text-sm">
            Sign in with your password first. Then add the passkey for this device.
          </p>
          <label class="flex flex-col gap-1 text-sm" for="passkey-nickname">
            Name for this passkey
            <input
              id="passkey-nickname"
              name="nickname"
              type="text"
              maxLength={64}
              disabled={busy()}
              value={nickname()}
              onInput={event => setNickname(event.currentTarget.value)}
              class="rounded border px-2 py-1"
            />
          </label>
          <button type="submit" disabled={busy()} class="rounded border px-3 py-1">
            Add a passkey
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

export default function PasskeySignInRoute() {
  return (
    <>
      <Title>Passkey Sign In - Agent Harbor</Title>
      <PasskeyForm />
    </>
  );
}
