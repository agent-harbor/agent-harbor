/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The password sign-in page's ViewModel (`/auth/password`, WSIGN-AREQ2,
 * WTA-AREQ4): the password (cleared on submit), "Keep me signed in", the
 * passkey second factor when the hub wants both, a hub with no password set
 * (its own command), throttling that counts down, and the page's message.
 */

import { createSignal, onMount } from 'solid-js';
import type { SignInNotice } from '@agent-harbor/webui-shared/components/sign-in/index';
import { verbatim } from '@agent-harbor/webui-shared/l10n';

import { createThrottleWait } from '../../lib/countdown';
import { passkeyMessage, type SignInMethods } from '../../lib/passkey-sign-in';
import { isInsecureRemoteOrigin, passwordSignInMessage } from '../../lib/password-sign-in';
import {
  UNREACHABLE_MESSAGE,
  formatNotice,
  type SignInNoticeMsg,
  type SignInPageServices,
} from './services';

export function createPasswordSignInPageVM(
  services: SignInPageServices,
  options: { onSignedIn: () => void },
) {
  const [password, setPassword] = createSignal('');
  const [keepSignedIn, setKeepSignedIn] = createSignal(false);
  const [message, setMessage] = createSignal<SignInNoticeMsg | null>(null);
  const [notSet, setNotSet] = createSignal<{ command: string; user: string } | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [passkeyPending, setPasskeyPending] = createSignal(false);
  const [methods, setMethods] = createSignal<SignInMethods | null>(null);
  const wait = createThrottleWait(() => setMessage(null));

  onMount(() => {
    services
      .methods()
      .then(setMethods)
      .catch(() => setMethods(null));
  });

  const submit = async () => {
    if (busy() || wait.seconds() > 0) return;
    const value = password();
    setPassword('');
    setBusy(true);
    setMessage(null);
    setNotSet(null);
    try {
      const outcome = await services.submitPassword(value, keepSignedIn());
      if (outcome.kind === 'signed-in') {
        options.onSignedIn();
        return;
      }
      if (outcome.kind === 'ticket') {
        // Both factors are required: the passkey prompt completes the sign-in.
        setPasskeyPending(true);
        const passkey = await services
          .signInWithPasskey(outcome.ticket, keepSignedIn())
          .finally(() => setPasskeyPending(false));
        if (passkey.kind === 'signed-in') {
          options.onSignedIn();
          return;
        }
        if (passkey.kind === 'throttled') wait.start(passkey.retryAfterSeconds);
        setMessage({ tone: 'error', text: verbatim(passkeyMessage(passkey)) });
        return;
      }
      if (outcome.kind === 'not-set') {
        setNotSet({ command: outcome.command, user: outcome.user });
        return;
      }
      if (outcome.kind === 'throttled') wait.start(outcome.retryAfterSeconds);
      setMessage({
        tone: 'error',
        text: verbatim(passwordSignInMessage(outcome)),
        field: outcome.kind === 'refused',
      });
    } catch {
      setMessage({ tone: 'error', text: UNREACHABLE_MESSAGE });
    } finally {
      setBusy(false);
    }
  };

  return {
    password,
    setPassword,
    keepSignedIn,
    setKeepSignedIn,
    busy,
    passkeyPending,
    waitSeconds: () => wait.seconds(),
    // While a throttle wait runs, its message follows the countdown.
    message: (): SignInNotice | null => wait.notice() ?? formatNotice(message()),
    notSet,
    insecureOrigin: () => isInsecureRemoteOrigin(services.location.url()),
    // Until the hub has answered, the form is shown; a hub that offers no
    // password (`passkey` mode) replaces it with the link to the passkey page.
    passwordOffered: () => methods()?.password !== false,
    // The passkey is an alternative only when it signs in alone: in
    // `password+passkey` mode it is the second factor, not another way in.
    passkeyAlternative: () => methods()?.passkey === true && methods()?.mode !== 'password+passkey',
    submit,
  };
}

export type PasswordSignInPageVM = ReturnType<typeof createPasswordSignInPageVM>;
