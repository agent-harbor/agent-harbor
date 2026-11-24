/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Device Verification (`/device` approval) page.
 *
 * The route reads ?user_code= (and optional ?device_name=/?fingerprint=) from
 * the URL and, on Approve/Deny, POSTs to POST /api/v1/auth/device/{approve,deny}.
 * Stories use MemoryRouter to provide search params and mock fetch() so the
 * Approve button drives the page into the success / expired states.
 *
 * States covered:
 * - Default: idle, code pre-filled, device consent panel shown.
 * - Approved: clicking Approve succeeds (fetch returns 200).
 * - Expired: clicking Approve fails with 404 -> expired copy.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import DeviceVerificationRoute from '../../routes/auth/device';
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
 * Decorator that provides a MemoryRouter at a given URL and mocks fetch() for
 * the device approve/deny endpoints.
 */
function withDeviceVerification(opts: {
  path?: string;
  fetchResponse?: { ok: boolean; status?: number; body?: unknown };
}) {
  return (_Story: () => any) => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/api/v1/platform/capabilities')) {
        return new Response(JSON.stringify(AUTH_ENABLED_CAPABILITIES), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.includes('/api/v1/auth/device/')) {
        if (opts.fetchResponse) {
          return new Response(JSON.stringify(opts.fetchResponse.body ?? {}), {
            status: opts.fetchResponse.status ?? (opts.fetchResponse.ok ? 200 : 400),
            headers: { 'Content-Type': 'application/json' },
          });
        }
        // Never resolve -- the Approve button stays in its working state.
        return new Promise<Response>(() => {});
      }
      return originalFetch(input, init);
    }) as typeof fetch;

    const url =
      opts.path ??
      '/auth/device?user_code=BCDF-GHJK&device_name=ci-runner-7&fingerprint=SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08';

    return (
      <PlatformProvider>
        <MemoryRouter history={historyAt(url)}>
          <Route path="*" component={DeviceVerificationRoute} />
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
  title: 'Pages/Auth/DeviceVerification',
  component: PageComponent,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PageComponent>;

type Story = StoryObj<typeof PageComponent>;

// =============================================================================
// Stories
// =============================================================================

/** Default idle state: code pre-filled, device consent panel shown. */
export const Default: Story = {
  decorators: [
    withDeviceVerification({
      path: '/auth/device?user_code=BCDF-GHJK&device_name=ci-runner-7&fingerprint=SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08',
    }),
  ],
};

/** Press Approve once the page has rendered. */
async function pressApprove({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Approve' }));
}

/** Approved state: the play function presses Approve, which succeeds. */
export const Approved: Story = {
  play: async context => {
    await pressApprove(context);
    await within(context.canvasElement).findByRole('link', { name: 'Back to dashboard' });
  },
  decorators: [
    withDeviceVerification({
      path: '/auth/device?user_code=BCDF-GHJK&device_name=ci-runner-7',
      fetchResponse: { ok: true, body: { message: 'Device approved' } },
    }),
  ],
};

/** Expired state: the play function presses Approve, which fails with 404 (no pending authorization). */
export const Expired: Story = {
  play: async context => {
    await pressApprove(context);
    await within(context.canvasElement).findByText(/expired or was already used/i);
  },
  decorators: [
    withDeviceVerification({
      path: '/auth/device?user_code=BCDF-GHJK&device_name=ci-runner-7',
      fetchResponse: {
        ok: false,
        status: 404,
        body: {
          error: 'not_found',
          error_description: 'No pending device authorization matches that code',
        },
      },
    }),
  ],
};
