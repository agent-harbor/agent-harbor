/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Email Verification Page.
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it reads the token from `?token=`, calls
 * `GET /api/v1/auth/verify-email/:token` on mount (through the auth
 * viewmodel), and draws the shared `VerifyEmailView` in the sign-in family's
 * `SignInShell`. The verification fetch therefore only fires when auth is
 * enabled.
 */

import { createSignal, onMount } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import {
  VerifyEmailView,
  type VerifyEmailViewState,
} from '@agent-harbor/webui-shared/components/sign-in/index';
import { submitVerifyEmail } from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function VerifyEmailContent() {
  const [searchParams] = useSearchParams();
  const [state, setState] = createSignal<VerifyEmailViewState>('idle');
  const [message, setMessage] = createSignal('');

  onMount(async () => {
    const token = typeof searchParams['token'] === 'string' ? searchParams['token'] : '';
    setState('submitting');
    const next = await submitVerifyEmail(apiClient, token);
    setState(next.status);
    setMessage(
      next.status === 'success'
        ? (next.result?.message ?? '')
        : next.serverError || next.fieldErrors['token'] || '',
    );
  });

  return <VerifyEmailView state={state()} message={message()} />;
}

export default function VerifyEmailRoute() {
  return (
    <>
      <Title>Verify your email - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <VerifyEmailContent />
      </PlatformOnly>
    </>
  );
}
