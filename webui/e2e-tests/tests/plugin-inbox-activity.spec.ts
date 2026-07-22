// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Plugin-Framework X7b — dashboard inbox cards + commercial activity-feed cards
 * render live in the real WebUI (Playwright e2e).
 *
 * test_dashboard_inbox_and_activity_cards_render: with `experimental.plugins` ON,
 *   - the real dashboard renders plugin `inbox-item`s as ACTIONABLE, source-
 *     attributed cards in the Input-Required inbox, visibly distinct from agent
 *     task cards (host-owned ordering: critical first, then agent-before-plugin);
 *     clicking an action round-trips to the host as a `contribution/event`, the
 *     host applies the closed action vocabulary's terminal semantics (dismiss →
 *     the item drops out), and the re-broadcast snapshot removes the card;
 *   - a COMMERCIAL `activity-feed` item renders in the per-user activity feed on
 *     the Analytics screen ONLY when the commercial capability is on; on OSS
 *     (commercial off) it is absent AND never fetched;
 *   - with the flag OFF both surfaces are absent and the default dashboard /
 *     Analytics screen render unchanged.
 *
 * The inbox items come from the REAL X5 `repo-stats` worked example (github +
 * ci-x providers composed over the broker across real `worker_threads`); the
 * activity item from the real commercial `work-activity` plugin. Only the
 * transport is stood up out-of-process (the WebUI mock harness cannot host Node
 * workers): a `tsx` child serves the exact `plugin.inbox.state` /
 * `plugin.activity.state` SSE wire the production `ah-rest-server` routes emit
 * (proven separately over TCP by crates/ah-rest-server/tests/
 * plugin_inbox_activity_route.rs). Plugin code never runs in the browser — the
 * browser renders host-owned cards from typed fields.
 */

import { expect, test, type Page } from '@playwright/test';
import { spawn } from 'node:child_process';
import { resolve } from 'node:path';
import { MockServerClient } from '../test-helpers/mock-server';

const e2eRoot = process.cwd();
const repoRoot = resolve(e2eRoot, '../..');
// Spawn `node` with tsx's own JS entry rather than the `node_modules/.bin/tsx`
// shim: on Windows the shim is `tsx.cmd`, and `child_process.spawn` without
// `shell: true` can neither PATHEXT-resolve the extension-less name (ENOENT)
// nor execve a `.cmd` directly (post-CVE-2024-27980 Node throws EINVAL). Going
// through node.exe + `tsx/dist/cli.mjs` is what the shim itself does and works
// identically on every platform.
const tsxCli = resolve(repoRoot, 'node_modules/tsx/dist/cli.mjs');
const hostServer = resolve(e2eRoot, 'test-helpers/plugin-inbox-activity-server.mts');

const GLOBAL_ROLLUP = {
  scope: 'global',
  scopeId: '',
  counters: [{ metric: 'prevented_halt', bucket: 'kind=proxy', value: 3 }],
  samples: [],
  snapshotFootprint: {
    snapshotCount: 1,
    totalNominalBytes: 1024,
    totalReclaimableBytes: 0,
    reclaimableReportable: true,
  },
};

// A minimal commercial platform-analytics payload so the Analytics screen's
// commercial sections don't error when `commercialAnalytics` is on (the plugin
// activity feed is independent of this data).
const PLATFORM_ANALYTICS = {
  perUserTokens: [{ userId: 'u-alice', displayName: 'Alice', input: 1000, output: 400, cached: 0 }],
  servedTokens: [],
  rateTable: [],
  perUserActivity: [],
  perUserConcurrency: [],
};

/** Launch the out-of-process plugin host; resolve once it announces its port. */
async function startPluginHost(commercial: boolean): Promise<{ base: string; stop: () => void }> {
  // stdin is `'ignore'`, so the inferred `ChildProcessByStdio<null, Readable,
  // Readable>` correctly reflects that only stdout+stderr are piped streams.
  const child = spawn(process.execPath, [tsxCli, hostServer], {
    cwd: repoRoot,
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, ...(commercial ? { AH_PLUGIN_COMMERCIAL: '1' } : {}) },
  });
  let stderr = '';
  child.stderr.on('data', d => (stderr += String(d)));

  const port = await new Promise<number>((resolveP, rejectP) => {
    let buf = '';
    const timer = setTimeout(
      () => rejectP(new Error(`plugin host did not announce a port. stderr:\n${stderr}`)),
      20000,
    );
    child.stdout.on('data', d => {
      buf += String(d);
      const m = buf.match(/PLUGIN_HOST_PORT=(\d+)/);
      if (m) {
        clearTimeout(timer);
        resolveP(Number(m[1]));
      }
    });
    child.on('exit', code => {
      clearTimeout(timer);
      rejectP(new Error(`plugin host exited early (code ${code}). stderr:\n${stderr}`));
    });
  });

  return { base: `http://127.0.0.1:${port}`, stop: () => child.kill('SIGTERM') };
}

async function routeAnalyticsRollup(page: Page): Promise<void> {
  await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(GLOBAL_ROLLUP),
    }),
  );
  await page.route('**/api/v1/platform/analytics', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(PLATFORM_ANALYTICS),
    }),
  );
}

test.describe('Plugin-Framework X7b — dashboard inbox + activity cards render', () => {
  test('test_dashboard_inbox_and_activity_cards_render', async ({ page }) => {
    const host = await startPluginHost(true);
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('x7b-inbox-activity');

    try {
      await context.setSessionsState([]);
      await routeAnalyticsRollup(page);

      // Flag ON + COMMERCIAL: inbox + (commercial) activity, pointed at the
      // out-of-process host's transport.
      await page.route('**/api/v1/platform/capabilities', route =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            mode: 'local',
            auth: false,
            billing: false,
            teams: false,
            managedExecutors: false,
            pdfExport: false,
            experimentalPlugins: true,
            commercialAnalytics: true,
            pluginInboxUrl: `${host.base}/inbox`,
            pluginEventsUrl: `${host.base}/event`,
            pluginActivityUrl: `${host.base}/activity`,
          }),
        }),
      );

      // --- Dashboard: the plugin inbox cards render, source-attributed and
      // distinct from agent task cards, in host order.
      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');

      const inbox = page.getByTestId('plugin-inbox');
      await expect(inbox).toBeVisible({ timeout: 15000 });

      const cards = page.getByTestId('plugin-inbox-card');
      await expect(cards).toHaveCount(3, { timeout: 15000 });

      // Host-owned ordering: critical CI-broken first; then within the `high`
      // band the agent task card precedes the plugin review card.
      await expect(cards.nth(0)).toHaveAttribute('data-plugin-inbox-kind', 'ci.broken');
      await expect(cards.nth(1)).toHaveAttribute('data-plugin-inbox-attributed', 'agent');
      await expect(cards.nth(2)).toHaveAttribute('data-plugin-inbox-kind', 'pr.review-requested');

      // Attribution keeps plugin items visibly distinct from agent task cards.
      const pluginReview = page.locator(
        '[data-testid="plugin-inbox-card"][data-plugin-inbox-kind="pr.review-requested"]',
      );
      await expect(pluginReview).toHaveAttribute('data-plugin-inbox-source', 'repo-stats');
      await expect(pluginReview).toHaveAttribute('data-plugin-inbox-attributed', 'plugin');
      await expect(pluginReview.getByTestId('plugin-inbox-source-badge')).toContainText(
        'repo-stats',
      );
      const agentCard = page.locator(
        '[data-testid="plugin-inbox-card"][data-plugin-inbox-attributed="agent"]',
      );
      await expect(agentCard.getByTestId('plugin-inbox-source-badge')).toHaveText('agent');

      // --- Action round-trip: dismiss the CI-broken card. The click posts a
      // `contribution/event` to the host, whose InboxModel applies the closed
      // vocabulary's terminal semantics and re-broadcasts a snapshot WITHOUT it.
      const ciCard = page.locator(
        '[data-testid="plugin-inbox-card"][data-plugin-inbox-kind="ci.broken"]',
      );
      await expect(ciCard).toHaveCount(1);
      await ciCard.locator('button[data-ah-inbox-action="dismiss"]').click();
      await expect(ciCard).toHaveCount(0, { timeout: 15000 });
      // The other cards survive the host re-render (a real state change, not a
      // client-side hide): 3 → 2.
      await expect(cards).toHaveCount(2);
      await expect(pluginReview).toBeVisible();

      // --- Activity feed (commercial): the activity card renders on the
      // Analytics screen.
      await page.getByTestId('nav-analytics').click();
      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      await expect(screen).toHaveAttribute('data-scope', 'global');

      const activity = page.getByTestId('plugin-activity');
      await expect(activity).toBeVisible({ timeout: 15000 });
      const activityCards = page.getByTestId('plugin-activity-card');
      await expect(activityCards).toHaveCount(2, { timeout: 15000 });
      // Host order by sortKey: review.performed (sortKey 1) leads issue.created (2).
      await expect(activityCards.nth(0)).toHaveAttribute(
        'data-plugin-activity-kind',
        'review.performed',
      );
      await expect(activityCards.nth(0)).toContainText('Performed a code review');
    } finally {
      await context.cleanup();
      host.stop();
    }
  });

  test('OSS (commercial off) — inbox renders but the activity feed is absent and never fetched', async ({
    page,
  }) => {
    const host = await startPluginHost(false);
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('x7b-inbox-activity-oss');

    try {
      await context.setSessionsState([]);
      await routeAnalyticsRollup(page);

      // Flag ON but NOT commercial: the inbox (OSS) works; the activity feed
      // (commercial) must never load or fetch.
      await page.route('**/api/v1/platform/capabilities', route =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            mode: 'local',
            auth: false,
            billing: false,
            teams: false,
            managedExecutors: false,
            pdfExport: false,
            experimentalPlugins: true,
            // commercialAnalytics omitted → OSS.
            pluginInboxUrl: `${host.base}/inbox`,
            pluginEventsUrl: `${host.base}/event`,
            pluginActivityUrl: `${host.base}/activity`,
          }),
        }),
      );

      // Fail loudly if the OSS product ever opens the commercial activity stream.
      let activityRequested = false;
      await page.route(`${host.base}/activity`, route => {
        activityRequested = true;
        return route.abort();
      });

      // Dashboard inbox still renders (OSS tier).
      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await expect(page.getByTestId('plugin-inbox-card').first()).toBeVisible({ timeout: 15000 });

      // Analytics screen: the commercial activity feed is absent + never fetched.
      await page.getByTestId('nav-analytics').click();
      await expect(page.getByTestId('analytics-screen')).toBeVisible();
      await expect(page.getByTestId('plugin-activity')).toHaveCount(0);
      await expect(page.getByTestId('plugin-activity-card')).toHaveCount(0);
      // Give any stray fetch a moment to have fired before asserting absence.
      await page.waitForTimeout(500);
      expect(activityRequested).toBe(false);
    } finally {
      await context.cleanup();
      host.stop();
    }
  });

  test('flag off — inbox and activity are absent and the default dashboard is unchanged', async ({
    page,
  }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('x7b-inbox-activity-off');

    try {
      await context.setSessionsState([]);
      await routeAnalyticsRollup(page);

      // Flag OFF (the default): no experimentalPlugins.
      await page.route('**/api/v1/platform/capabilities', route =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            mode: 'local',
            auth: false,
            billing: false,
            teams: false,
            managedExecutors: false,
            pdfExport: false,
          }),
        }),
      );

      // Fail loudly if the flag-off product ever opens a plugin stream.
      let pluginRequested = false;
      await page.route('**/plugin/**', route => {
        pluginRequested = true;
        return route.abort();
      });

      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');

      // No plugin inbox surface exists on the dashboard.
      await expect(page.getByTestId('plugin-inbox')).toHaveCount(0);
      await expect(page.getByTestId('plugin-inbox-card')).toHaveCount(0);

      // The default Analytics screen renders, unchanged, with no plugin surfaces.
      await page.getByTestId('nav-analytics').click();
      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      await expect(screen).toHaveAttribute('data-scope', 'global');
      await expect(page.getByTestId('analytics-prevented-halts')).toBeVisible();
      await expect(page.getByTestId('plugin-activity')).toHaveCount(0);
      await expect(page.getByTestId('plugin-panels')).toHaveCount(0);

      expect(pluginRequested).toBe(false);
    } finally {
      await context.cleanup();
    }
  });
});
