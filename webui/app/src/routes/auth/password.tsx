/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password sign-in of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
 * §3.9, step 2a), drawn by the shared `PasswordSignInView` on `SignInShell`
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The request lives in
 * `~/lib/password-sign-in`; this route owns the page's state.
 *
 * The password is cleared from the form at submit, so it is not left in the
 * page while the request is in flight, and it is never stored. "Keep me signed
 * in" starts unchecked on every visit and is sent only when checked
 * (WSIGN-AREQ4); the page stores nothing about it.
 *
 * When the hub requires both factors (`webui.sign-in = "password+passkey"`), the
 * password step returns a sign-in ticket held only in this page's memory, and
 * the passkey prompt follows on the same page; the hub carries the "keep me
 * signed in" choice with the ticket. When the hub offers a passkey alone, the
 * form is replaced by a link to `/auth/passkey`.
 *
 * A throttled attempt counts its wait down once a second, with the button
 * disabled, and the message clears at zero. That countdown is the page's only
 * timer, and it stops at zero.
 */

import { createSignal, onMount } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { PasswordSignInView } from '@agent-harbor/webui-shared/components/sign-in/index';
import type { SignInNotice } from '@agent-harbor/webui-shared/components/sign-in/index';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import { createThrottleWait } from '~/lib/countdown';
import {
  isInsecureRemoteOrigin,
  passwordSignInMessage,
  submitPassword,
} from '~/lib/password-sign-in';
import { fetchSignInMethods, passkeyMessage, signInWithPasskey } from '~/lib/passkey-sign-in';
import type { SignInMethods } from '~/lib/passkey-sign-in';

/** The line for a hub that could not be reached. */
const UNREACHABLE_MESSAGE = 'The hub could not be reached. Try again.';

function PasswordSignInForm() {
  const [searchParams] = useSearchParams();
  const [password, setPassword] = createSignal('');
  const [keepSignedIn, setKeepSignedIn] = createSignal(false);
  const [message, setMessage] = createSignal<SignInNotice | null>(null);
  const [notSet, setNotSet] = createSignal<{ command: string; user: string } | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [passkeyPending, setPasskeyPending] = createSignal(false);
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const insecure = () => isInsecureRemoteOrigin(new URL(window.location.href));
  // Until the hub has answered, the form is shown; a hub that offers no password
  // (`passkey` mode) replaces it with the link to the passkey page.
  const passwordOffered = () => methods()?.password !== false;
  // The passkey is an alternative only when it signs in alone: in
  // `password+passkey` mode it is the second factor, not another way in.
  const passkeyAlternative = () =>
    methods()?.passkey === true && methods()?.mode !== 'password+passkey';
  const wait = createThrottleWait(() => setMessage(null));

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

  const onSubmit = async () => {
    if (busy() || wait.seconds() > 0) {
      return;
    }
    const value = password();
    setPassword('');
    setBusy(true);
    setMessage(null);
    setNotSet(null);
    try {
      const outcome = await submitPassword(value, keepSignedIn());
      if (outcome.kind === 'signed-in') {
        signedIn();
        return;
      }
      if (outcome.kind === 'ticket') {
        // Both factors are required: the passkey prompt completes the sign-in.
        setPasskeyPending(true);
        const passkey = await signInWithPasskey(outcome.ticket, keepSignedIn()).finally(() =>
          setPasskeyPending(false),
        );
        if (passkey.kind === 'signed-in') {
          signedIn();
          return;
        }
        if (passkey.kind === 'throttled') {
          wait.start(passkey.retryAfterSeconds);
        }
        setMessage({ tone: 'error', text: passkeyMessage(passkey) });
        return;
      }
      if (outcome.kind === 'not-set') {
        setNotSet({ command: outcome.command, user: outcome.user });
        return;
      }
      if (outcome.kind === 'throttled') {
        wait.start(outcome.retryAfterSeconds);
      }
      setMessage({
        tone: 'error',
        text: passwordSignInMessage(outcome),
        field: outcome.kind === 'refused',
      });
    } catch {
      setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE });
    } finally {
      setBusy(false);
    }
  };

  // While a throttle wait runs, its message follows the countdown.
  const shownMessage = (): SignInNotice | null => wait.notice() ?? message();

  return (
    <PasswordSignInView
      password={password()}
      onPasswordInput={setPassword}
      keepSignedIn={keepSignedIn()}
      onKeepSignedInChange={setKeepSignedIn}
      busy={busy()}
      passkeyPending={passkeyPending()}
      waitSeconds={wait.seconds()}
      message={shownMessage()}
      notSet={notSet()}
      insecureOrigin={insecure()}
      passwordOffered={passwordOffered()}
      passkeyHref="/auth/passkey"
      passkeyAlternative={passkeyAlternative()}
      onSubmit={() => void onSubmit()}
    />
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
