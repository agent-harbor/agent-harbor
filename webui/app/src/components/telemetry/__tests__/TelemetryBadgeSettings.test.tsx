/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Public Badge (Public-Telemetry-Badges M5): the form loads the
 * user's badge settings, saves the whole configuration, previews the saved
 * badge, copies the README snippet and hides or shows organizations.
 *
 * The real `TelemetryBadgeSettings` wiring, the real view model and the real
 * shared panel render here in jsdom. Mock justification:
 *
 * - The unit-test run has no Agent Harbor server. Most tests inject an
 *   in-memory client (the component's documented `client` seam) that answers
 *   with documents in the exact wire shape the server serves
 *   (`webui-shared/viewmodel/__fixtures__/telemetry-badge.ts`) and rejects with
 *   real `ApiClientError`s built from RFC 7807 problem responses, and records
 *   every PUT body so the test can check what would go over the wire.
 * - One test drives the real Settings page and the real WebUI client
 *   (`~/lib/api`, with its auth-aware transport) by stubbing the global
 *   `fetch`, so the tab and the client's HTTP exchange are covered too.
 * - jsdom has no clipboard, so the copy tests inject a recording clipboard
 *   (the component's `clipboard` seam), including one that refuses.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

import { ApiClientError } from '@agent-harbor/rest-client';
import type {
  TelemetryBadgeConfig,
  TelemetryBadgeConfigResponse,
} from '@agent-harbor/webui-shared/services/telemetry-badge-client';
import {
  enabledBadgeFixture,
  neverSavedBadgeFixture,
} from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-badge';
import { buildEmbedSnippet } from '@agent-harbor/webui-shared/viewmodel/telemetry-badge-vm';
import Settings from '../../../routes/(app)/settings';
import { TelemetryBadgeSettings, type BadgeClipboard } from '../TelemetryBadgeSettings';

const problemResponse = (status: number, detail: string) =>
  new Response(JSON.stringify({ type: 'about:blank', title: 'Problem', status, detail }), {
    status,
    headers: { 'Content-Type': 'application/problem+json' },
  });

/**
 * An in-memory badge settings server: GET answers `initial`; PUT answers the
 * stored form of the body (or `refuse`'s problem), with the revision bumped.
 */
function fakeClient(
  initial: TelemetryBadgeConfigResponse,
  refuse?: { status: number; detail: string },
) {
  let current = initial;
  const puts: TelemetryBadgeConfig[] = [];
  return {
    puts,
    getConfig: vi.fn(async () => current),
    putConfig: vi.fn(async (body: TelemetryBadgeConfig) => {
      puts.push(body);
      if (refuse)
        throw await ApiClientError.fromResponse(problemResponse(refuse.status, refuse.detail));
      current = {
        ...current,
        ...body,
        handle: body.handle?.toLowerCase() ?? null,
        revision: current.revision + 1,
        organizations: current.organizations.map(org => {
          const hidden = body.hidden_org_ids.includes(org.org_id);
          return { ...org, hidden, included: !hidden && !org.opted_out };
        }),
      };
      return current;
    }),
  };
}

function recordingClipboard(refusal?: Error): BadgeClipboard & { written: string[] } {
  const written: string[] = [];
  return {
    written,
    writeText: async (text: string) => {
      if (refusal) throw refusal;
      written.push(text);
    },
  };
}

function renderPanel(
  client: ReturnType<typeof fakeClient>,
  clipboard: BadgeClipboard | null = recordingClipboard(),
) {
  render(() => (
    <TelemetryBadgeSettings client={client} clipboard={clipboard} origin="http://localhost:3000" />
  ));
}

const checkbox = (testId: string) => screen.getByTestId(testId) as HTMLInputElement;

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('Settings → Public Badge', () => {
  it('renders the loaded configuration in the form', async () => {
    renderPanel(fakeClient(enabledBadgeFixture()));
    await screen.findByTestId('telemetry-badge-form');

    expect(checkbox('telemetry-badge-enabled').checked).toBe(true);
    expect((screen.getByTestId('telemetry-badge-handle') as HTMLInputElement).value).toBe('zah');
    expect((screen.getByTestId('telemetry-badge-window') as HTMLSelectElement).value).toBe('30d');
    expect((screen.getByTestId('telemetry-badge-theme') as HTMLSelectElement).value).toBe('light');
    expect(checkbox('telemetry-badge-forge-verified').checked).toBe(true);
    expect(checkbox('telemetry-badge-category-expose_token_counts').checked).toBe(true);
    expect(checkbox('telemetry-badge-category-expose_git_throughput').checked).toBe(true);
    expect(checkbox('telemetry-badge-category-expose_deep_research').checked).toBe(false);
    const categories = screen.getByTestId('telemetry-badge-categories');
    expect(within(categories).getAllByRole('checkbox')).toHaveLength(9);
    expect(
      screen.getByTestId('telemetry-badge-category-expose_token_breakdown-note').textContent,
    ).toContain('only when LLM token totals are also on');
  });

  it('a never-saved user sees everything off, no preview and no snippet', async () => {
    renderPanel(fakeClient(neverSavedBadgeFixture()));
    await screen.findByTestId('telemetry-badge-form');

    expect(checkbox('telemetry-badge-enabled').checked).toBe(false);
    const categories = within(screen.getByTestId('telemetry-badge-categories'));
    expect(categories.getAllByRole('checkbox').every(c => !(c as HTMLInputElement).checked)).toBe(
      true,
    );
    expect(screen.getByTestId('telemetry-badge-preview-disabled')).toBeTruthy();
    expect(screen.queryByTestId('telemetry-badge-preview-dark')).toBeNull();
    expect(screen.getByTestId('telemetry-badge-snippet-missing')).toBeTruthy();
    expect(screen.getByTestId('telemetry-badge-orgs-empty')).toBeTruthy();
  });

  it('Save sends the whole edited configuration once and adopts the answer', async () => {
    const client = fakeClient(neverSavedBadgeFixture());
    renderPanel(client);
    await screen.findByTestId('telemetry-badge-form');

    fireEvent.click(checkbox('telemetry-badge-enabled'));
    fireEvent.input(screen.getByTestId('telemetry-badge-handle'), { target: { value: 'Zah' } });
    const window = screen.getByTestId('telemetry-badge-window') as HTMLSelectElement;
    window.value = '90d';
    fireEvent.change(window);
    fireEvent.click(checkbox('telemetry-badge-category-expose_deep_research'));
    fireEvent.click(screen.getByTestId('telemetry-badge-save'));

    await screen.findByTestId('telemetry-badge-saved');
    expect(client.puts).toEqual([
      {
        enabled: true,
        handle: 'Zah',
        default_window: '90d',
        default_theme: 'dark',
        require_forge_verified_commits: false,
        visibility: {
          ...neverSavedBadgeFixture().visibility,
          expose_deep_research: true,
        },
        hidden_org_ids: [],
      },
    ]);
    // The draft is replaced by the server's stored (lowercased) answer.
    expect((screen.getByTestId('telemetry-badge-handle') as HTMLInputElement).value).toBe('zah');
    expect(screen.getByTestId('telemetry-badge-preview-dark').getAttribute('src')).toBe(
      '/badges/users/zah/telemetry.svg?theme=dark&window=90d&v=1',
    );
  });

  it('shows the server message of a 409 handle conflict and keeps the draft', async () => {
    const client = fakeClient(neverSavedBadgeFixture(), {
      status: 409,
      detail: 'telemetry badge handle "zah" is held by another user',
    });
    renderPanel(client);
    await screen.findByTestId('telemetry-badge-form');

    fireEvent.input(screen.getByTestId('telemetry-badge-handle'), { target: { value: 'zah' } });
    fireEvent.click(screen.getByTestId('telemetry-badge-save'));

    const error = await screen.findByTestId('telemetry-badge-save-error');
    expect(error.getAttribute('data-status')).toBe('409');
    expect(screen.getByTestId('telemetry-badge-save-error-message').textContent).toBe(
      'telemetry badge handle "zah" is held by another user',
    );
    expect((screen.getByTestId('telemetry-badge-handle') as HTMLInputElement).value).toBe('zah');
    expect(screen.queryByTestId('telemetry-badge-saved')).toBeNull();
    expect((screen.getByTestId('telemetry-badge-save') as HTMLButtonElement).disabled).toBe(false);
  });

  it('previews both themes of the saved badge with its window and revision', async () => {
    renderPanel(fakeClient(enabledBadgeFixture()));
    const dark = await screen.findByTestId('telemetry-badge-preview-dark');
    expect(dark.tagName).toBe('IMG');
    expect(dark.getAttribute('src')).toBe(
      '/badges/users/zah/telemetry.svg?theme=dark&window=30d&v=3',
    );
    expect(screen.getByTestId('telemetry-badge-preview-light').getAttribute('src')).toBe(
      '/badges/users/zah/telemetry.svg?theme=light&window=30d&v=3',
    );
  });

  it('previews the SAVED badge, not the unsaved draft', async () => {
    renderPanel(fakeClient(enabledBadgeFixture()));
    await screen.findByTestId('telemetry-badge-preview-dark');
    fireEvent.click(checkbox('telemetry-badge-enabled'));
    fireEvent.input(screen.getByTestId('telemetry-badge-handle'), { target: { value: 'other' } });
    expect(screen.getByTestId('telemetry-badge-preview-dark').getAttribute('src')).toContain(
      '/badges/users/zah/',
    );
  });

  it('copies the snippet of the saved handle and confirms it', async () => {
    const clipboard = recordingClipboard();
    renderPanel(fakeClient(enabledBadgeFixture()), clipboard);
    const snippet = await screen.findByTestId('telemetry-badge-snippet');
    const expected = buildEmbedSnippet('https://harbor.example.com', 'zah');
    expect(snippet.textContent).toBe(expected);

    fireEvent.click(screen.getByTestId('telemetry-badge-copy'));
    await screen.findByTestId('telemetry-badge-copied');
    expect(clipboard.written).toEqual([expected]);
  });

  it('falls back to the WebUI origin in the snippet when the server has no public origin', async () => {
    renderPanel(fakeClient({ ...enabledBadgeFixture(), public_origin: null }));
    const snippet = await screen.findByTestId('telemetry-badge-snippet');
    expect(snippet.textContent).toBe(buildEmbedSnippet('http://localhost:3000', 'zah'));
  });

  it('shows an error when the clipboard refuses or is unavailable', async () => {
    renderPanel(
      fakeClient(enabledBadgeFixture()),
      recordingClipboard(new Error('Document is not focused')),
    );
    await screen.findByTestId('telemetry-badge-snippet');
    fireEvent.click(screen.getByTestId('telemetry-badge-copy'));
    const error = await screen.findByTestId('telemetry-badge-copy-error');
    expect(error.textContent).toContain('refused clipboard access (Document is not focused)');
    expect(screen.queryByTestId('telemetry-badge-copied')).toBeNull();
    cleanup();

    renderPanel(fakeClient(enabledBadgeFixture()), null);
    await screen.findByTestId('telemetry-badge-snippet');
    fireEvent.click(screen.getByTestId('telemetry-badge-copy'));
    expect((await screen.findByTestId('telemetry-badge-copy-error')).textContent).toContain(
      'does not allow clipboard access',
    );
  });

  it('hides and shows organizations in the draft; an opted-out one cannot be shown', async () => {
    const client = fakeClient(enabledBadgeFixture());
    renderPanel(client);
    await screen.findByTestId('telemetry-badge-orgs');

    const row = (orgId: string) =>
      screen
        .getAllByTestId('telemetry-badge-org')
        .find(el => el.getAttribute('data-org-id') === orgId)!;
    const status = (orgId: string) =>
      within(row(orgId)).getByTestId('telemetry-badge-org-status').textContent;
    const toggle = (orgId: string) =>
      within(row(orgId)).getByTestId('telemetry-badge-org-toggle') as HTMLButtonElement;

    expect(status('org-hidden')).toBe('Hidden');
    expect(status('org-included')).toBe('Included');
    expect(status('org-opted-out')).toBe('Opted out by the organization');
    expect(toggle('org-opted-out').disabled).toBe(true);
    expect(toggle('org-opted-out').textContent).toBe('Show');
    expect(
      within(row('org-opted-out')).getByTestId('telemetry-badge-org-opted-out-note'),
    ).toBeTruthy();

    fireEvent.click(toggle('org-included'));
    expect(status('org-included')).toBe('Hidden');
    fireEvent.click(toggle('org-hidden'));
    expect(status('org-hidden')).toBe('Included');
    fireEvent.click(toggle('org-opted-out'));
    expect(status('org-opted-out')).toBe('Opted out by the organization');

    fireEvent.click(screen.getByTestId('telemetry-badge-save'));
    await screen.findByTestId('telemetry-badge-saved');
    expect(client.puts[0]!.hidden_org_ids).toEqual(['org-included']);
  });

  it('says which organizations the user is no longer a member of', async () => {
    const saved = enabledBadgeFixture();
    renderPanel(
      fakeClient({
        ...saved,
        organizations: saved.organizations.map(org =>
          org.org_id === 'org-included' ? { ...org, former_member: true } : org,
        ),
      }),
    );
    await screen.findByTestId('telemetry-badge-orgs');

    const row = (orgId: string) =>
      screen
        .getAllByTestId('telemetry-badge-org')
        .find(el => el.getAttribute('data-org-id') === orgId)!;
    expect(row('org-included').getAttribute('data-former-member')).toBe('true');
    expect(within(row('org-included')).getByTestId('telemetry-badge-org-status').textContent).toBe(
      'Included',
    );
    expect(
      within(row('org-included')).getByTestId('telemetry-badge-org-former-note').textContent,
    ).toMatch(/no longer a member/);
    expect(row('org-hidden').getAttribute('data-former-member')).toBe('false');
    expect(within(row('org-hidden')).queryByTestId('telemetry-badge-org-former-note')).toBeNull();
  });

  it('shows why the settings could not be read', async () => {
    const client = fakeClient(enabledBadgeFixture());
    client.getConfig.mockImplementation(async () => {
      throw await ApiClientError.fromResponse(problemResponse(403, 'needs a signed-in user'));
    });
    renderPanel(client);
    const error = await screen.findByTestId('telemetry-badge-load-error');
    expect(error.textContent).toContain('needs a signed-in user');
    expect(screen.queryByTestId('telemetry-badge-form')).toBeNull();
  });

  it('the Public Badge tab reads and saves through the real WebUI client', async () => {
    const requests: Array<{ url: string; method: string; body: unknown }> = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        requests.push({ url, method, body: init?.body });
        if (url.endsWith('/api/v1/user/telemetry-badge-config')) {
          const body =
            method === 'PUT'
              ? { ...enabledBadgeFixture(), ...JSON.parse(String(init?.body)), revision: 4 }
              : enabledBadgeFixture();
          return new Response(JSON.stringify(body), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ title: 'Not Found', status: 404 }), { status: 404 });
      }),
    );
    render(() => (
      <MetaProvider>
        <Settings />
      </MetaProvider>
    ));
    fireEvent.click(screen.getByRole('tab', { name: 'Public Badge' }));

    await screen.findByTestId('telemetry-badge-form');
    fireEvent.click(screen.getByTestId('telemetry-badge-save'));
    await waitFor(() =>
      expect(screen.getByTestId('telemetry-badge-preview-dark').getAttribute('src')).toContain(
        'v=4',
      ),
    );

    const badgeCalls = requests.filter(r => r.url.endsWith('/user/telemetry-badge-config'));
    expect(badgeCalls.map(r => r.method)).toEqual(['GET', 'PUT']);
    expect(JSON.parse(String(badgeCalls[1]!.body))).toEqual({
      enabled: true,
      handle: 'zah',
      default_window: '30d',
      default_theme: 'light',
      require_forge_verified_commits: true,
      visibility: enabledBadgeFixture().visibility,
      hidden_org_ids: ['org-hidden'],
    });
  });
});
