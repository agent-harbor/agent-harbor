// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-M2 "promotion-monitor panel in the WebUI" (Playwright e2e), in the
 * pattern of `plugin-panel-live.spec.ts` (X7a).
 *
 * With `experimental.plugins` on, the real SolidStart Analytics screen mounts
 * the plugin panel container and renders the live promotion monitor: its
 * frames come from the real plugin running in a real worker thread
 * (`test-helpers/plugin-host-promotion-server.mts`, which also runs the
 * `hello-panel` reference plugin beside it), configured through plugin options
 * with the 99 repositories of the 2026-11-04 capture and reading the recorded
 * GitHub responses (no network). The test checks:
 *
 * - the panel lists every repository, with pull request links carrying
 *   `data-ah-action`, and the header shows the last refresh;
 * - at 1280 px, where the grid has three columns, the monitor's box (its
 *   frames carry `span: "row"`) is as wide as the grid, while the hello panel's
 *   box stays one column wide;
 * - a phase chip's click round-trips through the host to the plugin, whose
 *   next frame shows only that phase's repositories.
 */

import { expect, test, type Page } from '@playwright/test';
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { MockServerClient } from '../test-helpers/mock-server';

// Playwright runs from the e2e-tests package dir (its config location); see
// plugin-panel-live.spec.ts for why the paths avoid `import.meta`.
const e2eRoot = process.cwd();
const repoRoot = resolve(e2eRoot, '../..');
const tsxCli = resolve(repoRoot, 'node_modules/tsx/dist/cli.mjs');
const hostServer = resolve(e2eRoot, 'test-helpers/plugin-host-promotion-server.mts');
const INDEX = JSON.parse(
  readFileSync(
    resolve(
      repoRoot,
      'js-libs/plugin-host/tests/fixtures/promotion-monitor/captured-2026-11-04/index.json',
    ),
    'utf8',
  ),
) as {
  batches: { repos: string[] }[];
  expected: Record<string, { phase: string; pr: number | null }>;
};
const REPOS = INDEX.batches.flatMap(b => b.repos);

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

/** Launch the out-of-process plugin host; resolve once it announces its port. */
async function startPluginHost(): Promise<{ base: string; stop: () => void }> {
  const child = spawn(process.execPath, [tsxCli, hostServer], {
    cwd: repoRoot,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.on('data', d => (stderr += String(d)));
  const port = await new Promise<number>((resolveP, rejectP) => {
    let buf = '';
    const timer = setTimeout(
      () => rejectP(new Error(`plugin host did not announce a port. stderr:\n${stderr}`)),
      60000,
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

async function routeAnalyticsAndCapabilities(page: Page, base: string): Promise<void> {
  await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(GLOBAL_ROLLUP),
    }),
  );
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
        pluginFramesUrl: `${base}/frames`,
        pluginEventsUrl: `${base}/event`,
      }),
    }),
  );
}

test.describe('PMON-M2 — the promotion monitor panel in the WebUI', () => {
  test.use({ viewport: { width: 1280, height: 900 } });

  test('test_webui_promotion_monitor_panel_spans_the_grid_row', async ({ page }) => {
    test.setTimeout(180_000);
    const host = await startPluginHost();
    const context = new MockServerClient().createTestContext('pmon-m2-promotion-monitor');
    try {
      await context.setSessionsState([]);
      await routeAnalyticsAndCapabilities(page, host.base);
      // The Analytics screen's own route (since the hamburger menu landed,
      // b90cd4cd34, the navbar has no `nav-analytics` link to click).
      await context.gotoWithMockData(page, '/analytics', '[data-testid="analytics-screen"]');
      await expect(page.getByTestId('analytics-screen')).toBeVisible();

      const grid = page.getByTestId('plugin-panel-container');
      await expect(grid).toBeVisible();
      const monitor = grid.locator('[data-ah-contribution="promotion-monitor:promotions"]');
      const hello = grid.locator('[data-ah-contribution="hello-panel:hello"]');
      await expect(hello).toBeVisible({ timeout: 30000 });
      await expect(monitor.locator('section.ahpm[data-ah-status="ready"]')).toBeVisible({
        timeout: 30000,
      });

      // Every repository, once; pull request links carry their action.
      const rows = monitor.locator('tbody tr[data-repo]');
      await expect(rows).toHaveCount(REPOS.length);
      const withPr = REPOS.filter(r => INDEX.expected[r]!.pr !== null);
      expect(withPr.length).toBeGreaterThan(0);
      for (const repo of withPr.slice(0, 5)) {
        await expect(
          monitor.locator(`tr[data-repo="${repo}"] a[data-ah-action="open-pr:${repo}"]`),
        ).toHaveText(`#${INDEX.expected[repo]!.pr}`);
      }
      await expect(monitor.locator('header time').first()).toHaveText('2026-11-04 13:07 UTC');

      // At 1280 px the grid has three columns: the monitor spans them all, the
      // hello panel keeps one.
      const gridBox = (await grid.boundingBox())!;
      const monitorBox = (await monitor.boundingBox())!;
      const helloBox = (await hello.boundingBox())!;
      const columns = await grid.evaluate(
        el => getComputedStyle(el).gridTemplateColumns.split(' ').length,
      );
      expect(columns).toBe(3);
      expect(Math.abs(monitorBox.width - gridBox.width)).toBeLessThanOrEqual(1);
      expect(helloBox.width).toBeLessThan(gridBox.width / 2);
      await expect(monitor).toHaveCSS('grid-column-start', '1');
      await expect(monitor).toHaveCSS('grid-column-end', '-1');

      // A phase chip round-trips to the plugin: only that phase is left.
      const red = REPOS.filter(r => INDEX.expected[r]!.phase === 'pr-red');
      expect(red.length).toBeGreaterThan(0);
      await monitor.locator('button[data-ah-action="filter:pr-red"]').click();
      await expect(rows).toHaveCount(red.length, { timeout: 30000 });
      for (const repo of red)
        await expect(monitor.locator(`tr[data-repo="${repo}"]`)).toHaveCount(1);
      await expect(monitor.locator('button[data-ah-action="filter:pr-red"]')).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    } finally {
      await context.cleanup();
      host.stop();
    }
  });
});
