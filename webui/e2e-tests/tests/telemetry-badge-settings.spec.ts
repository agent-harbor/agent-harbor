/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: Settings → Public Badge (Public-Telemetry-Badges M5).
 *
 * A headless browser opens the real SSR-served `/settings` route, switches to
 * the Public Badge tab and drives the real `TelemetryBadgeSettings` wiring,
 * shared panel and badge REST client: enable the badge with a handle, save,
 * see both theme previews load from the WebUI's own origin with the new
 * revision, copy the README snippet through the browser's real clipboard, and
 * hide an organization.
 *
 * Mock justification: the badge settings endpoint and the public badge SVG
 * belong to the Rust REST server, which the WebUI e2e run does not start (it
 * runs against the mock server). The test installs a stateful in-test double
 * with Playwright request interception (`page.route`) answering
 * `GET`/`PUT /api/v1/user/telemetry-badge-config` in the server's exact wire
 * shape (`crates/ah-rest-api-contract/src/telemetry_badge.rs`), and a minimal
 * SVG for `/badges/users/:handle/telemetry.svg`, recording every request so
 * the test can assert what the browser sent. The server-side behaviour is
 * covered by the REST server's own route tests.
 */

import { test, expect, type Page } from '@playwright/test';

interface BadgeState {
  config: Record<string, unknown>;
  revision: number;
  puts: Array<Record<string, unknown>>;
  svgRequests: string[];
}

const ORGS = [
  { org_id: 'org-a', included: true, hidden: false, opted_out: false },
  { org_id: 'org-b', included: false, hidden: false, opted_out: true },
];

function initialState(): BadgeState {
  return {
    config: {
      enabled: false,
      handle: null,
      default_window: '7d',
      default_theme: 'dark',
      require_forge_verified_commits: false,
      visibility: {
        expose_project_and_repo_counts: false,
        expose_token_counts: false,
        expose_token_breakdown: false,
        expose_agent_families: false,
        expose_autonomous_sessions: false,
        expose_prevented_halts: false,
        expose_deep_research: false,
        expose_git_throughput: false,
        expose_codebase_totals: false,
      },
      hidden_org_ids: [],
    },
    revision: 0,
    puts: [],
    svgRequests: [],
  };
}

function responseBody(state: BadgeState) {
  const hidden = new Set(state.config['hidden_org_ids'] as string[]);
  return {
    ...state.config,
    revision: state.revision,
    organizations: ORGS.map(org => ({
      ...org,
      hidden: hidden.has(org.org_id),
      included: !hidden.has(org.org_id) && !org.opted_out,
    })),
    public_origin: 'https://harbor.example.com',
  };
}

async function installBadgeBackend(page: Page, state: BadgeState): Promise<void> {
  await page.route('**/api/v1/user/telemetry-badge-config', async route => {
    const request = route.request();
    if (request.method() === 'PUT') {
      const body = request.postDataJSON() as Record<string, unknown>;
      state.puts.push(body);
      state.config = { ...body, handle: (body['handle'] as string | null)?.toLowerCase() ?? null };
      state.revision += 1;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(responseBody(state)),
    });
  });
  await page.route('**/badges/users/**', async route => {
    state.svgRequests.push(route.request().url());
    await route.fulfill({
      status: 200,
      contentType: 'image/svg+xml',
      body: '<svg xmlns="http://www.w3.org/2000/svg" width="88" height="23"><rect width="88" height="23"/></svg>',
    });
  });
}

test.describe('Settings → Public Badge', () => {
  test('e2e_badge_settings_save_preview_copy_and_hide_org', async ({ page, context }) => {
    const state = initialState();
    await installBadgeBackend(page, state);
    await context.grantPermissions(['clipboard-read', 'clipboard-write']);

    await page.goto('/settings', { waitUntil: 'domcontentloaded' });
    await page.getByRole('tab', { name: 'Public Badge' }).click();
    await expect(page.getByTestId('telemetry-badge-form')).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId('telemetry-badge-preview-disabled')).toBeVisible();
    await expect(page.getByTestId('telemetry-badge-snippet-missing')).toBeVisible();

    // Enable with a handle, show git throughput, hide org-a, save.
    await page.getByTestId('telemetry-badge-enabled').check();
    await page.getByTestId('telemetry-badge-handle').fill('Zah');
    await page.getByTestId('telemetry-badge-category-expose_git_throughput').check();
    const orgA = page.locator('[data-testid="telemetry-badge-org"][data-org-id="org-a"]');
    const orgB = page.locator('[data-testid="telemetry-badge-org"][data-org-id="org-b"]');
    await orgA.getByTestId('telemetry-badge-org-toggle').click();
    await expect(orgA).toHaveAttribute('data-status', 'hidden');
    await expect(orgB).toHaveAttribute('data-status', 'opted_out');
    await expect(orgB.getByTestId('telemetry-badge-org-toggle')).toBeDisabled();
    await page.getByTestId('telemetry-badge-save').click();
    await expect(page.getByTestId('telemetry-badge-saved')).toBeVisible();

    expect(state.puts).toHaveLength(1);
    expect(state.puts[0]).toMatchObject({
      enabled: true,
      handle: 'Zah',
      hidden_org_ids: ['org-a'],
      visibility: { expose_git_throughput: true, expose_token_counts: false },
    });

    // Both previews load from the WebUI's own origin with the new revision.
    const dark = page.getByTestId('telemetry-badge-preview-dark');
    await expect(dark).toHaveAttribute(
      'src',
      '/badges/users/zah/telemetry.svg?theme=dark&window=7d&v=1',
    );
    await expect
      .poll(() => dark.evaluate(img => (img as HTMLImageElement).naturalWidth))
      .toBeGreaterThan(0);
    await expect(page.getByTestId('telemetry-badge-preview-light')).toHaveAttribute(
      'src',
      '/badges/users/zah/telemetry.svg?theme=light&window=7d&v=1',
    );
    const pageOrigin = new URL(page.url()).origin;
    expect(state.svgRequests.every(url => url.startsWith(`${pageOrigin}/badges/users/zah/`))).toBe(
      true,
    );

    // The snippet names the server's public origin and copies verbatim.
    const expected = [
      '<picture>',
      '  <source media="(prefers-color-scheme: dark)" srcset="https://harbor.example.com/badges/users/zah/telemetry.svg?theme=dark" />',
      '  <source media="(prefers-color-scheme: light)" srcset="https://harbor.example.com/badges/users/zah/telemetry.svg?theme=light" />',
      '  <img alt="Agent Harbor telemetry for @zah" src="https://harbor.example.com/badges/users/zah/telemetry.svg" />',
      '</picture>',
    ].join('\n');
    // Compare the raw text: `toHaveText` would normalize the indentation away.
    expect(await page.getByTestId('telemetry-badge-snippet').textContent()).toBe(expected);
    await page.getByTestId('telemetry-badge-copy').click();
    await expect(page.getByTestId('telemetry-badge-copied')).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(expected);
  });
});
