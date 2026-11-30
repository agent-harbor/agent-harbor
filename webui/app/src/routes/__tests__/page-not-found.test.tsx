/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page for an address that names no WebUI page (`specs/WebUI-PRD.md`,
 * "Addresses that name no page"; agent-harbor#664): it leads to the home page
 * (`/`, the new-conversation page), to the dashboard (`/dashboard`) and, once the server has said which sign-in it offers, to that sign-in.
 *
 * The real `PlatformProvider` decides the sign-in from the capabilities the
 * server reports. Mocks, justified: `fetch` answers those two platform reads
 * as a local daemon or hub and as a hosted deployment would (the real
 * routing of an unknown path on a real hub is covered by
 * `webui/e2e-tests/webui-term/test_hub_webui_drives_fleet_session.spec.ts`);
 * the router's `A` and `@solidjs/meta` would need a mounted router this unit
 * does not exercise.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { PlatformProvider, type PlatformCapabilities } from '~/contexts/PlatformContext';

vi.mock('@solidjs/router', () => ({
  A: (props: { children?: JSX.Element; href?: string }) => (
    <a href={props.href}>{props.children}</a>
  ),
}));

vi.mock('@solidjs/meta', () => ({
  Title: (props: { children?: JSX.Element }) => <title>{props.children}</title>,
}));

import PageNotFoundRoute from '../[...404]';

const LOCAL: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

const HOSTED: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: true,
};

/** Answer the capabilities read with `capabilities` (or `status`), and nobody signed in. */
function serve(answer: { capabilities?: PlatformCapabilities; status?: number }) {
  let release: () => void = () => {};
  const held = new Promise<void>(resolve => (release = resolve));
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = input.toString();
      if (url === '/api/v1/platform/capabilities') {
        await held;
        return new Response(JSON.stringify(answer.capabilities ?? {}), {
          status: answer.status ?? 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url === '/api/v1/user/me') {
        return new Response('{}', { status: 401 });
      }
      throw new Error(`Unexpected fetch to ${url}`);
    }),
  );
  return release;
}

function links(): Array<string | null> {
  return [...screen.getByTestId('page-not-found').querySelectorAll('a')].map(link =>
    link.getAttribute('href'),
  );
}

function renderPage() {
  render(() => (
    <PlatformProvider>
      <PageNotFoundRoute />
    </PlatformProvider>
  ));
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('an address that names no page', () => {
  it('leads home, to the dashboard and to the password form on a single-user daemon or hub', async () => {
    serve({ capabilities: LOCAL })();
    renderPage();
    await waitFor(() => expect(links()).toEqual(['/', '/dashboard', '/auth/password']));
  });

  it('leads to the hosted login where hosted sign-in is on', async () => {
    serve({ capabilities: HOSTED })();
    renderPage();
    await waitFor(() => expect(links()).toEqual(['/', '/dashboard', '/auth/login']));
  });

  it('leads to the hosted login when the capabilities read is refused', async () => {
    serve({ status: 401 })();
    renderPage();
    await waitFor(() => expect(links()).toEqual(['/', '/dashboard', '/auth/login']));
  });

  it('offers no sign-in until the server has said which one applies', async () => {
    const release = serve({ capabilities: HOSTED });
    renderPage();
    // The defaults read as local mode; a link now could be the wrong one.
    expect(links()).toEqual(['/', '/dashboard']);
    release();
    await waitFor(() => expect(links()).toEqual(['/', '/dashboard', '/auth/login']));
  });
});
