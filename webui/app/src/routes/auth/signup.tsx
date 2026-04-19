/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign Up Page
 *
 * Full registration form: name, email, password, confirm password, accept terms.
 * Includes OAuth placeholders and password strength indicator.
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';
import { apiClient } from '~/lib/api';
import {
  validateSignUpForm,
  getPasswordStrength,
  type AuthFormState,
  type SignUpFormData,
} from '@agent-harbor/platform/src/viewmodel/auth-vm';

export default function SignUpRoute() {
  const [name, setName] = createSignal('');
  const [email, setEmail] = createSignal('');
  const [password, setPassword] = createSignal('');
  const [confirmPassword, setConfirmPassword] = createSignal('');
  const [acceptTerms, setAcceptTerms] = createSignal(false);
  const [errors, setErrors] = createSignal<Record<string, string>>({});
  const [formState, setFormState] = createSignal<AuthFormState>('idle');
  const [serverError, setServerError] = createSignal('');
  const [successMessage, setSuccessMessage] = createSignal('');

  const strengthLabel = () => {
    const p = password();
    if (!p) return null;
    return getPasswordStrength(p);
  };

  const strengthColor = () => {
    const s = strengthLabel();
    if (s === 'strong') return 'bg-green-500';
    if (s === 'fair') return 'bg-yellow-500';
    return 'bg-red-500';
  };

  const strengthWidth = () => {
    const s = strengthLabel();
    if (s === 'strong') return 'w-full';
    if (s === 'fair') return 'w-2/3';
    return 'w-1/3';
  };

  async function handleSubmit(e: Event) {
    e.preventDefault();
    setServerError('');
    setSuccessMessage('');

    const formData: SignUpFormData = {
      email: email(),
      name: name(),
      password: password(),
      confirmPassword: confirmPassword(),
      acceptTerms: acceptTerms(),
    };

    const validationErrors = validateSignUpForm(formData);
    setErrors(validationErrors);
    if (Object.keys(validationErrors).length > 0) return;

    setFormState('submitting');
    try {
      const res = await apiClient.signup({
        email: email(),
        password: password(),
        name: name(),
      });
      setFormState('success');
      setSuccessMessage(res.message || 'Account created! Please check your email to verify.');
    } catch (err: unknown) {
      setFormState('error');
      setServerError(err instanceof Error ? err.message : 'Sign up failed. Please try again.');
    }
  }

  return (
    <>
      <Title>Sign Up - Agent Harbor</Title>
      <div class="flex min-h-screen items-center justify-center bg-gray-950 px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-cyan-400">Agent Harbor</h1>
            <p class="mt-2 text-sm text-gray-400">Create your account</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-8">
            <Show when={formState() === 'success'}>
              <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-sm text-green-400">
                {successMessage()}
              </div>
              <p class="mt-4 text-center font-mono text-sm text-gray-400">
                <A href="/auth/login" class="text-cyan-400 hover:text-cyan-300">
                  Go to Sign In
                </A>
              </p>
            </Show>

            <Show when={formState() !== 'success'}>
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
                  <label for="name" class="mb-1.5 block font-mono text-sm text-gray-200">
                    Name
                  </label>
                  <input
                    id="name"
                    type="text"
                    value={name()}
                    onInput={e => setName(e.currentTarget.value)}
                    placeholder="Your name"
                    class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                  />
                  <Show when={errors()['name']}>
                    <p class="mt-1 text-xs text-red-400">{errors()['name']}</p>
                  </Show>
                </div>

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
                  <label for="password" class="mb-1.5 block font-mono text-sm text-gray-200">
                    Password
                  </label>
                  <input
                    id="password"
                    type="password"
                    value={password()}
                    onInput={e => setPassword(e.currentTarget.value)}
                    placeholder="Min. 8 characters"
                    class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                  />
                  <Show when={password()}>
                    <div class="mt-2">
                      <div class="h-1 w-full rounded-full bg-gray-800">
                        <div
                          class={`h-1 rounded-full transition-all ${strengthColor()} ${strengthWidth()}`}
                        />
                      </div>
                      <p class="mt-1 text-xs text-gray-500">
                        Strength: <span class="capitalize">{strengthLabel()}</span>
                      </p>
                    </div>
                  </Show>
                  <Show when={errors()['password']}>
                    <p class="mt-1 text-xs text-red-400">{errors()['password']}</p>
                  </Show>
                </div>

                <div>
                  <label for="confirmPassword" class="mb-1.5 block font-mono text-sm text-gray-200">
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
                  <Show when={errors()['confirmPassword']}>
                    <p class="mt-1 text-xs text-red-400">{errors()['confirmPassword']}</p>
                  </Show>
                </div>

                <div class="flex items-start gap-2">
                  <input
                    id="acceptTerms"
                    type="checkbox"
                    checked={acceptTerms()}
                    onChange={e => setAcceptTerms(e.currentTarget.checked)}
                    class="mt-1 h-4 w-4 rounded border-gray-700 bg-gray-900 text-cyan-400 focus:ring-cyan-400"
                  />
                  <label for="acceptTerms" class="font-mono text-xs text-gray-400">
                    I agree to the Terms of Service and Privacy Policy
                  </label>
                </div>
                <Show when={errors()['acceptTerms']}>
                  <p class="text-xs text-red-400">{errors()['acceptTerms']}</p>
                </Show>

                <button
                  type="submit"
                  disabled={formState() === 'submitting'}
                  class="w-full rounded-md bg-cyan-600 px-4 py-2.5 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
                >
                  {formState() === 'submitting' ? 'Creating account...' : 'Create Account'}
                </button>
              </form>

              <p class="mt-6 text-center font-mono text-sm text-gray-400">
                Already have an account?{' '}
                <A href="/auth/login" class="text-cyan-400 hover:text-cyan-300">
                  Sign in
                </A>
              </p>
            </Show>
          </div>
        </div>
      </div>
    </>
  );
}
