/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `InviteAcceptView`: the `/auth/invite/:token` page, drawn in the sign-in
 * family's `SignInShell` (AUTH-1/2/3, AUTH-43/44). A link without a token
 * says so and offers no Accept (AUTH-43); a refused acceptance (an expired or
 * used invitation) shows the server's reason (AUTH-44). The invite API returns
 * no details before acceptance, so the page cannot yet name the inviter, the
 * organization or the role (AUTH-40). A pure View: the route owns the request.
 */

import type { JSX } from 'solid-js';
import { Show } from 'solid-js';

import { SIGN_IN_LINK_CLASS, SignInButton, SignInMessage } from './SignInParts.js';
import { SignInShell } from './SignInShell.js';

export type InviteAcceptViewState = 'idle' | 'submitting' | 'success' | 'error';

export interface InviteAcceptViewProps {
  state: InviteAcceptViewState;
  /** False when the link carries no invitation token. */
  hasToken: boolean;
  /** The outcome's copy: the welcome, or the reason the acceptance failed. */
  message: string;
  /** The server asked for an account first: offer to create one. */
  needsAccount?: boolean;
  onAccept: () => void;
  signInHref: string;
  signUpHref: string;
  homeHref?: string;
}

export function InviteAcceptView(props: InviteAcceptViewProps): JSX.Element {
  return (
    <SignInShell
      heading="Join an organization"
      context="You've been invited to Agent Harbor."
      testId="invite-accept"
      footer={
        <Show when={props.state !== 'success'}>
          <a href={props.signInHref} class={SIGN_IN_LINK_CLASS}>
            Sign in to a different account
          </a>
        </Show>
      }
    >
      <Show
        when={props.hasToken}
        fallback={
          <SignInMessage tone="error">
            <p class="font-medium text-text-heading">This invitation link is invalid.</p>
            <p class="mt-0.5 text-text-secondary">
              Open the link from your invitation email again, or ask the person who invited you to
              send a new one.
            </p>
          </SignInMessage>
        }
      >
        <Show
          when={props.state !== 'success'}
          fallback={
            <>
              <SignInMessage tone="success" role="status">
                {props.message}
              </SignInMessage>
              <a href={props.homeHref ?? '/'} class="btn btn-primary h-10 w-full">
                Go to dashboard
              </a>
            </>
          }
        >
          <p class="text-sm text-text-secondary">
            You have been invited to join an organization on Agent Harbor. Accept to join it with
            the account you are signed in with.
          </p>
          <Show when={props.state === 'error'}>
            <SignInMessage tone="error">{props.message}</SignInMessage>
          </Show>
          <Show when={props.needsAccount}>
            <a href={props.signUpHref} class="btn btn-primary h-10 w-full">
              Create an account to accept
            </a>
          </Show>
          <Show when={!props.needsAccount}>
            <SignInButton
              type="button"
              label={props.state === 'error' ? 'Try again' : 'Accept invitation'}
              busyLabel="Accepting…"
              busy={props.state === 'submitting'}
              onClick={() => props.onAccept()}
            />
          </Show>
        </Show>
      </Show>
    </SignInShell>
  );
}
