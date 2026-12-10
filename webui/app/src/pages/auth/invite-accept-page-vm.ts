/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page's ViewModel (auth.md § 2.5). It reads the invitation's
 * details and the signed-in account for the link's token, and from them the
 * link's state: loading; acceptable; unknown to the server; expired; already
 * used; or issued to another email than the signed-in account's (AUTH-46),
 * whose action signs out and returns to this invitation through the sign-in
 * page. Accept submits the token; on success the page lands on the dashboard,
 * otherwise it shows why, and a user without an account is offered sign-up.
 * Details that cannot be read leave the link acceptable with generic copy:
 * the acceptance itself then says whether the invitation holds.
 */

import { createEffect, createSignal, on } from 'solid-js';
import type {
  InviteAcceptViewState,
  InviteDetails,
  InviteLinkState,
} from '@agent-harbor/webui-shared/components/sign-in/index';

import type { AuthPageServices, InvitationDetails } from './services';

/** The two emails of an invitation opened under another account (AUTH-46). */
export interface InviteAccountMismatch {
  invited: string;
  signedIn: string;
}

export interface InviteAcceptPageVM {
  state: () => InviteAcceptViewState;
  message: () => string;
  needsAccount: () => boolean;
  hasToken: () => boolean;
  /** The link's state from the invitation's details and the signed-in account. */
  link: () => InviteLinkState;
  /** The invitation as the card names it; `null` until read, or when it cannot be. */
  invitation: () => InviteDetails | null;
  /** The signed-in account's email; `null` when nobody is signed in. */
  signedInEmail: () => string | null;
  /** Both emails when the invitation is for another account than the signed-in one. */
  mismatch: () => InviteAccountMismatch | null;
  /** The signed-in account is the invited one (the email compared without case). */
  signedInAsInvited: () => boolean;
  accept: () => Promise<void>;
  /** Sign out, then go to the sign-in page with this invitation's token. */
  switchAccount: () => Promise<void>;
  /** The sign-out of `switchAccount` is in flight. */
  switching: () => boolean;
  /** Why the sign-out of `switchAccount` failed, when it did. */
  switchError: () => string;
  signInHref: () => string;
  signUpHref: () => string;
}

/** A role as the card names it: `member` → "Member", `org_admin` → "Org admin". */
export function roleLabel(role: string): string {
  const words = role.replace(/[_-]+/g, ' ').trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** Emails compare without regard to case, as the server stores them. */
const sameEmail = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

type Read =
  | { kind: 'loading' }
  | { kind: 'not-found' }
  | { kind: 'unreadable' }
  | { kind: 'read'; details: InvitationDetails };

export function createInviteAcceptPageVM(
  services: AuthPageServices,
  token: () => string,
  navigate: (path: string, options?: { replace?: boolean }) => void,
): InviteAcceptPageVM {
  const [state, setState] = createSignal<InviteAcceptViewState>('idle');
  const [message, setMessage] = createSignal('');
  const [needsAccount, setNeedsAccount] = createSignal(false);
  const [read, setRead] = createSignal<Read>({ kind: 'loading' });
  const [signedInEmail, setSignedInEmail] = createSignal<string | null>(null);
  const [switching, setSwitching] = createSignal(false);
  const [switchError, setSwitchError] = createSignal('');
  const invite = () => encodeURIComponent(token());
  const signInHref = () => `/auth/login?invite=${invite()}`;

  // Each token the route shows starts afresh: its details are read again and
  // the acceptance and the switch of the previous token are forgotten. An
  // answer for a token the page has since left (details, an acceptance, a
  // sign-out) is dropped.
  let generation = 0;
  // Sign-outs that ended the session: an account read started before one of
  // them may name the account that signed out, so its answer is not kept.
  let signOuts = 0;
  createEffect(
    on(token, current => {
      const mine = ++generation;
      setRead({ kind: 'loading' });
      setSignedInEmail(null);
      setState('idle');
      setMessage('');
      setNeedsAccount(false);
      setSwitching(false);
      setSwitchError('');
      if (!current) return;
      const signOutsAtRead = signOuts;
      void Promise.all([
        services.readInvitation(current).then(
          (details): Read =>
            details === 'not-found' ? { kind: 'not-found' } : { kind: 'read', details },
          (): Read => ({ kind: 'unreadable' }),
        ),
        services.signedInEmail().catch(() => null),
      ]).then(([next, email]) => {
        if (mine !== generation) return;
        if (signOutsAtRead === signOuts) setSignedInEmail(email);
        setRead(next);
      });
    }),
  );

  const details = (): InvitationDetails | null => {
    const current = read();
    return current.kind === 'read' ? current.details : null;
  };

  const mismatch = (): InviteAccountMismatch | null => {
    const invitation = details();
    const signedIn = signedInEmail();
    if (!invitation || invitation.status !== 'pending' || !signedIn) return null;
    return sameEmail(invitation.email, signedIn) ? null : { invited: invitation.email, signedIn };
  };

  const link = (): InviteLinkState => {
    if (!token()) return 'invalid';
    const current = read();
    switch (current.kind) {
      case 'loading':
        return 'loading';
      case 'not-found':
        return 'invalid';
      case 'unreadable':
        return 'ready';
      case 'read':
        if (current.details.status === 'expired') return 'expired';
        if (current.details.status === 'accepted') return 'accepted';
        return mismatch() ? 'another-account' : 'ready';
    }
  };

  return {
    state,
    message,
    needsAccount,
    hasToken: () => token() !== '',
    link,
    invitation: () => {
      const invitation = details();
      if (!invitation) return null;
      return {
        organization: invitation.organization,
        role: roleLabel(invitation.role),
        email: invitation.email,
        ...(invitation.inviter ? { inviter: invitation.inviter } : {}),
      };
    },
    signedInEmail,
    mismatch,
    signedInAsInvited: () => {
      const invitation = details();
      const signedIn = signedInEmail();
      return invitation !== null && signedIn !== null && sameEmail(invitation.email, signedIn);
    },
    switching,
    switchError,
    signInHref,
    signUpHref: () => `/auth/signup?invite=${invite()}`,
    switchAccount: async () => {
      if (switching()) return;
      const mine = generation;
      setSwitching(true);
      setSwitchError('');
      const signedOut = await services.signOut();
      if (signedOut) signOuts += 1;
      if (mine !== generation) {
        // The page moved to another token meanwhile. The session has ended all
        // the same, and that token's read of the account may predate it: read
        // the account again rather than show the one that signed out.
        if (signedOut) {
          const now = generation;
          void services
            .signedInEmail()
            .catch(() => null)
            .then(email => {
              if (now === generation) setSignedInEmail(email);
            });
        }
        return;
      }
      setSwitching(false);
      if (!signedOut) {
        // Still signed in: the sign-in page would carry on as the same account.
        setSwitchError('Could not sign out. Try again, or sign out from your account menu.');
        return;
      }
      navigate(signInHref());
    },
    accept: async () => {
      if (state() === 'submitting') return;
      const mine = generation;
      setState('submitting');
      setMessage('');
      setNeedsAccount(false);
      const next = await services.acceptInvitation(token());
      if (mine !== generation) return;
      setState(next.status);
      if (next.status === 'success') {
        setMessage(next.result?.message || 'Invitation accepted. Welcome to the team!');
        // Land on the dashboard once membership is established.
        navigate('/', { replace: true });
        return;
      }
      const error =
        next.serverError || next.fieldErrors['token'] || 'Could not accept the invitation.';
      setMessage(error);
      // The backend asks unauthenticated/new users to create an account first.
      setNeedsAccount(/create an account/i.test(error));
    },
  };
}
