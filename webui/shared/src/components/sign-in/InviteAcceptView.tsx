/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `InviteAcceptView`: the `/auth/invite/:token` page, drawn in the sign-in
 * family's `SignInShell` (AUTH-1/2/3, AUTH-43/44). A link without a token
 * says so and offers no Accept (AUTH-43); a refused acceptance (an expired or
 * used invitation) shows the server's reason and no Accept or retry either,
 * only the way back (AUTH-44). The invite API returns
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
  const valid = () => props.hasToken && props.state !== 'error';
  return (
    <SignInShell
      heading="Join an organization"
      {...(valid() ? { context: "You've been invited to Agent Harbor." } : {})}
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
          <SignInMessage tone="error" title="This invitation link is incomplete.">
            Open the link from your invitation email again, or ask the person who invited you to
            send a new one.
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
          <Show
            when={props.state !== 'error'}
            fallback={
              <>
                <SignInMessage tone="error" title="This invitation can't be accepted.">
                  {props.message}
                </SignInMessage>
                <Show
                  when={props.needsAccount}
                  fallback={
                    <a href={props.homeHref ?? '/'} class="btn btn-secondary h-10 w-full">
                      Back to dashboard
                    </a>
                  }
                >
                  <a href={props.signUpHref} class="btn btn-primary h-10 w-full">
                    Create an account to accept
                  </a>
                </Show>
              </>
            }
          >
            <p class="text-sm text-text-secondary">
              You have been invited to join an organization on Agent Harbor. Accept to join it with
              the account you are signed in with.
            </p>
            <SignInButton
              type="button"
              label="Accept invitation"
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
