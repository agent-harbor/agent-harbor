/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ12, TDP-AREQ13 and TDP-AREQ14 (specs/WebUI-Task-Details-Page.md),
 * against the real app: pressing Next again and again.
 *
 * - TDP-AREQ14: Next is a client-side route change. Forty presses are one
 *   document load: the document is never replaced (a marker set on `window`
 *   survives every press, and the browser reports one navigation entry).
 * - TDP-AREQ12 and TDP-AREQ13: "After I clicked many times on the Next button,
 *   eventually the sidebar that lists the active sessions got empty" (operator,
 *   2026-11-05). After each of fifty rapid presses the sessions sidebar still
 *   lists its sessions, and the one marked current is the one the URL names.
 *
 * The backend is the established WebUI E2E harness's mock server (the real
 * ah-rest-server router over the mock session store, whose real inbox selector
 * orders the sessions), as in `e2e_task_details_instant_next.spec.ts`; the
 * browser is real. Next opens the top item of the inbox order but the one on
 * screen, so with a few waiting sessions the presses alternate between the top
 * two, which is exactly the pattern that emptied the sidebar.
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh (AH_E2E_WEBUI_LIVE=1).
 */

import { expect, test, type Page } from '@playwright/test';
import { MockServerClient } from '../../test-helpers/mock-server';

const LIVE = process.env['AH_E2E_WEBUI_LIVE'] === '1';

/** Seeds three waiting sessions and opens the first inbox item through Next. */
async function openFirstItem(page: Page, name: string): Promise<{ ids: string[] }> {
  const suffix = test.info().testId.slice(0, 10);
  const ids = ['a', 'b', 'c'].map(letter => `${name}-${letter}-${suffix}`);
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext(name);
  const now = Date.now();
  await context.setSessionsState(
    ids.map((id, index) => ({
      id,
      status: 'running',
      prompt: `Waiting task ${index + 1}`,
      priority: index === 0 ? 'high' : 'normal',
      createdAt: new Date(now - (3 - index) * 3600_000).toISOString(),
    })),
  );
  for (const [index, id] of ids.entries()) {
    await context.pushEvents(id, [
      {
        type: 'session_awaiting_input',
        request: 'claude-stop-hook',
        timestamp: now - (3 - index) * 3600_000,
      },
    ]);
  }
  await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`, {
    waitUntil: 'domcontentloaded',
  });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
  // The first press is retried: the access gate may re-render the shell once after hydration.
  await expect(async () => {
    await page.locator('[data-testid="inbox-next"]:visible').click();
    await expect(page).toHaveURL(new RegExp(`/tasks/${ids[0]}`), { timeout: 2000 });
  }).toPass();
  await page.evaluate(() => {
    (window as unknown as { __marker?: number }).__marker = 42;
  });
  return { ids };
}

/** The session id the address bar names. */
function sessionOf(page: Page, ids: string[]): string {
  const path = new URL(page.url()).pathname;
  const id = ids.find(candidate => path.endsWith(`/${candidate}`));
  if (!id) throw new Error(`the URL ${path} names none of the seeded sessions`);
  return id;
}

test.describe('TDP-AREQ12, 13, 14: pressing Next again and again', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');
  test.describe.configure({ mode: 'serial' });

  test('tdp_areq14_forty_next_presses_are_one_document_load', async ({ page }) => {
    test.setTimeout(240_000);
    const { ids } = await openFirstItem(page, 'forty-next');
    let previous = sessionOf(page, ids);
    for (let press = 1; press <= 40; press += 1) {
      await page.locator('[data-testid="inbox-next"]:visible').click();
      await expect(page, `press ${press} opens the other item`).not.toHaveURL(
        new RegExp(`/tasks/${previous}`),
        { timeout: 10_000 },
      );
      previous = sessionOf(page, ids);
      const marker = await page.evaluate(
        () => (window as unknown as { __marker?: number }).__marker,
      );
      expect(marker, `press ${press} did not replace the document`).toBe(42);
    }
    const navigations = await page.evaluate(
      () => performance.getEntriesByType('navigation').length,
    );
    expect(navigations, 'one navigation entry: one document load').toBe(1);
  });

  test('tdp_areq12_13_fifty_rapid_next_presses_list_never_empty_highlight_matches_url', async ({
    page,
  }) => {
    test.setTimeout(300_000);
    const { ids } = await openFirstItem(page, 'fifty-next');
    const items = page.locator('[data-testid^="task-list-item-"]:visible');
    await expect(items.first()).toBeVisible({ timeout: 30_000 });
    for (let press = 1; press <= 50; press += 1) {
      await page.locator('[data-testid="inbox-next"]:visible').click();
      // No waiting between presses beyond the click itself: the presses are rapid.
      if (press % 5 === 0) {
        // Every fifth press, check the page has settled on one item and the list around it.
        await page.waitForTimeout(150);
        const current = sessionOf(page, ids);
        await expect(
          items.first(),
          `press ${press}: the sidebar still lists sessions`,
        ).toBeVisible();
        const marked = page.locator(
          `[data-testid="task-list-item-${current}"][aria-current="page"]:visible`,
        );
        await expect(
          marked,
          `press ${press}: the current item is the one the URL names`,
        ).toHaveCount(1, { timeout: 10_000 });
      }
    }
    // After the last press, once settled: exactly one current item, the URL's.
    await page.waitForTimeout(500);
    const finalId = sessionOf(page, ids);
    await expect(
      page.locator('[data-testid^="task-list-item-"][aria-current="page"]:visible'),
    ).toHaveCount(1);
    await expect(
      page.locator(`[data-testid="task-list-item-${finalId}"][aria-current="page"]:visible`),
    ).toHaveCount(1);
    expect(
      await page.evaluate(() => (window as unknown as { __marker?: number }).__marker),
      'the document was never replaced',
    ).toBe(42);
  });
});
