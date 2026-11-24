/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Accept Invitation page.
 *
 * The route component reads :token from the URL path; Accept calls
 * POST /api/v1/auth/invite/:token/accept. Stories use MemoryRouter to
 * provide route params and mock fetch() for the API call; the play functions
 * press Accept.
 *
 * States covered:
 * - ValidInvitation: the invitation, ready to accept
 * - Loading: the acceptance in flight (the request never resolves)
 * - ExpiredInvitation: the server refuses an expired invitation
 * - InvalidLink: no token in URL: an error and no Accept
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import AcceptInviteRoute from '../../routes/auth/invite/[token]';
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
 * Decorator that provides a MemoryRouter with a :token route param
 * and mocks fetch() for the invitations endpoint.
 */
function withInvite(opts: {
  token?: string;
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
      if (url.includes('/api/v1/auth/invite/')) {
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

    if (!opts.token) {
      // No token => wildcard route, useParams() won't have token
      return (
        <PlatformProvider>
          <MemoryRouter>
            <Route path="*" component={AcceptInviteRoute} />
          </MemoryRouter>
        </PlatformProvider>
      );
    }

    return (
      <PlatformProvider>
        <MemoryRouter history={historyAt(`/auth/invite/${opts.token}`)}>
          <Route path="/auth/invite/:token" component={AcceptInviteRoute} />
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
  title: 'Pages/Auth/InviteAccept',
  component: PageComponent,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PageComponent>;

type Story = StoryObj<typeof PageComponent>;

// =============================================================================
// Stories
// =============================================================================

/** Press Accept once the page has rendered. */
async function pressAccept({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Accept invitation' }));
}

/** A valid invitation, ready to accept. */
export const ValidInvitation: Story = {
  decorators: [
    withInvite({
      token: 'invite-abc-123',
      fetchResponse: { ok: true, body: { message: 'Invitation accepted.' } },
    }),
  ],
};

/** Accepting: the play function presses Accept; the request never resolves. */
export const Loading: Story = {
  play: pressAccept,
  decorators: [
    withInvite({
      token: 'invite-loading',
    }),
  ],
};

/** Expired invitation: the play function presses Accept and the server refuses it. */
export const ExpiredInvitation: Story = {
  play: async context => {
    await pressAccept(context);
    await within(context.canvasElement).findByText(/has expired/i);
  },
  decorators: [
    withInvite({
      token: 'invite-expired',
      fetchResponse: {
        ok: false,
        status: 410,
        body: {
          title:
            'This invitation has expired. Please ask the organization admin to send a new one.',
          status: 410,
        },
      },
    }),
  ],
};

/** Invalid link: no token in URL path. */
export const InvalidLink: Story = {
  decorators: [withInvite({})],
};
