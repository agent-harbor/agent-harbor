/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Email Verification page.
 *
 * The route component reads ?token= from the URL and calls
 * POST /api/v1/auth/verify-email. Stories use MemoryRouter to
 * provide search params and mock fetch() for the API call.
 *
 * States covered:
 * - Loading: spinner while verification is in progress
 * - Success: email verified successfully
 * - Error: verification failed (expired token)
 * - MissingToken: no token in URL
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import VerifyEmailRoute from '../../routes/auth/verify-email';
import { PlatformProvider } from '../../contexts/PlatformContext';

// =============================================================================
// Helpers
// =============================================================================

/** Create a MemoryHistory pre-seeded at the given path. */
function historyAt(path: string) {
  const h = createMemoryHistory();
  h.set({ value: path, scroll: false, replace: true });
  return h;
}

/**
 * Auth-enabled capabilities payload. The auth route shells are gated behind
 * `PlatformOnly feature="auth"`, so these stories run with a PlatformProvider
 * whose /api/v1/platform/capabilities response enables auth (the commercial
 * rendering path). The local-mode degradation is covered by the unit tests.
 */
const AUTH_ENABLED_CAPABILITIES = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: true,
};

/**
 * Decorator that provides a MemoryRouter at a given URL and mocks fetch()
 * for the verify-email endpoint.
 */
function withVerifyEmail(opts: {
  path?: string;
  fetchResponse?: { ok: boolean; status?: number; body?: unknown };
}) {
  return (_Story: () => any) => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/api/v1/platform/capabilities')) {
        return new Response(JSON.stringify(AUTH_ENABLED_CAPABILITIES), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.includes('/api/v1/auth/verify-email')) {
        if (opts.fetchResponse) {
          return new Response(JSON.stringify(opts.fetchResponse.body ?? {}), {
            status: opts.fetchResponse.status ?? (opts.fetchResponse.ok ? 200 : 400),
            headers: { 'Content-Type': 'application/json' },
          });
        }
        // Never resolve -- stays in loading state
        return new Promise<Response>(() => {});
      }
      return originalFetch(input, init);
    };

    const url = opts.path ?? '/auth/verify-email';

    return (
      <PlatformProvider>
        <MemoryRouter history={historyAt(url)}>
          <Route path="*" component={VerifyEmailRoute} />
        </MemoryRouter>
      </PlatformProvider>
    );
  };
}

// =============================================================================
// Meta
// =============================================================================

const PageComponent = () => null;

export default {
  title: 'Pages/Auth/VerifyEmail',
  component: PageComponent,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PageComponent>;

type Story = StoryObj<typeof PageComponent>;

// =============================================================================
// Stories
// =============================================================================

/** Loading state: token present, verification in progress (fetch never resolves). */
export const Loading: Story = {
  decorators: [
    withVerifyEmail({
      path: '/auth/verify-email?token=abc123',
    }),
  ],
};

/** Success state: token verified successfully. */
export const Success: Story = {
  decorators: [
    withVerifyEmail({
      path: '/auth/verify-email?token=valid-token-123',
      fetchResponse: { ok: true, body: { message: 'Email verified' } },
    }),
  ],
};

/** Error state: verification failed (e.g., expired token). */
export const Error: Story = {
  decorators: [
    withVerifyEmail({
      path: '/auth/verify-email?token=expired-token',
      fetchResponse: {
        ok: false,
        status: 400,
        body: {
          title: 'Verification token has expired. Please request a new verification email.',
          status: 400,
        },
      },
    }),
  ],
};

/** Missing token: no ?token= in the URL. */
export const MissingToken: Story = {
  decorators: [
    withVerifyEmail({
      path: '/auth/verify-email',
    }),
  ],
};
