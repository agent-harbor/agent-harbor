// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Plugin-Framework X7a — WebUI plugin panel renders live (Playwright e2e).
 *
 * test_webui_analytics_renders_plugin_panel_live: with `experimental.plugins`
 * ON, the real SolidStart Analytics screen mounts the mini-LiveView panel
 * container and renders the `repo-stats` plugin panel with LIVE streamed content
 * (driven by the real X5 worked example — the aggregator composing the `github`
 * + `ci-x` provider workers over real `worker_threads` through the host broker);
 * a `data-ah-action` click round-trips to the host and a new frame morphs in.
 * With the flag OFF the panel is absent and the default Analytics screen renders
 * unchanged.
 *
 * Only the transport is stood up out-of-process: a `tsx` child runs the real
 * plugin host and serves the exact `plugin.panel.web.frame` SSE wire the Rust
 * `ah-rest-server` relay emits (see crates/ah-rest-server/src/plugin_frames.rs +
 * tests/plugin_frames_route.rs, which prove that route serves the frozen wire
 * format). The browser, the client runtime, the morph, the workers, and the
 * event round-trip are all exercised for real. Plugin code never runs in the
 * browser — only host-mediated HTML frames.
 */

import { expect, test, type Page } from '@playwright/test';
import { spawn } from 'node:child_process';
import { resolve } from 'node:path';
import { MockServerClient } from '../test-helpers/mock-server';

// Playwright runs from the e2e-tests package dir (its config location), so
// resolve the repo root + helpers off the cwd — avoiding `import.meta`, which
// would flip this spec into native-ESM mode and break Playwright's transform.
const e2eRoot = process.cwd();
const repoRoot = resolve(e2eRoot, '../..');
// Spawn `node` with tsx's own JS entry rather than the `node_modules/.bin/tsx`
// shim: on Windows the shim is `tsx.cmd`, and `child_process.spawn` without
// `shell: true` can neither PATHEXT-resolve the extension-less name (ENOENT)
// nor execve a `.cmd` directly (post-CVE-2024-27980 Node throws EINVAL). Going
// through node.exe + `tsx/dist/cli.mjs` is what the shim itself does and works
// identically on every platform.
const tsxCli = resolve(repoRoot, 'node_modules/tsx/dist/cli.mjs');
const hostServer = resolve(e2eRoot, 'test-helpers/plugin-host-server.mts');

const GLOBAL_ROLLUP = {
  scope: 'global',
  scopeId: '',
  counters: [
    { metric: 'prevented_halt', bucket: 'kind=proxy', value: 3 },
    { metric: 'tokens', bucket: 'input', value: 100 },
    { metric: 'tokens', bucket: 'output', value: 40 },
  ],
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
  // stdin is `'ignore'`, so the inferred `ChildProcessByStdio<null, Readable,
  // Readable>` correctly reflects that only stdout+stderr are piped streams.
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

  return {
    base: `http://127.0.0.1:${port}`,
    stop: () => child.kill('SIGTERM'),
  };
}

/** Route the analytics rollup so the Analytics screen renders. */
async function routeAnalyticsRollup(page: Page): Promise<void> {
  await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(GLOBAL_ROLLUP),
    }),
  );
}

test.describe('Plugin-Framework X7a — WebUI plugin panel renders live', () => {
  test('test_webui_analytics_renders_plugin_panel_live', async ({ page }) => {
    const host = await startPluginHost();
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('x7a-plugin-panel');

    try {
      await context.setSessionsState([]);
      await routeAnalyticsRollup(page);

      // Flag ON: capabilities enable the framework and point the browser at the
      // host's frame/event transport (the panel runtime is only mounted here).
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
            pluginFramesUrl: `${host.base}/frames`,
            pluginEventsUrl: `${host.base}/event`,
          }),
        }),
      );

      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await page.getByTestId('nav-analytics').click();

      // The default Analytics screen still renders at the global scope.
      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      await expect(screen).toHaveAttribute('data-scope', 'global');

      // The plugin panel container mounts and the repo-stats panel streams in
      // LIVE — content derived purely from the github + ci-x provider workers.
      const container = page.getByTestId('plugin-panel-container');
      await expect(container).toBeVisible();

      const panel = page.locator('[data-ah-contribution="repo-stats:repo-overview"]');
      await expect(panel).toBeVisible({ timeout: 15000 });
      await expect(panel).toContainText('Repository Stats');
      await expect(panel.locator('.providers')).toHaveText('providers: github');
      await expect(panel.locator('.counts')).toContainText('merged PRs: 1');
      await expect(panel.locator('.metrics')).toHaveText('ci metrics: 3');
      await expect(panel.locator('.refresh-count')).toHaveText('refreshed: 0');

      // The event round-trip: a data-ah-action click is forwarded to the host,
      // whose still-live worker pushes a NEW frame that morphs into the box.
      await panel.locator('button[data-ah-action="refresh"]').click();
      await expect(panel.locator('.refresh-count')).toHaveText('refreshed: 1', { timeout: 15000 });
      // Morph (not innerHTML replace): the composed stats survive the re-render.
      await expect(panel.locator('.providers')).toHaveText('providers: github');
    } finally {
      await context.cleanup();
      host.stop();
    }
  });

  test('flag off — the panel is absent and the default Analytics screen is unchanged', async ({
    page,
  }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('x7a-plugin-panel-off');

    try {
      await context.setSessionsState([]);
      await routeAnalyticsRollup(page);

      // Flag OFF (the default): a capabilities payload with no experimentalPlugins.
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

      // Fail loudly if the flag-off product ever opens the frame stream.
      let framesRequested = false;
      await page.route('**/api/v1/plugin/**', route => {
        framesRequested = true;
        return route.abort();
      });

      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await page.getByTestId('nav-analytics').click();

      // The default Analytics screen renders, unchanged.
      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      await expect(screen).toHaveAttribute('data-scope', 'global');
      await expect(page.getByTestId('analytics-prevented-halts')).toBeVisible();

      // No plugin surface exists at all.
      await expect(page.getByTestId('plugin-panels')).toHaveCount(0);
      await expect(page.getByTestId('plugin-panel-container')).toHaveCount(0);
      await expect(page.locator('[data-ah-contribution]')).toHaveCount(0);
      expect(framesRequested).toBe(false);
    } finally {
      await context.cleanup();
    }
  });
});
