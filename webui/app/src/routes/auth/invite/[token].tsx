/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept Invitation Page.
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it takes the invitation token from the route path
 * (`/auth/invite/:token`) and draws the shared `InviteAcceptView` in the
 * sign-in family's `SignInShell`. Accepting calls
 * `POST /api/v1/auth/invite/:token/accept` through the auth viewmodel with the
 * cookie-session-aware apiClient; a user without an account is offered sign-up,
 * which round-trips back to this page.
 */

import { createSignal } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useNavigate, useParams } from '@solidjs/router';
import {
  InviteAcceptView,
  type InviteAcceptViewState,
} from '@agent-harbor/webui-shared/components/sign-in/index';
import { submitAcceptInvitation } from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function AcceptInviteContent() {
  const navigate = useNavigate();
  const params = useParams();
  const token = () => params['token'] ?? '';
  const [state, setState] = createSignal<InviteAcceptViewState>('idle');
  const [message, setMessage] = createSignal('');
  const [needsAccount, setNeedsAccount] = createSignal(false);

  async function accept() {
    if (state() === 'submitting') return;
    setState('submitting');
    setMessage('');
    setNeedsAccount(false);
    const next = await submitAcceptInvitation(apiClient, token());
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
  }

  const invite = () => encodeURIComponent(token());
  return (
    <InviteAcceptView
      state={state()}
      hasToken={token() !== ''}
      message={message()}
      needsAccount={needsAccount()}
      onAccept={() => void accept()}
      signInHref={`/auth/login?invite=${invite()}`}
      signUpHref={`/auth/signup?invite=${invite()}`}
    />
  );
}

export default function AcceptInviteRoute() {
  return (
    <>
      <Title>Accept invitation - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <AcceptInviteContent />
      </PlatformOnly>
    </>
  );
}
