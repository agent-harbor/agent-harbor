/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page's ViewModel: Accept submits the link's token; on
 * success the page lands on the dashboard, otherwise it shows why, and a user
 * without an account is offered sign-up.
 */

import { createSignal } from 'solid-js';
import type { InviteAcceptViewState } from '@agent-harbor/webui-shared/components/sign-in/index';

import type { AuthPageServices } from './services';

export interface InviteAcceptPageVM {
  state: () => InviteAcceptViewState;
  message: () => string;
  needsAccount: () => boolean;
  hasToken: () => boolean;
  accept: () => Promise<void>;
  signInHref: () => string;
  signUpHref: () => string;
}

export function createInviteAcceptPageVM(
  services: AuthPageServices,
  token: () => string,
  navigate: (path: string, options?: { replace?: boolean }) => void,
): InviteAcceptPageVM {
  const [state, setState] = createSignal<InviteAcceptViewState>('idle');
  const [message, setMessage] = createSignal('');
  const [needsAccount, setNeedsAccount] = createSignal(false);
  const invite = () => encodeURIComponent(token());
  return {
    state,
    message,
    needsAccount,
    hasToken: () => token() !== '',
    signInHref: () => `/auth/login?invite=${invite()}`,
    signUpHref: () => `/auth/signup?invite=${invite()}`,
    accept: async () => {
      if (state() === 'submitting') return;
      setState('submitting');
      setMessage('');
      setNeedsAccount(false);
      const next = await services.acceptInvitation(token());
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
