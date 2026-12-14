/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `VerifyEmailView`: the `/auth/verify-email` page, drawn in the sign-in
 * family's `SignInShell` (AUTH-1/2/3, AUTH-50..52). While the link is checked
 * it says so; the outcome is a message with its icon and a next step that is a
 * button, not a small link. A pure View: the route owns the request.
 */

import type { JSX } from 'solid-js';
import { Match, Switch } from 'solid-js';

import { SignInMessage } from './SignInParts.js';
import { SignInShell } from './SignInShell.js';
import { format, t } from '../../l10n';

export type VerifyEmailViewState = 'idle' | 'submitting' | 'success' | 'error';

export interface VerifyEmailViewProps {
  state: VerifyEmailViewState;
  /** The server's reason when the verification failed. */
  message: string;
  signInHref?: string;
}

/** A bare status line ("HTTP 400") explains nothing: the headline says it instead. */
const BARE_STATUS = /^HTTP \d{3}$/;

export function VerifyEmailView(props: VerifyEmailViewProps): JSX.Element {
  const signInHref = () => props.signInHref ?? '/auth/login';
  return (
    <SignInShell heading={format(t`Verify your email`)} testId="verify-email">
      <Switch>
        <Match when={props.state === 'idle' || props.state === 'submitting'}>
          <p role="status" class="flex items-center gap-2.5 text-sm text-text-secondary">
            <span
              class="h-4 w-4 shrink-0 animate-spin rounded-full border-2 border-brand border-t-transparent"
              aria-hidden="true"
            />
            {format(t`Checking your verification link…`)}
          </p>
        </Match>
        <Match when={props.state === 'success'}>
          <SignInMessage tone="success" role="status" title={format(t`Your email is verified.`)}>
            {format(t`You can now sign in to your account.`)}
          </SignInMessage>
          <a href={signInHref()} class="btn btn-primary h-10 w-full">
            {format(t`Continue to sign in`)}
          </a>
        </Match>
        <Match when={props.state === 'error'}>
          <SignInMessage
            tone="error"
            title={format(t`This verification link is invalid or has expired.`)}
          >
            {props.message && !BARE_STATUS.test(props.message)
              ? props.message
              : format(t`Use the link from your most recent verification email.`)}
          </SignInMessage>
          <a href={signInHref()} class="btn btn-secondary h-10 w-full">
            {format(t`Back to sign in`)}
          </a>
        </Match>
      </Switch>
    </SignInShell>
  );
}
