/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password Reset Page
 *
 * Two modes:
 * - No token: email input to request a reset link
 * - Token present (via ?token=...): new password + confirm form
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useSearchParams } from '@solidjs/router';
import { apiClient } from '~/lib/api';
import {
  validateEmail,
  validatePassword,
  type AuthFormState,
} from '@agent-harbor/platform/src/viewmodel/auth-vm';

export default function ResetPasswordRoute() {
  const [searchParams] = useSearchParams();

  const hasToken = () => !!searchParams['token'];

  // Request-reset mode
  const [email, setEmail] = createSignal('');
  const [emailError, setEmailError] = createSignal('');
  const [requestState, setRequestState] = createSignal<AuthFormState>('idle');
  const [requestMessage, setRequestMessage] = createSignal('');

  // Confirm-reset mode
  const [newPassword, setNewPassword] = createSignal('');
  const [confirmPassword, setConfirmPassword] = createSignal('');
  const [passwordError, setPasswordError] = createSignal('');
  const [confirmError, setConfirmError] = createSignal('');
  const [confirmState, setConfirmState] = createSignal<AuthFormState>('idle');
  const [confirmMessage, setConfirmMessage] = createSignal('');
  const [serverError, setServerError] = createSignal('');

  async function handleRequestReset(e: Event) {
    e.preventDefault();
    setServerError('');

    const err = validateEmail(email());
    setEmailError(err || '');
    if (err) return;

    setRequestState('submitting');
    try {
      const res = await apiClient.resetPassword({ email: email() });
      setRequestState('success');
      setRequestMessage(
        res.message || 'If an account exists with that email, a reset link has been sent.',
      );
    } catch (err: unknown) {
      setRequestState('error');
      setServerError(err instanceof Error ? err.message : 'Request failed. Please try again.');
    }
  }

  async function handleConfirmReset(e: Event) {
    e.preventDefault();
    setServerError('');

    const pwErr = validatePassword(newPassword());
    setPasswordError(pwErr || '');
    if (pwErr) return;

    if (newPassword() !== confirmPassword()) {
      setConfirmError('Passwords do not match');
      return;
    }
    setConfirmError('');

    setConfirmState('submitting');
    try {
      const res = await apiClient.confirmResetPassword({
        token: searchParams['token'] as string,
        newPassword: newPassword(),
      });
      setConfirmState('success');
      setConfirmMessage(res.message || 'Password has been reset successfully.');
    } catch (err: unknown) {
      setConfirmState('error');
      setServerError(
        err instanceof Error ? err.message : 'Reset failed. The link may have expired.',
      );
    }
  }

  return (
    <>
      <Title>Password Reset - Agent Harbor</Title>
      <div class="flex min-h-screen items-center justify-center bg-gray-950 px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-cyan-400">Agent Harbor</h1>
            <p class="mt-2 text-sm text-gray-400">
              {hasToken() ? 'Set a new password' : 'Reset your password'}
            </p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-8">
            <Show when={serverError()}>
              <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
                {serverError()}
              </div>
            </Show>

            {/* Request reset form (no token) */}
            <Show when={!hasToken()}>
              <Show
                when={requestState() !== 'success'}
                fallback={
                  <div>
                    <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-sm text-green-400">
                      {requestMessage()}
                    </div>
                    <p class="mt-4 text-center font-mono text-sm text-gray-400">
                      <A href="/auth/login" class="text-cyan-400 hover:text-cyan-300">
                        Back to Sign In
                      </A>
                    </p>
                  </div>
                }
              >
                <form onSubmit={handleRequestReset} class="space-y-4">
                  <p class="text-sm text-gray-400">
                    Enter your email address and we'll send you a link to reset your password.
                  </p>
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
                    <Show when={emailError()}>
                      <p class="mt-1 text-xs text-red-400">{emailError()}</p>
                    </Show>
                  </div>
                  <button
                    type="submit"
                    disabled={requestState() === 'submitting'}
                    class="w-full rounded-md bg-cyan-600 px-4 py-2.5 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
                  >
                    {requestState() === 'submitting' ? 'Sending...' : 'Send Reset Link'}
                  </button>
                </form>
                <p class="mt-6 text-center font-mono text-sm text-gray-400">
                  <A href="/auth/login" class="text-cyan-400 hover:text-cyan-300">
                    Back to Sign In
                  </A>
                </p>
              </Show>
            </Show>

            {/* Confirm reset form (with token) */}
            <Show when={hasToken()}>
              <Show
                when={confirmState() !== 'success'}
                fallback={
                  <div>
                    <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-sm text-green-400">
                      {confirmMessage()}
                    </div>
                    <p class="mt-4 text-center">
                      <A
                        href="/auth/login"
                        class="font-mono text-sm text-cyan-400 hover:text-cyan-300"
                      >
                        Sign in with your new password
                      </A>
                    </p>
                  </div>
                }
              >
                <form onSubmit={handleConfirmReset} class="space-y-4">
                  <div>
                    <label for="newPassword" class="mb-1.5 block font-mono text-sm text-gray-200">
                      New Password
                    </label>
                    <input
                      id="newPassword"
                      type="password"
                      value={newPassword()}
                      onInput={e => setNewPassword(e.currentTarget.value)}
                      placeholder="Min. 8 characters"
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                    />
                    <Show when={passwordError()}>
                      <p class="mt-1 text-xs text-red-400">{passwordError()}</p>
                    </Show>
                  </div>
                  <div>
                    <label
                      for="confirmPassword"
                      class="mb-1.5 block font-mono text-sm text-gray-200"
                    >
                      Confirm Password
                    </label>
                    <input
                      id="confirmPassword"
                      type="password"
                      value={confirmPassword()}
                      onInput={e => setConfirmPassword(e.currentTarget.value)}
                      placeholder="Re-enter password"
                      class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                    />
                    <Show when={confirmError()}>
                      <p class="mt-1 text-xs text-red-400">{confirmError()}</p>
                    </Show>
                  </div>
                  <button
                    type="submit"
                    disabled={confirmState() === 'submitting'}
                    class="w-full rounded-md bg-cyan-600 px-4 py-2.5 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
                  >
                    {confirmState() === 'submitting' ? 'Resetting...' : 'Reset Password'}
                  </button>
                </form>
              </Show>
            </Show>
          </div>
        </div>
      </div>
    </>
  );
}
