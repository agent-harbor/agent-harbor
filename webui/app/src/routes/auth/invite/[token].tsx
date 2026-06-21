/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept Invitation Page
 *
 * Reads the invitation token from the URL path, fetches invitation details,
 * and offers to sign in (existing user) or sign up (new user).
 */

import { createSignal, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useParams } from '@solidjs/router';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import type { AuthFormState } from '@agent-harbor/platform-contract/viewmodel/auth-vm';

interface InvitationDetails {
  organizationName?: string;
  inviterName?: string;
  email?: string;
}

/**
 * Invitation-acceptance view. Accepting an invite funnels into sign-in/sign-up,
 * so it depends on the platform `auth` feature; the default route export wraps
 * this in a `PlatformOnly` guard — in local/OSS mode it renders the UpgradeCTA
 * and the invitation lookup fetch never fires.
 */
function AcceptInviteContent() {
  const params = useParams();

  const [state, setState] = createSignal<AuthFormState>('idle');
  const [invitation, setInvitation] = createSignal<InvitationDetails | null>(null);
  const [errorMessage, setErrorMessage] = createSignal('');

  onMount(async () => {
    const token = params['token'];
    if (!token) {
      setState('error');
      setErrorMessage('Invalid invitation link.');
      return;
    }

    setState('submitting');
    try {
      const response = await fetch(`/api/v1/auth/invitations/${token}`);
      if (!response.ok) {
        const data = await response.json().catch(() => ({}));
        throw new Error(
          (data as { message?: string }).message || 'Invitation not found or expired',
        );
      }
      const data = (await response.json()) as InvitationDetails;
      setInvitation(data);
      setState('idle');
    } catch (err: unknown) {
      setState('error');
      setErrorMessage(err instanceof Error ? err.message : 'Failed to load invitation details.');
    }
  });

  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">You've been invited</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-bdr bg-surface-card p-8">
            {/* Loading state */}
            <Show when={state() === 'submitting'}>
              <div class="flex flex-col items-center gap-3">
                <div class="h-8 w-8 animate-spin rounded-full border-2 border-brand-primary border-t-transparent" />
                <p class="font-mono text-sm text-secondary">Loading invitation...</p>
              </div>
            </Show>

            {/* Error state */}
            <Show when={state() === 'error'}>
              <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                {errorMessage()}
              </div>
              <p class="mt-4 text-center">
                <A
                  href="/auth/login"
                  class="font-mono text-sm text-brand-primary hover:text-brand-hover"
                >
                  Go to Sign In
                </A>
              </p>
            </Show>

            {/* Invitation details */}
            <Show when={state() === 'idle' && invitation()}>
              <div class="mb-6 text-center">
                <Show when={invitation()?.inviterName}>
                  <p class="text-sm text-secondary">
                    <span class="font-semibold text-primary">{invitation()!.inviterName}</span> has
                    invited you to join
                  </p>
                </Show>
                <Show when={invitation()?.organizationName}>
                  <p class="mt-1 font-mono text-lg font-semibold text-primary">
                    {invitation()!.organizationName}
                  </p>
                </Show>
                <Show when={!invitation()?.inviterName && !invitation()?.organizationName}>
                  <p class="text-sm text-secondary">You have been invited to join Agent Harbor.</p>
                </Show>
              </div>

              <div class="space-y-3">
                <A
                  href={`/auth/login?invite=${params['token']}`}
                  class="flex w-full items-center justify-center rounded-md bg-brand-primary px-4 py-2.5 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover"
                >
                  Sign in to accept
                </A>
                <A
                  href={`/auth/signup?invite=${params['token']}${invitation()?.email ? `&email=${encodeURIComponent(invitation()!.email!)}` : ''}`}
                  class="flex w-full items-center justify-center rounded-md border border-bdr bg-surface-overlay px-4 py-2.5 font-mono text-sm text-primary transition-colors hover:bg-surface-hover"
                >
                  Create a new account
                </A>
              </div>
            </Show>
          </div>
        </div>
    </div>
  );
}

export default function AcceptInviteRoute() {
  return (
    <>
      <Title>Accept Invitation - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <AcceptInviteContent />
      </PlatformOnly>
    </>
  );
}
