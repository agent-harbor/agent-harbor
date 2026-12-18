/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page's ViewModel (specs/Design-System/WebUI/auth.md §2.5).
 *
 * On load it reads the invitation behind the link's token and the signed-in
 * account together. The card then names the organization, the inviter, the
 * role and the invited email (AUTH-40); a token the server does not know
 * (404) is an invalid link (AUTH-43), an expired invitation says so
 * (AUTH-44) and a used one says it has been used (AUTH-47), none of them
 * with Accept. When the signed-in account is not the invited address, the
 * page names both and its action is "Sign in as <invited email>", which signs
 * out and goes to sign-in with the token, so the invitation comes back after
 * signing in (AUTH-46). An acceptance the server refuses is shown as that
 * same state when the account is then another one, otherwise as the
 * server's reason; on success the page lands on the dashboard, and a user
 * without an account is offered sign-up.
 */

import { createSignal } from 'solid-js';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import type {
  InviteAcceptInvitation,
  InviteAcceptViewState,
} from '@agent-harbor/webui-shared/components/sign-in/index';

import {
  roleLabel,
  sameEmail,
  type InvitationDetails,
  type InvitationLookup,
} from './invitation-details';
import type { AuthPageServices } from './services';

/** The page's one primary action, if it has one. */
export type InviteAcceptPrimaryAction = 'accept' | 'switch-account' | null;

export interface InviteAcceptPageVM {
  state: () => InviteAcceptViewState;
  /** The outcome's copy: the welcome, the refusal's reason, a failed sign-out. */
  message: () => string;
  needsAccount: () => boolean;
  hasToken: () => boolean;
  /** The invitation as the card names it; `null` until read, or when it cannot be. */
  invitation: () => InviteAcceptInvitation | null;
  /** The signed-in account's address, as last read; `null` when signed out or unknown. */
  signedInEmail: () => string | null;
  primaryAction: () => InviteAcceptPrimaryAction;
  /** Reads the invitation and the signed-in account (the page calls it once, on mount). */
  load: () => Promise<void>;
  accept: () => Promise<void>;
  /** Signs out, then goes to {@link switchAccountHref}. */
  switchAccount: () => Promise<void>;
  /** Sign-in that returns to this invitation with its token. */
  switchAccountHref: () => string;
  signInHref: () => string;
  signUpHref: () => string;
}

/**
 * @param navigate - the router's navigation (the dashboard after accepting).
 * @param leave - leaves for sign-in after signing out; the route passes a
 *   full page load, so nothing of the signed-out account stays in the app.
 *   Default: `navigate` with `replace`.
 */
export function createInviteAcceptPageVM(
  services: AuthPageServices,
  token: () => string,
  navigate: (path: string, options?: { replace?: boolean }) => void,
  leave: (path: string) => void = path => navigate(path, { replace: true }),
): InviteAcceptPageVM {
  const hasToken = () => token() !== '';
  const [state, setState] = createSignal<InviteAcceptViewState>(hasToken() ? 'loading' : 'invalid');
  // The status line as a message, formatted when read so a locale change
  // re-renders it; server-provided text is carried verbatim.
  const [message, setMessage] = createSignal<Msg>(verbatim(''));
  const [needsAccount, setNeedsAccount] = createSignal(false);
  const [details, setDetails] = createSignal<InvitationDetails | null>(null);
  const [signedInEmail, setSignedInEmail] = createSignal<string | null>(null);
  const invite = () => encodeURIComponent(token());
  const switchAccountHref = () => `/auth/login?invite=${invite()}`;

  /** The signed-in account is known and is not the invited address. */
  const anotherAccount = (email: string | null): boolean => {
    const invited = details();
    return invited !== null && email !== null && !sameEmail(email, invited.email);
  };

  return {
    state,
    message: () => format(message()),
    needsAccount,
    hasToken,
    signedInEmail,
    invitation: () => {
      const current = details();
      if (!current) return null;
      return {
        organization: current.organization,
        role: roleLabel(current.role),
        email: current.email,
        ...(current.inviter ? { inviter: current.inviter } : {}),
      };
    },
    primaryAction: () => {
      switch (state()) {
        case 'idle':
        case 'submitting':
          return 'accept';
        case 'other-account':
        case 'switching':
          return 'switch-account';
        default:
          return null;
      }
    },
    switchAccountHref,
    signInHref: () => `/auth/login?invite=${invite()}`,
    signUpHref: () => `/auth/signup?invite=${invite()}`,
    load: async () => {
      if (!hasToken()) {
        setState('invalid');
        return;
      }
      setState('loading');
      let lookup: InvitationLookup;
      let email: string | null;
      try {
        [lookup, email] = await Promise.all([
          services.invitationDetails(token()),
          services.signedInEmail(),
        ]);
      } catch {
        // Services that reject are read as an unreadable answer: the page
        // offers Accept without the details rather than load forever.
        lookup = { kind: 'unavailable' };
        email = null;
      }
      setSignedInEmail(email);
      switch (lookup.kind) {
        case 'not-found':
          setState('invalid');
          return;
        case 'expired':
          setState('expired');
          return;
        case 'unavailable':
          // The details could not be read: Accept stays, the server decides.
          setState('idle');
          return;
        case 'found':
          setDetails(lookup.details);
          if (lookup.details.status === 'accepted') setState('accepted');
          else if (lookup.details.status === 'expired') setState('expired');
          else setState(anotherAccount(email) ? 'other-account' : 'idle');
      }
    },
    accept: async () => {
      // Accept is offered only in `idle` (the View draws no Accept elsewhere).
      if (state() !== 'idle') return;
      setState('submitting');
      setMessage(verbatim(''));
      setNeedsAccount(false);
      const next = await services.acceptInvitation(token());
      if (next.status === 'success') {
        setState('success');
        const serverMessage = next.result?.message;
        setMessage(
          serverMessage ? verbatim(serverMessage) : t`Invitation accepted. Welcome to the team!`,
        );
        // Land on the dashboard once membership is established.
        navigate('/', { replace: true });
        return;
      }
      // A refusal may be the account's: the page may not have known it at
      // load, or it changed since (another tab). Read it again and, when it is
      // not the invited address, show that instead of the server's words.
      if (details() !== null) {
        const email = await services.signedInEmail();
        setSignedInEmail(email);
        if (anotherAccount(email)) {
          setState('other-account');
          return;
        }
      }
      // The server's reason is data (shown as sent); only the fallback is product text.
      const serverError = next.serverError || next.fieldErrors['token'];
      setState('error');
      setMessage(serverError ? verbatim(serverError) : t`Could not accept the invitation.`);
      // The backend asks unauthenticated/new users to create an account first.
      setNeedsAccount(!!serverError && /create an account/i.test(serverError));
    },
    switchAccount: async () => {
      if (state() !== 'other-account') return;
      setState('switching');
      setMessage(verbatim(''));
      if (await services.signOut()) {
        leave(switchAccountHref());
        return;
      }
      // The session may still be live: stay, and say so, rather than show a
      // sign-in page over it.
      setState('other-account');
      const email = signedInEmail();
      setMessage(
        email !== null
          ? t({
              comment: 'email is the address of the account that is currently signed in.',
            })`Could not sign out of ${email}. Check your connection and try again.`
          : t`Could not sign out of this account. Check your connection and try again.`,
      );
    },
  };
}
