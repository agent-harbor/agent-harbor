/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial auth page components.
 *
 * Authentication is a platform (commercial) feature. The open-dashboard route
 * shells render these pages ONLY when the `auth` capability is enabled
 * (`PlatformOnly feature="auth"`); in local/OSS mode the shell shows the
 * UpgradeCTA instead and these components are never mounted. They therefore
 * exist purely to keep the `@agent-harbor/platform-contract/auth` import seam
 * resolvable when the private `platform/` submodule is absent (so the dashboard
 * builds in the ABSENT matrix configuration).
 *
 * They are genuine, non-throwing components: if one ever did render, it shows a
 * clear "authentication is available on Agent Harbor Cloud" notice rather than
 * crashing. When the submodule IS present, the bundler aliases this subpath to
 * the real implementations in `platform/src/auth/`.
 */

import type { JSX } from 'solid-js';

/** A structural slice of the rest-client used by the real auth pages. */
export interface AuthApi {
  signup(data: {
    email: string;
    password: string;
    name: string;
  }): Promise<{ message: string; userId?: string }>;
  signinBrowser(data: {
    email: string;
    password: string;
  }): Promise<{ user: { id: string; email: string; name: string | null } }>;
  resetPassword(data: { email: string }): Promise<{ message: string }>;
  confirmResetPassword(data: { token: string; newPassword: string }): Promise<{ message: string }>;
  verifyEmail(token: string): Promise<{ message: string }>;
  acceptInvitation(token: string): Promise<{ message: string; orgId?: string }>;
}

/** Mirrors the commercial `AuthPageProps` so the seam is type-compatible. */
export interface AuthPageProps {
  api: AuthApi;
  navigate: (path: string, opts?: { replace?: boolean }) => void;
  getParam?: (key: string) => string | undefined;
  apiBase?: string;
  externalNavigate?: (url: string) => void;
}

function Notice(): JSX.Element {
  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Hosted authentication is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

// All auth pages share the same OSS fallback notice.
export function LoginPage(_props: AuthPageProps): JSX.Element {
  return <Notice />;
}
export function SignupPage(_props: AuthPageProps): JSX.Element {
  return <Notice />;
}
export function ResetPasswordPage(_props: AuthPageProps): JSX.Element {
  return <Notice />;
}
export function VerifyEmailPage(_props: AuthPageProps): JSX.Element {
  return <Notice />;
}
export function InviteAcceptPage(_props: AuthPageProps): JSX.Element {
  return <Notice />;
}
