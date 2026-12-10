/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `InviteAcceptView`: the `/auth/invite/:token` page, drawn in the sign-in
 * family's `SignInShell` (AUTH-1/2/3, AUTH-40–47). The card names the
 * organization, the inviter, the role and the invited email (AUTH-40), with a
 * skeleton of those lines while they load (AUTH-41). A link without a token,
 * or one the server does not know, says so and offers no Accept (AUTH-43); so
 * does an expired invitation (AUTH-44) and one already used, which offers
 * the plain "Sign in", or the dashboard to the invited account (AUTH-47). An invitation for another email than the
 * signed-in account's names both and offers to sign in as the invited one
 * (AUTH-46). A refused acceptance shows the server's reason and no Accept or
 * retry, only the way back (AUTH-44). A pure View: the route owns the
 * requests.
 */

import type { JSX } from 'solid-js';
import { Match, Show, Switch } from 'solid-js';

import { SIGN_IN_LINK_CLASS, SignInButton, SignInMessage } from './SignInParts.js';
import { SignInShell } from './SignInShell.js';

/** The acceptance request: not sent, in flight, accepted or refused. */
export type InviteAcceptViewState = 'idle' | 'submitting' | 'success' | 'error';

/**
 * What the invitation's details say about the link (AUTH-41–47): still
 * loading; acceptable (`ready`); unknown to the server (`invalid`, a 404);
 * `expired`; already `accepted`; or acceptable only by another account than
 * the signed-in one (`another-account`).
 */
export type InviteLinkState =
  | 'loading'
  | 'ready'
  | 'invalid'
  | 'expired'
  | 'accepted'
  | 'another-account';

/** The invitation as the card names it (AUTH-40). */
export interface InviteDetails {
  organization: string;
  /** The role's display name ("Member"). */
  role: string;
  /** The email the invitation was issued to. */
  email: string;
  /** The inviter's display name, when the server names one. */
  inviter?: string;
}

export interface InviteAcceptViewProps {
  state: InviteAcceptViewState;
  /** False when the link carries no invitation token. */
  hasToken: boolean;
  /** The link's state from the invitation's details; `ready` when not given. */
  link?: InviteLinkState;
  /** The invitation's details; the card falls back to generic copy without them. */
  details?: InviteDetails | null;
  /** The signed-in account's email, named in the `another-account` state. */
  signedInEmail?: string | null;
  /** The signed-in account is the invited one: a used invitation then leads to the dashboard. */
  signedInAsInvited?: boolean;
  /** The outcome's copy: the welcome, or the reason the acceptance failed. */
  message: string;
  /** The server asked for an account first: offer to create one. */
  needsAccount?: boolean;
  onAccept: () => void;
  /** Sign out and return to this invitation through the sign-in page (AUTH-46). */
  onSwitchAccount?: () => void;
  /** The sign-out of `onSwitchAccount` is in flight. */
  switching?: boolean;
  /** Why the sign-out of `onSwitchAccount` failed, when it did. */
  switchError?: string;
  /** The sign-in page carrying this invitation's token (the accept flow's sign-in). */
  signInHref: string;
  signUpHref: string;
  homeHref?: string;
  /** The plain sign-in page, for an invitation already used (AUTH-47); `/auth/login` by default. */
  loginHref?: string;
}

/**
 * The lines of the details while they load (AUTH-41): no blank card, no
 * Accept. Static: nothing infinite moves on these pages but an in-flight
 * spinner (AUTH-113).
 */
function DetailsSkeleton(): JSX.Element {
  return (
    <div class="space-y-2" aria-hidden="true" data-skeleton="">
      <div class="h-4 w-3/4 rounded bg-surface-skeleton" />
      <div class="h-4 w-1/2 rounded bg-surface-skeleton" />
    </div>
  );
}

/**
 * An error message that takes focus when it appears, so a keyboard or
 * screen-reader user is taken to it (AUTH-111); each new error re-creates it.
 */
function FocusedOnArrival(props: { testId: string; children: JSX.Element }): JSX.Element {
  return (
    <div
      tabIndex={-1}
      class="focus-ring rounded-lg"
      data-testid={props.testId}
      ref={element => queueMicrotask(() => element.isConnected && element.focus())}
    >
      {props.children}
    </div>
  );
}

/** The organization, the inviter, the role and the invited email (AUTH-40). */
function Details(props: { details: InviteDetails }): JSX.Element {
  return (
    <div class="space-y-1 text-sm text-text-secondary" data-testid="invite-details">
      <p>
        {props.details.inviter
          ? `${props.details.inviter} invited you to join `
          : "You've been invited to join "}
        <strong class="font-semibold text-text-primary">{props.details.organization}</strong>
        {` as ${props.details.role}`}
      </p>
      <p>
        Invitation for <span class="font-medium text-text-primary">{props.details.email}</span>
      </p>
    </div>
  );
}

export function InviteAcceptView(props: InviteAcceptViewProps): JSX.Element {
  const link = () => props.link ?? 'ready';
  // A link that can still be accepted, by this account or another one.
  const open = () =>
    props.hasToken &&
    props.state !== 'error' &&
    (link() === 'loading' || link() === 'ready' || link() === 'another-account');
  // The footer's way to another account: the states that offer their own hide it.
  const footerLink = () =>
    props.state !== 'success' && link() !== 'another-account' && link() !== 'accepted';
  const readStatus = () => {
    if (link() === 'loading') return 'Loading the invitation…';
    if (props.details && (link() === 'ready' || link() === 'another-account')) {
      return `Invitation to ${props.details.organization} loaded.`;
    }
    if (props.details && link() === 'accepted') {
      return `The invitation to ${props.details.organization} has already been used.`;
    }
    return '';
  };
  // AUTH-3: the heading names the organization once the details say which.
  const heading = () =>
    props.details ? `Join ${props.details.organization}` : 'Join an organization';
  const backHome = () => (
    <a href={props.homeHref ?? '/'} class="btn btn-secondary h-10 w-full">
      Back to dashboard
    </a>
  );
  return (
    <SignInShell
      heading={heading()}
      {...(open() ? { context: "You've been invited to Agent Harbor." } : {})}
      testId="invite-accept"
      footer={
        <Show when={footerLink()}>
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
                <FocusedOnArrival testId="invite-accept-error">
                  <SignInMessage tone="error" title="This invitation can't be accepted.">
                    {props.message}
                  </SignInMessage>
                </FocusedOnArrival>
                <Show when={props.needsAccount} fallback={backHome()}>
                  <a href={props.signUpHref} class="btn btn-primary h-10 w-full">
                    Create an account to accept
                  </a>
                </Show>
              </>
            }
          >
            {/* One status region for the whole read: it says the read is under way,
                then which invitation it found, or that it has been used. An
                expired or unknown link says so in its own alert. */}
            <p class="sr-only" role="status" data-testid="invite-read-status">
              {readStatus()}
            </p>
            <Switch>
              <Match when={link() === 'loading'}>
                <DetailsSkeleton />
              </Match>
              <Match when={link() === 'invalid'}>
                <SignInMessage tone="error" title="This invitation link is no longer valid.">
                  It may have been revoked or mistyped. Ask the organization admin to send a new
                  one.
                </SignInMessage>
                {backHome()}
              </Match>
              <Match when={link() === 'expired'}>
                <SignInMessage tone="error" title="This invitation has expired.">
                  Ask the organization admin to send a new one.
                </SignInMessage>
                {backHome()}
              </Match>
              <Match when={link() === 'accepted'}>
                <SignInMessage
                  tone="info"
                  role="status"
                  title="This invitation has already been used."
                >
                  {props.signedInAsInvited
                    ? 'Its organization is on your dashboard.'
                    : 'Sign in to reach the organization.'}
                </SignInMessage>
                {/* Signed in as the invited account, the way on is the dashboard;
                    otherwise the plain sign-in, since the invitation's own would
                    lead back here. */}
                <Show
                  when={props.signedInAsInvited}
                  fallback={
                    <a href={props.loginHref ?? '/auth/login'} class="btn btn-primary h-10 w-full">
                      Sign in
                    </a>
                  }
                >
                  <a href={props.homeHref ?? '/'} class="btn btn-primary h-10 w-full">
                    Go to dashboard
                  </a>
                </Show>
              </Match>
              <Match when={link() === 'another-account'}>
                <Show when={props.details}>{details => <Details details={details()} />}</Show>
                <SignInMessage tone="warning">
                  This invitation is for {props.details?.email}; you are signed in as{' '}
                  {props.signedInEmail}.
                </SignInMessage>
                <Show when={props.switchError}>
                  <FocusedOnArrival testId="invite-switch-error">
                    <SignInMessage tone="error" role="alert">
                      {props.switchError}
                    </SignInMessage>
                  </FocusedOnArrival>
                </Show>
                <SignInButton
                  type="button"
                  label={`Sign in as ${props.details?.email ?? 'the invited account'}`}
                  busyLabel="Signing out…"
                  busy={props.switching === true}
                  onClick={() => props.onSwitchAccount?.()}
                />
              </Match>
              <Match when={link() === 'ready'}>
                <Show
                  when={props.details}
                  fallback={
                    <p class="text-sm text-text-secondary">
                      You have been invited to join an organization on Agent Harbor. Accept to join
                      it with the account you are signed in with.
                    </p>
                  }
                >
                  {details => <Details details={details()} />}
                </Show>
                <SignInButton
                  type="button"
                  label="Accept invitation"
                  busyLabel="Accepting…"
                  busy={props.state === 'submitting'}
                  onClick={() => props.onAccept()}
                />
              </Match>
            </Switch>
          </Show>
        </Show>
      </Show>
    </SignInShell>
  );
}
