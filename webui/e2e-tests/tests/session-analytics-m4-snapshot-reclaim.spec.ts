/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M4 — Snapshot Browser delete/reclaim (Playwright e2e).
 *
 * e2e_webui_snapshot_browser_delete_reclaims: opening the browser from the
 * "changes recorded" chip, the browser deletes the selected recorded changes,
 * rejects pinned ones, and updates the storage bar and the header chip.
 *
 * Only the network/API boundary is mocked: the session and the fs-snapshots
 * list + reclaim endpoints are stubbed via `page.route`, with the reclaim
 * endpoint recomputing the footprint the way the SA M2 server does.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MB = 1024 * 1024;

const SESSION_ID = 'sa-m4-reclaim-session';
const PROMPT = 'Refactor the storage layer';

function change(
  id: string,
  label: string,
  nominalBytes: number,
  reclaimableBytes: number,
  pinned = false,
) {
  return {
    id,
    ts: 1,
    label,
    provider: 'zfs',
    snapshot: {
      id: `ref-${id}`,
      contentId: `c-${id}`,
      sizeBytes: 0,
      createdAt: '2026-07-01T00:00:00Z',
    },
    nominalBytes,
    reclaimableBytes,
    reportability: 'reportable',
    ...(pinned ? { pinned: true, pinnedReason: 'active' } : {}),
    branchable: !pinned,
    usedInBranches: [],
  };
}

test.describe('Session-Analytics M4 — Snapshot Browser reclaim', () => {
  test('e2e_webui_snapshot_browser_delete_reclaims', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('sa-m4-snapshot-reclaim');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    // Server-side snapshot state, mutated by the reclaim endpoint.
    let snapshots = [
      change('chg-1', 'edit config', 200 * MB, 150 * MB),
      change('chg-2', 'run tests', 212 * MB, 100 * MB),
      change('chg-3', 'active worktree', 100 * MB, 0, true),
    ];
    const footprint = () => ({
      snapshotCount: snapshots.length,
      totalNominalBytes: snapshots.reduce((n, s) => n + s.nominalBytes, 0),
      totalReclaimableBytes: snapshots.reduce((n, s) => n + (s.reclaimableBytes ?? 0), 0),
      reclaimableReportable: true,
    });

    const sessions = [
      {
        id: SESSION_ID,
        status: 'running',
        prompt: PROMPT,
        startedAt: '2026-07-01T10:00:00Z',
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    await page.route(`**/api/v1/tasks/${SESSION_ID}/sessions`, route =>
      route.fulfill({ status: 404, contentType: 'application/json', body: '{}' }),
    );
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: SESSION_ID,
          status: 'running',
          prompt: PROMPT,
          createdAt: '2026-07-01T10:00:00Z',
          links: {
            self: `/api/v1/sessions/${SESSION_ID}`,
            events: `/api/v1/sessions/${SESSION_ID}/events`,
            logs: `/api/v1/sessions/${SESSION_ID}/logs`,
          },
        }),
      }),
    );

    // Reclaim endpoint (POST): delete non-pinned selected ids, reject pinned,
    // recompute the footprint — matches the SA M2 server behavior.
    await page.route(
      new RegExp(`/api/v1/sessions/${SESSION_ID}/fs-snapshots/reclaim$`),
      async route => {
        const body = JSON.parse(route.request().postData() ?? '{}') as { snapshotIds: string[] };
        const requested = body.snapshotIds ?? [];
        const rejected = requested
          .filter(id => snapshots.find(s => s.id === id)?.pinned)
          .map(id => ({ id, reason: 'pinned', message: 'snapshot is pinned' }));
        const deleted = requested.filter(id => !snapshots.find(s => s.id === id)?.pinned);
        snapshots = snapshots.filter(s => !deleted.includes(s.id));
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({ deleted, rejected, footprint: footprint() }),
        });
      },
    );
    // List endpoint (GET): current snapshot state + footprint.
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}/fs-snapshots(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ snapshots, total: snapshots.length, footprint: footprint() }),
      }),
    );

    try {
      await context.gotoWithMockData(page, `/tasks/${SESSION_ID}`, '[data-testid="task-details"]');

      // Open the Snapshot Browser via the changes-recorded chip.
      const changesChip = page.getByTestId('task-health-chip-changes-recorded');
      await expect(changesChip).toContainText('3 changes recorded · 512 MB');
      await changesChip.click();

      await expect(page.getByTestId('snapshot-reclamation')).toBeVisible();
      await expect(page.getByTestId('reclamation-count')).toContainText('3 recorded changes');

      // Pinned row's checkbox is disabled (non-selectable).
      const pinnedRow = page.locator('[data-testid="reclamation-row"][data-snapshot-id="chg-3"]');
      await expect(pinnedRow.getByTestId('reclamation-pinned-badge')).toBeVisible();
      await expect(pinnedRow.getByTestId('reclamation-checkbox')).toBeDisabled();

      // Select the two non-pinned rows.
      await page
        .locator('[data-testid="reclamation-row"][data-snapshot-id="chg-1"]')
        .getByTestId('reclamation-checkbox')
        .click();
      await page
        .locator('[data-testid="reclamation-row"][data-snapshot-id="chg-2"]')
        .getByTestId('reclamation-checkbox')
        .click();
      await expect(page.getByTestId('reclamation-selection-summary')).toContainText('2 selected');

      // Delete selected + confirm.
      await page.getByTestId('reclamation-delete-selected').click();
      await page.getByTestId('reclamation-confirm-delete').click();

      // Storage bar / footprint update live: only the pinned change remains.
      await expect(page.getByTestId('reclamation-count')).toContainText('1 recorded change');
      await expect(
        page.locator('[data-testid="reclamation-row"][data-snapshot-id="chg-1"]'),
      ).toHaveCount(0);

      // The header chip updates live to the recomputed footprint.
      await expect(page.getByTestId('task-health-chip-changes-recorded')).toContainText(
        '1 changes recorded · 100 MB',
      );
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
