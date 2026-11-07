/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Passkey (WebAuthn) sign-in and enrolment of the OSS single-user hub
 * (`specs/Self-Hosted-Fleet.md` §3.9, step 2b), drawn by the shared
 * `PasskeySignInView` on `SignInShell` (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The
 * ceremony lives in `~/lib/passkey-sign-in`; this route owns the page's state.
 *
 * Sign-in needs no session, and offers "Keep me signed in" (unchecked on every
 * visit, sent only when checked, WSIGN-AREQ4). Enrolment needs a WebUI session,
 * so a browser that has not signed in gets the hub's refusal, and the page says
 * to sign in first. A passkey is offered only on an `https` origin or on
 * localhost, because a browser runs WebAuthn only in a secure context.
 */

import { createSignal, onMount } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { PasskeySignInView } from '@agent-harbor/webui-shared/components/sign-in/index';
import type { SignInNotice } from '@agent-harbor/webui-shared/components/sign-in/index';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import { createThrottleWait } from '~/lib/countdown';
import {
  enrolPasskey,
  fetchSignInMethods,
  passkeyContextAllows,
  passkeyMessage,
  signInWithPasskey,
} from '~/lib/passkey-sign-in';
import type { SignInMethods } from '~/lib/passkey-sign-in';

const UNREACHABLE_MESSAGE = 'The hub could not be reached. Try again.';

function PasskeyForm() {
  const [searchParams] = useSearchParams();
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const [message, setMessage] = createSignal<SignInNotice | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [nickname, setNickname] = createSignal('');
  const [keepSignedIn, setKeepSignedIn] = createSignal(false);
  const secure = () => passkeyContextAllows(new URL(window.location.href), window.isSecureContext);
  const wait = createThrottleWait(() => setMessage(null));

  onMount(() => {
    fetchSignInMethods()
      .then(setMethods)
      .catch(() => setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE }));
  });

  const onSignIn = async () => {
    if (busy() || wait.seconds() > 0) {
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await signInWithPasskey(undefined, keepSignedIn());
      if (outcome.kind === 'signed-in') {
        // `next` is honoured only for a path on this document.
        const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
        window.location.replace(resolvePostLoginTarget('/', next));
        return;
      }
      if (outcome.kind === 'throttled') {
        wait.start(outcome.retryAfterSeconds);
      }
      setMessage({
        tone: outcome.kind === 'cancelled' ? 'info' : 'error',
        text: passkeyMessage(outcome),
      });
    } catch {
      setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE });
    } finally {
      setBusy(false);
    }
  };

  const onEnrol = async () => {
    if (busy()) {
      return;
    }
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await enrolPasskey(nickname().trim() || 'passkey');
      if (outcome.kind === 'enrolled') {
        setNickname('');
        setMessage({
          tone: 'success',
          text: 'The passkey is added. You can now sign in with it.',
        });
      } else if (outcome.kind === 'failed' && outcome.status === 401) {
        setMessage({
          tone: 'error',
          text: 'Sign in with your password first, then add a passkey.',
        });
      } else if (outcome.kind === 'failed' && outcome.status === 404) {
        setMessage({ tone: 'error', text: 'Passkeys are not set up on this hub.' });
      } else if (outcome.kind === 'refused') {
        setMessage({ tone: 'error', text: outcome.message });
      } else if (outcome.kind === 'cancelled') {
        setMessage({ tone: 'info', text: 'The passkey prompt was closed. Nothing was added.' });
      } else {
        setMessage({ tone: 'error', text: 'Adding the passkey failed. Try again.' });
      }
    } catch {
      setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE });
    } finally {
      setBusy(false);
    }
  };

  // While a throttle wait runs, its message follows the countdown.
  const shownMessage = (): SignInNotice | null => wait.notice() ?? message();

  return (
    <PasskeySignInView
      secure={secure()}
      methodsKnown={methods() !== null}
      passkeyOffered={methods()?.passkey === true}
      enrolOffered={methods()?.enrol === true}
      bothFactors={methods()?.mode === 'password+passkey'}
      passwordOffered={methods()?.password === true}
      keepSignedIn={keepSignedIn()}
      onKeepSignedInChange={setKeepSignedIn}
      busy={busy()}
      waitSeconds={wait.seconds()}
      message={shownMessage()}
      nickname={nickname()}
      onNicknameInput={setNickname}
      onSignIn={() => void onSignIn()}
      onEnrol={() => void onEnrol()}
      passwordHref="/auth/password"
    />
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
