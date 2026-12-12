/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `InviteAcceptView`: the `/auth/invite/:token` page, drawn in the sign-in
 * family's `SignInShell` (specs/Design-System/WebUI/auth.md §2.5, AUTH-1/2/3,
 * AUTH-40 to AUTH-47). Each state:
 * - `loading`: a skeleton of the details lines (AUTH-41);
 * - `idle` / `submitting`: the card names the inviter, the organization, the
 *   role and the invited email, then Accept (AUTH-40, AUTH-42);
 * - `other-account` / `switching`: the invitation is for another address than
 *   the signed-in one; both are named and the action is "Sign in as <invited
 *   email>" (AUTH-46);
 * - `invalid` (no token, or a token the server does not know), `expired` and
 *   `accepted`: what happened and what to do, with no Accept (AUTH-43, AUTH-44,
 *   AUTH-47);
 * - `error`: the server's reason for refusing, and the way back or to sign-up;
 * - `success`: the welcome and the dashboard link (AUTH-45).
 * A pure View: the route's ViewModel owns the requests.
 */

import type { JSX } from 'solid-js';
import { Match, Show, Switch } from 'solid-js';

import { MESSAGE_SLOT, aroundSlot } from '../common/message-slot.js';
import {
  backToDashboardLabel,
  SIGN_IN_LINK_CLASS,
  SignInButton,
  SignInMessage,
} from './SignInParts.js';
import { SignInShell } from './SignInShell.js';
import { signInLabel } from './PasswordSignInView.js';
import { format, t } from '../../l10n';

export type InviteAcceptViewState =
  | 'loading'
  | 'idle'
  | 'submitting'
  | 'success'
  | 'error'
  | 'invalid'
  | 'expired'
  | 'accepted'
  | 'other-account'
  | 'switching';

/** The invitation as the card names it (AUTH-40). */
export interface InviteAcceptInvitation {
  organization: string;
  /** The inviter's display name, when the server reports it. */
  inviter?: string;
  /** The role, as written on the card ("Member"). */
  role: string;
  /** The invited address. */
  email: string;
}

export interface InviteAcceptViewProps {
  state: InviteAcceptViewState;
  /** False when the link carries no invitation token. */
  hasToken: boolean;
  /** The outcome's copy: the welcome, the reason the acceptance failed, a failed sign-out. */
  message: string;
  /** The invitation's details; absent until read, or when they cannot be. */
  invitation?: InviteAcceptInvitation | null;
  /** The signed-in account's address, for `other-account`. */
  signedInEmail?: string | null;
  /** The server asked for an account first: offer to create one. */
  needsAccount?: boolean;
  onAccept: () => void;
  /** "Sign in as <invited email>": signs out, then signs in with the token. */
  onSwitchAccount?: () => void;
  signInHref: string;
  signUpHref: string;
  homeHref?: string;
  /** Plain sign-in, for an invitation already used (AUTH-47). */
  plainSignInHref?: string;
}

const PRIMARY_LINK_CLASS = 'btn btn-primary h-10 w-full';

/** "Jane Smith invited you to join **Acme Corp** as Member", then the invited address. */
function InvitationLines(props: { invitation: InviteAcceptInvitation }): JSX.Element {
  // The organization and the address are set apart (bold, the heading colour):
  // each message is formatted with MESSAGE_SLOT in their place and split around it.
  const joinParts = () => {
    const organization = MESSAGE_SLOT;
    const role = props.invitation.role;
    const inviter = props.invitation.inviter;
    return aroundSlot(
      inviter
        ? format(
            t({
              comment:
                'inviter: the name of the person who sent the invitation; organization: its name, shown in bold; role: the role offered, such as Member',
            })`${inviter} invited you to join ${organization} as ${role}.`,
          )
        : format(
            t({
              comment:
                'organization: the name of the organization, shown in bold; role: the role offered, such as Member',
            })`You've been invited to join ${organization} as ${role}.`,
          ),
    );
  };
  const forParts = () => {
    const email = MESSAGE_SLOT;
    return aroundSlot(
      format(
        t({ comment: 'email: the invited email address, shown in bold' })`Invitation for ${email}`,
      ),
    );
  };
  return (
    <div data-testid="invite-details" class="flex flex-col gap-1 text-sm text-text-secondary">
      <p>
        {joinParts()[0]}
        <strong class="font-semibold text-text-heading" dir="auto">
          {props.invitation.organization}
        </strong>
        {joinParts()[1]}
      </p>
      <p>
        {forParts()[0]}
        <span class="font-medium break-all text-text-heading" dir="ltr">
          {props.invitation.email}
        </span>
        {forParts()[1]}
      </p>
    </div>
  );
}

/** "Sign in as <invited email>": the switch-account button. */
function signInAsLabel(email: string): string {
  return format(t({ comment: 'email: the invited email address' })`Sign in as ${email}`);
}

/** The remedy under the other-account notice: "Sign in as <email> to accept it." */
function acceptAsLine(email: string): string {
  return format(
    t({ comment: 'email: the invited email address' })`Sign in as ${email} to accept it.`,
  );
}

/** Why the signed-in account cannot accept: the invited address and the signed-in one. */
function otherAccountTitle(email: string, signedIn: string | null | undefined): string {
  return signedIn
    ? format(
        t({
          comment:
            'email: the invited email address; signedIn: the address of the account signed in now',
        })`This invitation is for ${email}; you are signed in as ${signedIn}.`,
      )
    : format(
        t({
          comment: 'email: the invited email address',
        })`This invitation is for ${email}; you are signed in as another account.`,
      );
}

/** The heading of an invitation still to answer: "Join Acme Corp". */
function joinHeading(organization: string): string {
  return format(t({ comment: 'organization: the name of the organization' })`Join ${organization}`);
}

export function InviteAcceptView(props: InviteAcceptViewProps): JSX.Element {
  const state = (): InviteAcceptViewState => (props.hasToken ? props.state : 'invalid');
  const refused = () => ['error', 'invalid', 'expired'].includes(state());
  /** The context line is for an invitation still to answer, not a refused or used one. */
  const invited = () => !refused() && state() !== 'accepted';
  const heading = () =>
    props.invitation && !refused()
      ? joinHeading(props.invitation.organization)
      : format(t`Join an organization`);
  const footer = () =>
    ['loading', 'idle', 'submitting', 'error', 'invalid', 'expired'].includes(state());
  return (
    <SignInShell
      heading={heading()}
      {...(invited() ? { context: format(t`You've been invited to Agent Harbor.`) } : {})}
      testId="invite-accept"
      footer={
        <Show when={footer()}>
          <a href={props.signInHref} class={SIGN_IN_LINK_CLASS}>
            {format(t`Sign in to a different account`)}
          </a>
        </Show>
      }
    >
      <Switch
        fallback={
          <>
            <Show
              when={props.invitation}
              fallback={
                <p class="text-sm text-text-secondary">
                  {format(
                    t`You have been invited to join an organization on Agent Harbor. Accept to join it with the account you are signed in with.`,
                  )}
                </p>
              }
            >
              {invitation => <InvitationLines invitation={invitation()} />}
            </Show>
            <SignInButton
              type="button"
              label={format(t`Accept invitation`)}
              busyLabel={format(t`Accepting…`)}
              busy={state() === 'submitting'}
              onClick={() => props.onAccept()}
            />
          </>
        }
      >
        <Match when={state() === 'invalid'}>
          <SignInMessage
            tone="error"
            title={format(t`This invitation link is incomplete or no longer valid.`)}
          >
            {format(
              t`Open the link from your invitation email again, or ask the organization admin to send you a new invitation.`,
            )}
          </SignInMessage>
        </Match>
        <Match when={state() === 'loading'}>
          <div
            data-testid="invite-details-skeleton"
            role="status"
            aria-busy="true"
            class="flex flex-col gap-2"
          >
            <span class="sr-only">{format(t`Loading the invitation…`)}</span>
            <div
              aria-hidden="true"
              class="h-4 w-full rounded bg-surface-skeleton motion-safe:animate-pulse"
            />
            <div
              aria-hidden="true"
              class="h-4 w-2/3 rounded bg-surface-skeleton motion-safe:animate-pulse"
            />
          </div>
        </Match>
        <Match when={state() === 'expired'}>
          <SignInMessage tone="error" title={format(t`This invitation has expired.`)}>
            {format(t`Ask the organization admin to send you a new one.`)}
          </SignInMessage>
        </Match>
        <Match when={state() === 'accepted'}>
          <SignInMessage
            tone="info"
            role="status"
            title={format(t`This invitation has already been used.`)}
          >
            {format(t`Sign in with the invited account to reach the organization.`)}
          </SignInMessage>
          <a href={props.plainSignInHref ?? '/auth/login'} class={PRIMARY_LINK_CLASS}>
            {signInLabel()}
          </a>
        </Match>
        <Match when={state() === 'other-account' || state() === 'switching'}>
          <Show when={props.invitation}>
            {invitation => (
              <>
                <InvitationLines invitation={invitation()} />
                <SignInMessage
                  tone="warning"
                  role="status"
                  testId="invite-other-account"
                  title={otherAccountTitle(invitation().email, props.signedInEmail)}
                >
                  {acceptAsLine(invitation().email)}
                </SignInMessage>
                <Show when={props.message}>
                  <SignInMessage tone="error">{props.message}</SignInMessage>
                </Show>
                <SignInButton
                  type="button"
                  label={signInAsLabel(invitation().email)}
                  busyLabel={format(t`Signing out…`)}
                  busy={state() === 'switching'}
                  onClick={() => props.onSwitchAccount?.()}
                />
              </>
            )}
          </Show>
        </Match>
        <Match when={state() === 'success'}>
          <SignInMessage tone="success" role="status">
            {props.message}
          </SignInMessage>
          <a href={props.homeHref ?? '/'} class={PRIMARY_LINK_CLASS}>
            {format(t`Go to dashboard`)}
          </a>
        </Match>
        <Match when={state() === 'error'}>
          <SignInMessage tone="error" title={format(t`This invitation can't be accepted.`)}>
            {props.message}
          </SignInMessage>
          <Show
            when={props.needsAccount}
            fallback={
              <a href={props.homeHref ?? '/'} class="btn btn-secondary h-10 w-full">
                {backToDashboardLabel()}
              </a>
            }
          >
            <a href={props.signUpHref} class={PRIMARY_LINK_CLASS}>
              {format(t`Create an account to accept`)}
            </a>
          </Show>
        </Match>
      </Switch>
    </SignInShell>
  );
}
