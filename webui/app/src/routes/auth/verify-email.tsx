/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Email Verification Page
 *
 * Reads ?token= from URL, calls the verify endpoint, shows result.
 */

import { createSignal, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useSearchParams } from '@solidjs/router';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import type { AuthFormState } from '@agent-harbor/platform-contract/viewmodel/auth-vm';

/**
 * Email-verification result view. Authentication is a platform feature, so the
 * default route export wraps this in a `PlatformOnly` guard — in local/OSS mode
 * it renders the UpgradeCTA and the verification fetch never fires (the inner
 * component, with its `onMount` request, is only mounted when auth is enabled).
 */
function VerifyEmailContent() {
  const [searchParams] = useSearchParams();

  const [state, setState] = createSignal<AuthFormState>('idle');
  const [message, setMessage] = createSignal('');

  onMount(async () => {
    const token = searchParams['token'];
    if (!token) {
      setState('error');
      setMessage('No verification token found. Please check your email link.');
      return;
    }

    setState('submitting');
    try {
      const response = await fetch('/api/v1/auth/verify-email', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      });

      if (!response.ok) {
        const data = await response.json().catch(() => ({}));
        throw new Error((data as { message?: string }).message || 'Verification failed');
      }

      setState('success');
      setMessage('Your email has been verified successfully!');
    } catch (err: unknown) {
      setState('error');
      setMessage(
        err instanceof Error ? err.message : 'Verification failed. The link may have expired.',
      );
    }
  });

  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">Email Verification</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-bdr bg-surface-card p-8 text-center">
            <Show when={state() === 'idle' || state() === 'submitting'}>
              <div class="flex flex-col items-center gap-3">
                <div class="h-8 w-8 animate-spin rounded-full border-2 border-brand-primary border-t-transparent" />
                <p class="font-mono text-sm text-secondary">Verifying your email...</p>
              </div>
            </Show>

            <Show when={state() === 'success'}>
              <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-sm text-status-success">
                {message()}
              </div>
              <p class="mt-4">
                <A
                  href="/auth/login"
                  class="font-mono text-sm text-brand-primary hover:text-brand-hover"
                >
                  Sign in to your account
                </A>
              </p>
            </Show>

            <Show when={state() === 'error'}>
              <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                {message()}
              </div>
              <p class="mt-4">
                <A
                  href="/auth/login"
                  class="font-mono text-sm text-brand-primary hover:text-brand-hover"
                >
                  Back to Sign In
                </A>
              </p>
            </Show>
          </div>
        </div>
    </div>
  );
}

export default function VerifyEmailRoute() {
  return (
    <>
      <Title>Email Verification - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <VerifyEmailContent />
      </PlatformOnly>
    </>
  );
}
