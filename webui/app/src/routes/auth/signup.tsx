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
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  validateSignUpForm,
  getPasswordStrength,
  type AuthFormState,
  type SignUpFormData,
} from '@agent-harbor/platform-contract/viewmodel/auth-vm';

/**
 * The interactive registration form. Authentication is a platform feature, so
 * the default route export wraps this in a `PlatformOnly` guard — in local/OSS
 * mode it renders the UpgradeCTA instead of the form.
 */
function SignUpForm() {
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
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">Create your account</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-bdr bg-surface-card p-8">
            <Show when={formState() === 'success'}>
              <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-sm text-status-success">
                {successMessage()}
              </div>
              <p class="mt-4 text-center font-mono text-sm text-secondary">
                <A href="/auth/login" class="text-brand-primary hover:text-brand-hover">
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
                  <label for="name" class="mb-1.5 block font-mono text-sm text-primary">
                    Name
                  </label>
                  <input
                    id="name"
                    type="text"
                    value={name()}
                    onInput={e => setName(e.currentTarget.value)}
                    placeholder="Your name"
                    class="w-full rounded-md border border-bdr bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  />
                  <Show when={errors()['name']}>
                    <p class="mt-1 text-xs text-status-error">{errors()['name']}</p>
                  </Show>
                </div>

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
                  <label for="password" class="mb-1.5 block font-mono text-sm text-primary">
                    Password
                  </label>
                  <input
                    id="password"
                    type="password"
                    value={password()}
                    onInput={e => setPassword(e.currentTarget.value)}
                    placeholder="Min. 8 characters"
                    class="w-full rounded-md border border-bdr bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  />
                  <Show when={password()}>
                    <div class="mt-2">
                      <div class="h-1 w-full rounded-full bg-surface-hover">
                        <div
                          class={`h-1 rounded-full transition-all ${strengthColor()} ${strengthWidth()}`}
                        />
                      </div>
                      <p class="mt-1 text-xs text-muted">
                        Strength: <span class="capitalize">{strengthLabel()}</span>
                      </p>
                    </div>
                  </Show>
                  <Show when={errors()['password']}>
                    <p class="mt-1 text-xs text-status-error">{errors()['password']}</p>
                  </Show>
                </div>

                <div>
                  <label for="confirmPassword" class="mb-1.5 block font-mono text-sm text-primary">
                    Confirm Password
                  </label>
                  <input
                    id="confirmPassword"
                    type="password"
                    value={confirmPassword()}
                    onInput={e => setConfirmPassword(e.currentTarget.value)}
                    placeholder="Re-enter password"
                    class="w-full rounded-md border border-bdr bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  />
                  <Show when={errors()['confirmPassword']}>
                    <p class="mt-1 text-xs text-status-error">{errors()['confirmPassword']}</p>
                  </Show>
                </div>

                <div class="flex items-start gap-2">
                  <input
                    id="acceptTerms"
                    type="checkbox"
                    checked={acceptTerms()}
                    onChange={e => setAcceptTerms(e.currentTarget.checked)}
                    class="mt-1 h-4 w-4 rounded border-bdr bg-surface-overlay text-brand-primary focus:ring-brand-primary"
                  />
                  <label for="acceptTerms" class="font-mono text-xs text-secondary">
                    I agree to the Terms of Service and Privacy Policy
                  </label>
                </div>
                <Show when={errors()['acceptTerms']}>
                  <p class="text-xs text-status-error">{errors()['acceptTerms']}</p>
                </Show>

                <button
                  type="submit"
                  disabled={formState() === 'submitting'}
                  class="w-full rounded-md bg-brand-primary px-4 py-2.5 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                >
                  {formState() === 'submitting' ? 'Creating account...' : 'Create Account'}
                </button>
              </form>

              <p class="mt-6 text-center font-mono text-sm text-secondary">
                Already have an account?{' '}
                <A href="/auth/login" class="text-brand-primary hover:text-brand-hover">
                  Sign in
                </A>
              </p>
            </Show>
          </div>
        </div>
    </div>
  );
}

export default function SignUpRoute() {
  return (
    <>
      <Title>Sign Up - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <SignUpForm />
      </PlatformOnly>
    </>
  );
}
