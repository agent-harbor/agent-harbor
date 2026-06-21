/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign In Page
 *
 * Email + password login form with OAuth placeholders.
 * Calls apiClient.signin(), allowing the server to set the hosted session cookie,
 * and redirects to dashboard.
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useNavigate } from '@solidjs/router';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  validateSignInForm,
  type AuthFormState,
} from '@agent-harbor/platform-contract/viewmodel/auth-vm';

/**
 * The interactive sign-in form. Authentication is a platform feature, so the
 * default route export wraps this in a `PlatformOnly` guard — in local/OSS mode
 * (capabilities.auth === false) the route renders the UpgradeCTA instead of the
 * form (milestone test `e2e_local_mode_auth_cta`).
 */
function LoginForm() {
  const navigate = useNavigate();

  const [email, setEmail] = createSignal('');
  const [password, setPassword] = createSignal('');
  const [errors, setErrors] = createSignal<Record<string, string>>({});
  const [formState, setFormState] = createSignal<AuthFormState>('idle');
  const [serverError, setServerError] = createSignal('');

  async function handleSubmit(e: Event) {
    e.preventDefault();
    setServerError('');

    const validationErrors = validateSignInForm({
      email: email(),
      password: password(),
    });
    setErrors(validationErrors);
    if (Object.keys(validationErrors).length > 0) return;

    setFormState('submitting');
    try {
      await apiClient.signin({ email: email(), password: password() });
      setFormState('success');
      navigate('/', { replace: true });
    } catch (err: unknown) {
      setFormState('error');
      setServerError(err instanceof Error ? err.message : 'Sign in failed. Please try again.');
    }
  }

  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">Sign in to your account</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-bdr bg-surface-card p-8">
            {/* OAuth placeholder buttons */}
            <div class="mb-6 space-y-3">
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-bdr bg-surface-overlay px-4 py-2.5 font-mono text-sm text-secondary opacity-60"
              >
                Continue with GitHub
              </button>
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-bdr bg-surface-overlay px-4 py-2.5 font-mono text-sm text-secondary opacity-60"
              >
                Continue with Google
              </button>
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-bdr bg-surface-overlay px-4 py-2.5 font-mono text-sm text-secondary opacity-60"
              >
                Continue with GitLab
              </button>
            </div>

            <div class="relative mb-6">
              <div class="absolute inset-0 flex items-center">
                <div class="w-full border-t border-bdr" />
              </div>
              <div class="relative flex justify-center text-xs">
                <span class="bg-surface-card px-2 text-muted">or</span>
              </div>
            </div>

            {/* Form */}
            <form onSubmit={handleSubmit} class="space-y-4">
              <Show when={serverError()}>
                <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                  {serverError()}
                </div>
              </Show>

              <div>
                <label for="email" class="mb-1.5 block font-mono text-sm text-primary">
                  Email
                </label>
                <input
                  id="email"
                  type="email"
                  value={email()}
                  onInput={e => setEmail(e.currentTarget.value)}
                  placeholder="you@example.com"
                  class="w-full rounded-md border border-bdr bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                />
                <Show when={errors()['email']}>
                  <p class="mt-1 text-xs text-status-error">{errors()['email']}</p>
                </Show>
              </div>

              <div>
                <div class="mb-1.5 flex items-center justify-between">
                  <label for="password" class="font-mono text-sm text-primary">
                    Password
                  </label>
                  <A
                    href="/auth/reset-password"
                    class="font-mono text-xs text-brand-primary hover:text-brand-hover"
                  >
                    Forgot password?
                  </A>
                </div>
                <input
                  id="password"
                  type="password"
                  value={password()}
                  onInput={e => setPassword(e.currentTarget.value)}
                  placeholder="********"
                  class="w-full rounded-md border border-bdr bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                />
                <Show when={errors()['password']}>
                  <p class="mt-1 text-xs text-status-error">{errors()['password']}</p>
                </Show>
              </div>

              <button
                type="submit"
                disabled={formState() === 'submitting'}
                class="w-full rounded-md bg-brand-primary px-4 py-2.5 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
              >
                {formState() === 'submitting' ? 'Signing in...' : 'Sign In'}
              </button>
            </form>

            <p class="mt-6 text-center font-mono text-sm text-secondary">
              Don't have an account?{' '}
              <A href="/auth/signup" class="text-brand-primary hover:text-brand-hover">
                Sign up
              </A>
            </p>
          </div>
        </div>
    </div>
  );
}

export default function LoginRoute() {
  return (
    <>
      <Title>Sign In - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <LoginForm />
      </PlatformOnly>
    </>
  );
}
