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
    <SignInShell heading="Verify your email" testId="verify-email">
      <Switch>
        <Match when={props.state === 'idle' || props.state === 'submitting'}>
          <p role="status" class="flex items-center gap-2.5 text-sm text-text-secondary">
            <span
              class="h-4 w-4 shrink-0 animate-spin rounded-full border-2 border-brand border-t-transparent"
              aria-hidden="true"
            />
            Checking your verification link…
          </p>
        </Match>
        <Match when={props.state === 'success'}>
          <SignInMessage tone="success" role="status">
            <p class="font-medium text-text-heading">Your email is verified.</p>
            <p class="mt-0.5 text-text-secondary">You can now sign in to your account.</p>
          </SignInMessage>
          <a href={signInHref()} class="btn btn-primary h-10 w-full">
            Continue to sign in
          </a>
        </Match>
        <Match when={props.state === 'error'}>
          <SignInMessage tone="error">
            <p class="font-medium text-text-heading">
              This verification link is invalid or has expired.
            </p>
            {props.message && !BARE_STATUS.test(props.message) ? (
              <p class="mt-0.5 text-text-secondary">{props.message}</p>
            ) : (
              <p class="mt-0.5 text-text-secondary">
                Use the link from your most recent verification email.
              </p>
            )}
          </SignInMessage>
          <a href={signInHref()} class="btn btn-secondary h-10 w-full">
            Back to sign in
          </a>
        </Match>
      </Switch>
    </SignInShell>
  );
}
