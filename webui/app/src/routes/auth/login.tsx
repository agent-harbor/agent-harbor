/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign In Page
 *
 * Email + password login form with OAuth placeholders.
 * Calls apiClient.signin(), stores tokens, and redirects to dashboard.
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useNavigate } from '@solidjs/router';
import { apiClient } from '~/lib/api';
import {
  validateSignInForm,
  type AuthFormState,
} from '@agent-harbor/platform/src/viewmodel/auth-vm';

export default function LoginRoute() {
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
      const res = await apiClient.signin({ email: email(), password: password() });
      localStorage.setItem('accessToken', res.accessToken);
      localStorage.setItem('refreshToken', res.refreshToken);
      localStorage.setItem('user', JSON.stringify(res.user));
      setFormState('success');
      navigate('/', { replace: true });
    } catch (err: unknown) {
      setFormState('error');
      setServerError(err instanceof Error ? err.message : 'Sign in failed. Please try again.');
    }
  }

  return (
    <>
      <Title>Sign In - Agent Harbor</Title>
      <div class="flex min-h-screen items-center justify-center bg-gray-950 px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-cyan-400">Agent Harbor</h1>
            <p class="mt-2 text-sm text-gray-400">Sign in to your account</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-8">
            {/* OAuth placeholder buttons */}
            <div class="mb-6 space-y-3">
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-gray-700 bg-gray-900 px-4 py-2.5 font-mono text-sm text-gray-400 opacity-60"
              >
                Continue with GitHub
              </button>
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-gray-700 bg-gray-900 px-4 py-2.5 font-mono text-sm text-gray-400 opacity-60"
              >
                Continue with Google
              </button>
              <button
                type="button"
                disabled
                class="flex w-full items-center justify-center gap-2 rounded-md border border-gray-700 bg-gray-900 px-4 py-2.5 font-mono text-sm text-gray-400 opacity-60"
              >
                Continue with GitLab
              </button>
            </div>

            <div class="relative mb-6">
              <div class="absolute inset-0 flex items-center">
                <div class="w-full border-t border-gray-700" />
              </div>
              <div class="relative flex justify-center text-xs">
                <span class="bg-[#0d1117] px-2 text-gray-500">or</span>
              </div>
            </div>

            {/* Form */}
            <form onSubmit={handleSubmit} class="space-y-4">
              <Show when={serverError()}>
                <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
                  {serverError()}
                </div>
              </Show>

              <div>
                <label for="email" class="mb-1.5 block font-mono text-sm text-gray-200">
                  Email
                </label>
                <input
                  id="email"
                  type="email"
                  value={email()}
                  onInput={e => setEmail(e.currentTarget.value)}
                  placeholder="you@example.com"
                  class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                />
                <Show when={errors()['email']}>
                  <p class="mt-1 text-xs text-red-400">{errors()['email']}</p>
                </Show>
              </div>

              <div>
                <div class="mb-1.5 flex items-center justify-between">
                  <label for="password" class="font-mono text-sm text-gray-200">
                    Password
                  </label>
                  <A
                    href="/auth/reset-password"
                    class="font-mono text-xs text-cyan-400 hover:text-cyan-300"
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
                  class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                />
                <Show when={errors()['password']}>
                  <p class="mt-1 text-xs text-red-400">{errors()['password']}</p>
                </Show>
              </div>

              <button
                type="submit"
                disabled={formState() === 'submitting'}
                class="w-full rounded-md bg-cyan-600 px-4 py-2.5 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
              >
                {formState() === 'submitting' ? 'Signing in...' : 'Sign In'}
              </button>
            </form>

            <p class="mt-6 text-center font-mono text-sm text-gray-400">
              Don't have an account?{' '}
              <A href="/auth/signup" class="text-cyan-400 hover:text-cyan-300">
                Sign up
              </A>
            </p>
          </div>
        </div>
      </div>
    </>
  );
}
