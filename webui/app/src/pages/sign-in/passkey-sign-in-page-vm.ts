/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The passkey sign-in page's ViewModel (`/auth/passkey`, WSIGN-AREQ2,
 * WTA-AREQ4): the hub's methods, signing in with a passkey (throttling counts
 * down), enrolling one, and the page's message.
 */

import { createSignal, onMount } from 'solid-js';
import type { SignInNotice } from '@agent-harbor/webui-shared/components/sign-in/index';

import { createThrottleWait } from '../../lib/countdown';
import {
  passkeyContextAllows,
  passkeyMessage,
  type SignInMethods,
} from '../../lib/passkey-sign-in';
import { UNREACHABLE_MESSAGE, type SignInPageServices } from './services';

export function createPasskeySignInPageVM(
  services: SignInPageServices,
  options: { onSignedIn: () => void },
) {
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const [message, setMessage] = createSignal<SignInNotice | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [nickname, setNickname] = createSignal('');
  const [keepSignedIn, setKeepSignedIn] = createSignal(false);
  const wait = createThrottleWait(() => setMessage(null));

  onMount(() => {
    services
      .methods()
      .then(setMethods)
      .catch(() => setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE }));
  });

  const signIn = async () => {
    if (busy() || wait.seconds() > 0) return;
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await services.signInWithPasskey(undefined, keepSignedIn());
      if (outcome.kind === 'signed-in') {
        options.onSignedIn();
        return;
      }
      if (outcome.kind === 'throttled') wait.start(outcome.retryAfterSeconds);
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

  const enrol = async () => {
    if (busy()) return;
    setBusy(true);
    setMessage(null);
    try {
      const outcome = await services.enrolPasskey(nickname().trim() || 'passkey');
      if (outcome.kind === 'enrolled') {
        setNickname('');
        setMessage({ tone: 'success', text: 'The passkey is added. You can now sign in with it.' });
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

  return {
    secure: () =>
      passkeyContextAllows(services.location.url(), services.location.isSecureContext()),
    methods,
    keepSignedIn,
    setKeepSignedIn,
    busy,
    waitSeconds: () => wait.seconds(),
    // While a throttle wait runs, its message follows the countdown.
    message: (): SignInNotice | null => wait.notice() ?? message(),
    nickname,
    setNickname,
    signIn,
    enrol,
  };
}

export type PasskeySignInPageVM = ReturnType<typeof createPasskeySignInPageVM>;
