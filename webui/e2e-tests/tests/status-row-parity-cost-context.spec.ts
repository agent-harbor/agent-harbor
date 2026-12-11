/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12a, the task details page half: the cost,
 * spending-rate and `N% ctx` chips of the status bar, the cost popup and the
 * context popup (WPAR-AREQ1, WPAR-AREQ2 of specs/WebUI-PRD.md; SVSB-AREQ3,
 * SVSB-AREQ6 and SVSB-AREQ10 of specs/Session-Viewer-Status-Bar.md).
 *
 * What is real and what is not (specs/WebUI-Testing-Architecture.md
 * "Programmable Mock Server"):
 *
 * - Real: the SSR WebUI in a real browser, and the mock REST server's real
 *   `GET /api/v1/sessions/{id}/usage-summary` route and the session watch stream
 *   `GET /api/v1/sessions/{id}/watch?level=detail` (the production handlers of
 *   `ah-rest-server`, which the mock mounts)
 *   and its real `GET`/`PUT /api/v1/user/preferences`. The usage records are
 *   the ones the Rust tests replay (`crates/ah-rest-server/tests/
 *   usage_summary_fixture/mod.rs`, `resumed_session`: ten records, eight
 *   requests), pushed into the seeded session through the mock-control
 *   `push-events` surface, so every figure the page shows was computed by the
 *   server's `ah_llm_cost`, and the literals below are the Rust fixture's
 *   (608,200 micro-dollars is `$0.61`; 33,400 tokens of 1,000,000 is 3%; the
 *   by-role, by-model and by-kind splits). Pushing a later record makes the
 *   server send a new frame, which is how "a pushed frame changes the chips"
 *   is exercised end to end.
 * - Not covered here: the card chip and the dashboard half of the plan's
 *   Playwright verification (deliverable 6 is not implemented: its data
 *   mechanism is [status:proposed]); the hub with a remote proxy.
 * - The rate is the cost of the trailing 5 minutes and so moves with the clock:
 *   its exact figure is asserted by the Rust and unit tests, and here only its
 *   shape and that the chip and the popup agree.
 * - `AH_USER_PREFERENCES_PATH` keeps the mock's preferences file in the run's
 *   directory (start-servers.sh), so the Show real cost writes below never reach
 *   the developer's own file.
 */

import { expect, test, type Page } from '@playwright/test';

import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';
import { moneyForms } from '../../app/src/test/money-forms';

const MINUTE = 60_000;

/** `[input, cache read, 5-minute write, 1-hour write, output]` tokens of each replayed request. */
const REQUESTS: Array<[string, string, string, number[]]> = [
  ['req_01', 'main', 'claude-opus-5-5', [1_200, 0, 18_000, 0, 900]],
  ['req_02', 'subagent', 'claude-sonnet-5-5', [3_000, 0, 9_000, 0, 2_000]],
  ['req_03', 'main', 'claude-opus-5-5', [400, 18_000, 3_000, 0, 1_500]],
  ['req_04', 'main', 'claude-opus-5-5', [900, 0, 0, 12_000, 300]],
  ['req_05', 'compaction', 'claude-opus-5-5', [200, 12_000, 0, 0, 4_000]],
  ['req_06', 'auxiliary', 'claude-haiku-4-5', [600, 0, 0, 0, 20]],
  ['req_07', 'main', 'claude-opus-5-5', [1_000, 0, 30_000, 0, 700]],
  ['req_08', 'main', 'claude-opus-5-5', [300, 30_000, 2_000, 0, 1_100]],
];

/** One `llm_usage` session event, as the remote proxy's record reaches the session. */
function usageEvent(
  id: string,
  role: string,
  model: string,
  [input, read, w5, w1, output]: number[],
  completedAtMs: number,
  extra: Record<string, unknown> = {},
) {
  return {
    type: 'llm_usage',
    requestId: id,
    role,
    model,
    estimated: false,
    source: 'remote-proxy',
    account: 'work-api',
    startedAtMs: completedAtMs - 20_000,
    completedAtMs,
    timestamp: completedAtMs,
    usage: {
      source: 'proxy_response',
      inputTokens: input,
      cacheReadInputTokens: read,
      cacheCreationInputTokens: w5! + w1!,
      cacheCreationEphemeral5mInputTokens: w5,
      cacheCreationEphemeral1hInputTokens: w1,
      outputTokens: output,
    },
    ...extra,
  };
}

/** The replayed session: request `i` completes `i + 1` minutes after `now - 10 minutes`; req_07 and req_08 are then reported a second time by the transcript. */
function replayedRecords(now: number) {
  const start = now - 10 * MINUTE;
  const records = REQUESTS.map(([id, role, model, tokens], index) =>
    usageEvent(id, role, model, tokens, start + (index + 1) * MINUTE),
  );
  return [
    ...records,
    { ...records[6]!, source: 'transcript' },
    { ...records[7]!, source: 'transcript' },
  ];
}

/**
 * A later request on a subscription plan (its response carried the plan's usage windows, so it
 * has no real cost yet): 100,000 output tokens of `claude-opus-5-5` at 20 USD per million is
 * `$2.00` of API-equivalent cost, 10% of the 1,000,000-token window, and marks the real
 * figure approximate.
 */
function planRecord(now: number) {
  return usageEvent('req_plan', 'main', 'claude-opus-5-5', [0, 0, 0, 0, 100_000], now - 10_000, {
    account: 'max-plan',
    windowHeaders: '{"anthropic-ratelimit-unified-5h-utilization":"0.4"}',
  });
}

const RATE = /^~?\$\d+\.\d{2}\/h$/;

test.describe('Status row chips on the task details page (WPAR-AREQ1, WPAR-AREQ2)', () => {
  // The first visit to the task page compiles it on the dev server.
  test.setTimeout(120_000);

  let context: TestContext;
  let sessionId: string;
  let bareSessionId: string;
  let now: number;

  test.beforeEach(async ({ request }, testInfo) => {
    const marker = `${testInfo.workerIndex}-${testInfo.testId.slice(0, 8)}-${Date.now()}`;
    sessionId = `m12a-usage-${marker}`;
    bareSessionId = `m12a-bare-${marker}`;
    now = Date.now();
    // The page's browser-side requests carry no tenant, so the mock serves them
    // from its default tenant.
    context = new TestContext(getMockApiBaseUrl(), 'default');
    const session = (id: string, prompt: string) => ({
      id,
      status: 'running',
      prompt,
      startedAt: new Date(now - 11 * MINUTE).toISOString(),
      agent: { type: 'claude', version: 'latest' },
      runtime: { type: 'local' },
    });
    await context.setSessionsState([
      session(sessionId, `Cost chips ${marker}`),
      session(bareSessionId, `No usage source ${marker}`),
    ]);
    await context.pushEvents(sessionId, replayedRecords(now));
    // The preference starts at the server's default for every test.
    const reset = await request.put(`${getMockApiBaseUrl()}/api/v1/user/preferences`, {
      data: { show_real_cost: true },
    });
    expect(reset.status()).toBe(200);
  });

  test.afterEach(async ({ request }) => {
    await request.put(`${getMockApiBaseUrl()}/api/v1/user/preferences`, {
      data: { show_real_cost: true },
    });
    await context.cleanup();
  });

  async function openPage(page: Page, id = sessionId) {
    await page.goto(`/tasks/${id}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 30_000 });
    await showInstructionsCard(page);
  }

  /**
   * The chips are drawn in the instructions card's centre group, which shows on the GUI view
   * (a session with a terminal opens on the TUI view) and only while the card is at least 540 px
   * wide. The side panels are collapsed here so the card is as wide as the viewport allows, and
   * the GUI view is selected explicitly (WebUI-PRD WPAR-AREQ1 states the widths).
   */
  async function showInstructionsCard(page: Page) {
    for (const name of ['Toggle task list', 'Toggle files panel']) {
      const toggle = page.getByRole('button', { name: new RegExp(`^${name}`) }).first();
      if (
        (await toggle.count()) > 0 &&
        (await toggle.isVisible()) &&
        (await toggle.getAttribute('aria-pressed')) === 'true'
      ) {
        await toggle.click();
      }
    }
    await page.getByRole('tab', { name: 'GUI', exact: true }).click();
    await expect(page.getByTestId('instructions-bottom-row')).toBeVisible();
  }

  /**
   * The instructions card's bottom row, where the chips are drawn (operator,
   * 2026-11-19): one group in its centre, "[model | $spent ◔]"; the rate is
   * the cost popup's, the context a pie whose figure is its tooltip.
   */
  const chipRow = (page: Page) => page.getByTestId('instructions-bottom-row');

  const chip = (page: Page, id: 'cost' | 'rate' | 'context') =>
    page.getByTestId(`status-chip-${id}`);

  test("shows cost, spending rate and context in the instructions card's bottom row in the status row order, with the Rust fixture figures", async ({
    page,
  }) => {
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
    await expect(chip(page, 'context')).toHaveAttribute('title', '3% ctx');

    // They are the bottom row's centre group, in the status row's order.
    const order = await chipRow(page).evaluate(row => {
      const center = row.querySelector('[data-testid="instructions-center"]');
      return [...(center?.querySelectorAll('[data-testid^="status-chip-"]') ?? [])].map(
        element => element.getAttribute('data-testid') ?? '',
      );
    });
    // The approved order is cost, spending rate, runway, then context (WebUI-PRD
    // WPAR-AREQ1). The runway chip needs the account service, which this fixture
    // does not run, so the centre group is cost, rate and context.
    expect(order).toEqual(['status-chip-cost', 'status-chip-rate', 'status-chip-context']);
    for (const id of ['cost', 'context'] as const) {
      await expect(chip(page, id)).toHaveJSProperty('tagName', 'BUTTON');
    }
  });

  test('a click on the cost chip opens the popup with both figures, the rate, the sparkline and the breakdowns', async ({
    page,
  }) => {
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
    await chip(page, 'cost').click();

    const popup = page.getByTestId('cost-popup');
    await expect(popup).toBeVisible();
    await expect(chip(page, 'cost')).toHaveAttribute('aria-expanded', 'true');
    await expect(page.getByTestId('show-real-cost-checkbox')).toBeChecked();
    await expect(page.getByTestId('show-real-cost-checkbox')).toBeFocused();
    // Both figures, the shown one first; an API-key session's real figure is exact.
    await expect(popup.getByTestId('cost-popup-figure-real')).toContainText('Real cost$0.61');
    await expect(popup.getByTestId('cost-popup-figure-api-equivalent')).toContainText(
      'API-equivalent cost$0.61',
    );
    await expect(popup.getByTestId('cost-popup-figure-real')).toContainText(
      'API key: real = API-equivalent (8 requests)',
    );
    // The rate in both figures, and the sparkline of 1-minute buckets.
    const rate = popup.getByTestId('cost-popup-rate');
    await expect(rate).toContainText('Spending rate (last 5 min)');
    await expect(rate.locator('dd').first()).toHaveText(RATE);
    expect(
      Number(await popup.getByTestId('cost-popup-sparkline').getAttribute('data-bucket-count')),
    ).toBeGreaterThanOrEqual(10);
    // The breakdowns, the Rust fixture's splits, found by their headings: the popup's own
    // "By model" is replaced by the page's per-model table when the page has one (TDP-AREQ24).
    const breakdown = (heading: string) =>
      popup.locator('[data-testid^="cost-popup-breakdown-"]').filter({ hasText: heading }).first();
    const byRole = breakdown('By role');
    await expect(byRole).toContainText('Main conversation$0.48');
    await expect(byRole).toContainText('Compaction$0.08');
    await expect(byRole).toContainText('Subagents$0.05');
    const byModel = popup.getByTestId('spend-by-model');
    await expect(byModel).toContainText('Opus 5.5');
    await expect(byModel).toContainText('$0.56');
    await expect(byModel).toContainText('Sonnet 5.5');
    await expect(byModel).toContainText('$0.05');
    const byKind = breakdown('By token kind');
    await expect(byKind).toContainText('Uncached input$0.02');
    await expect(byKind).toContainText('Cache reads$0.01');
    await expect(byKind).toContainText('5-minute cache writes$0.29');
    await expect(byKind).toContainText('1-hour cache writes$0.10');
    await expect(byKind).toContainText('Output$0.19');
    await expect(breakdown('By account')).toContainText('work-api$0.61');
  });

  test('the spending rate is in the cost popup', async ({ page }) => {
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
    await chip(page, 'cost').click();
    await expect(
      page.getByTestId('cost-popup').getByTestId('cost-popup-rate').locator('dd').first(),
    ).toHaveText(RATE);
  });

  test('a pushed frame changes the chips without a reload', async ({ page }) => {
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
    await expect(chip(page, 'context')).toHaveAttribute('title', '3% ctx');
    const loadedAt = await page.evaluate(() => performance.timeOrigin);

    await context.pushEvents(sessionId, [planRecord(Date.now())]);

    // The new request is on a plan with no plan-cost estimate: the real figure is the
    // API-equivalent one, marked approximate; it is 10% of the window.
    await expect(chip(page, 'cost')).toHaveText('~$2.61', { timeout: 15_000 });
    await expect(chip(page, 'context')).toHaveAttribute('title', '10% ctx');
    expect(await page.evaluate(() => performance.timeOrigin)).toBe(loadedAt);
  });

  test('toggling Show real cost changes both chips, writes the preference and survives a reload', async ({
    page,
    request,
  }) => {
    await context.pushEvents(sessionId, [planRecord(Date.now())]);
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('~$2.61', { timeout: 20_000 });

    await chip(page, 'cost').click();
    const checkbox = page.getByTestId('show-real-cost-checkbox');
    await expect(checkbox).toBeChecked();
    await checkbox.uncheck();
    // The chip switches to the API-equivalent figure at once, with no ~.
    await expect(chip(page, 'cost')).toHaveText('$2.61');
    // The alternative value is still shown in the popup, marked approximate.
    await expect(page.getByTestId('cost-popup-figure-real')).toContainText('~$2.61');
    await expect(page.getByTestId('cost-popup-figure-api-equivalent')).toContainText('$2.61');

    // Written through the preferences API, read back from the server.
    await expect
      .poll(async () => {
        const stored = await request.get(`${getMockApiBaseUrl()}/api/v1/user/preferences`);
        return ((await stored.json()) as { show_real_cost?: boolean }).show_real_cost;
      })
      .toBe(false);

    await page.reload({ waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(chip(page, 'cost')).toHaveText('$2.61', { timeout: 20_000 });
    await chip(page, 'cost').click();
    await expect(page.getByTestId('show-real-cost-checkbox')).not.toBeChecked();

    // And back on.
    await page.getByTestId('show-real-cost-checkbox').check();
    await expect(chip(page, 'cost')).toHaveText('~$2.61');
  });

  test('a viewer whose preference is not stored sees the real figure (negative control)', async ({
    page,
  }) => {
    await context.pushEvents(sessionId, [planRecord(Date.now())]);
    // The server answers an empty preferences document: nothing was ever chosen.
    await context.expectRequest({
      method: 'GET',
      urlPattern: '/api/v1/user/preferences',
      response: { status: 200, body: {} },
    });
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('~$2.61', { timeout: 20_000 });
  });

  test('Esc and a click outside close the popup', async ({ page }) => {
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });

    await chip(page, 'cost').click();
    await expect(page.getByTestId('cost-popup')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('cost-popup')).toHaveCount(0);
    await expect(chip(page, 'cost')).toBeFocused();

    await chip(page, 'context').click();
    await expect(page.getByTestId('context-popup')).toBeVisible();
    await page.getByTestId('task-details-status-bar').click({ position: { x: 2, y: 2 } });
    await expect(page.getByTestId('context-popup')).toHaveCount(0);

    // Keyboard: Enter on the focused chip opens it, and Tab stays inside the popup.
    await chip(page, 'cost').focus();
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('cost-popup')).toBeVisible();
    await page.keyboard.press('Tab');
    await expect(page.getByTestId('show-real-cost-checkbox')).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(page.getByTestId('show-real-cost-checkbox')).toBeFocused();
  });

  test('the context popup shows the usage rows', async ({ page }) => {
    await openPage(page);
    await expect(chip(page, 'context')).toHaveAttribute('title', '3% ctx', { timeout: 20_000 });
    await chip(page, 'context').click();

    const popup = page.getByTestId('context-popup');
    await expect(popup).toBeVisible();
    await expect(popup.getByTestId('context-popup-occupancy')).toHaveText(
      '3% of 1M (33,400 tokens)',
    );
    const usage = popup.getByTestId('context-popup-usage');
    // The model by its display name, the full id in its tooltip (assets/model-names.json).
    await expect(usage).toContainText('ModelOpus 5.5');
    // Each part's count and its share of the occupied tokens (the TUI's split).
    await expect(usage).toContainText('Cached30,000 (90%)');
    await expect(usage).toContainText('Written2,000 (6%)');
    await expect(usage).toContainText('Uncached300 (1%)');
    await expect(usage).toContainText('Output1,100 (3%)');
    await expect(usage).toContainText('Cached30,000');
    await expect(usage).toContainText('Written2,000');
    await expect(usage).toContainText('Uncached300');
    await expect(usage).toContainText('Output1,100');
    await expect(popup.getByTestId('context-popup-compactions')).toContainText('#11% → 3%');
  });

  test('a session with no usage source shows no figure: only the "$ —" spend chip of the agents', async ({
    page,
  }) => {
    await openPage(page, bareSessionId);
    // The stream has answered; no figure is drawn. The spend chip stays, as
    // "$ —", because its popup holds the choice of agents.
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible();
    await page.waitForTimeout(3_000);
    await expect(page.locator('[data-testid^="status-chip-"]')).toHaveCount(1);
    await expect(chip(page, 'cost')).toHaveText('$ —');
  });

  test('opens one stream, makes no one-shot or polling request, and shows money only in the allowed forms', async ({
    page,
  }) => {
    const usageRequests: string[] = [];
    page.on('request', req => {
      const url = new URL(req.url());
      if (url.pathname.endsWith('/usage-summary')) usageRequests.push(url.pathname);
      if (url.pathname.endsWith('/watch')) {
        usageRequests.push(`${url.pathname}?level=${url.searchParams.get('level')}`);
      }
    });
    await openPage(page);
    await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
    // Past several rate frames (one per 2 seconds while the rate is not zero).
    await page.waitForTimeout(7_000);
    // One detail watch stream, and no one-shot usage-summary read.
    expect(usageRequests).toEqual([`/api/v1/sessions/${sessionId}/watch?level=detail`]);

    // WUI-AREQ1: money only in the allowed forms. The cost and rate chips are the
    // page's subscription-equivalent figures (every request of the fixture is on an
    // API key, so the real figure is the API-rate one, $0.61); nothing else on the
    // page is unlabelled money, and no API-rate figure is outside a details popup.
    const money = await page.locator('body').evaluate(moneyForms);
    expect(money.unlabelled).toEqual([]);
    expect(money.apiRateOutsidePopup).toEqual([]);
    expect(money.chips).toContain('$0.61');
    for (const text of money.chips) expect(text).toMatch(/^~?\$\d+\.\d{2}(\/h)?$/);

    // Inside the cost popup the API-rate equivalents are labelled as such.
    await chip(page, 'cost').click();
    const costPopup = page.getByTestId('cost-popup');
    await expect(costPopup.getByTestId('cost-popup-figure-api-equivalent')).toContainText(
      'API-equivalent cost',
    );
    await expect(costPopup.getByTestId('spend-by-model').getByRole('heading')).toHaveText(
      /\(API-equivalent\)$/,
    );
    const withPopup = await page.locator('body').evaluate(moneyForms);
    expect(withPopup.unlabelled).toEqual([]);
    expect(withPopup.apiRateOutsidePopup).toEqual([]);
  });

  // At these widths the card is at least 540 px wide (side panels collapsed), so the centre group
  // is drawn and its chips must not overlap (WPAR-AREQ1: drawn chips never overlap where the card
  // is 540 px or wider).
  for (const width of [1280, 768]) {
    test(`at ${width}px the drawn chips do not overlap, and the popup stays on screen`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await openPage(page);
      await expect(chip(page, 'cost')).toHaveText('$0.61', { timeout: 20_000 });
      await expect(page.getByTestId('instructions-center')).toBeVisible();
      // Wait for the chips to lay out (the panels' collapse animates the card's width) before measuring.
      for (const id of ['cost', 'rate', 'context'] as const) {
        await expect(chip(page, id)).toBeVisible({ timeout: 10_000 });
      }

      const boxes = await chipRow(page).evaluate(row =>
        [...row.querySelectorAll('[data-testid^="status-chip-"], [data-testid="center-view-tabs"]')]
          .filter(child => {
            const rect = child.getBoundingClientRect();
            return rect.width > 0 && rect.height > 0;
          })
          .map(child => {
            const rect = child.getBoundingClientRect();
            return {
              id: child.getAttribute('data-testid') ?? child.tagName,
              left: rect.left,
              top: rect.top,
              right: rect.right,
              bottom: rect.bottom,
            };
          }),
      );
      // Vacuity guards: the three chips are among the measured boxes, with real size.
      const chipIds = boxes.map(box => box.id).filter(id => id.startsWith('status-chip-'));
      // The spend chips and the context, in the approved order (the runway chip is absent here).
      expect(chipIds).toEqual(['status-chip-cost', 'status-chip-rate', 'status-chip-context']);
      for (let a = 0; a < boxes.length; a += 1) {
        for (let b = a + 1; b < boxes.length; b += 1) {
          const [one, two] = [boxes[a]!, boxes[b]!];
          const disjoint =
            one.right <= two.left + 0.5 ||
            two.right <= one.left + 0.5 ||
            one.bottom <= two.top + 0.5 ||
            two.bottom <= one.top + 0.5;
          expect(disjoint, `${one.id} and ${two.id} overlap at ${width}px`).toBe(true);
        }
      }

      for (const id of ['cost', 'context'] as const) {
        await chip(page, id).click();
        const popup = page.getByTestId(`${id}-popup`);
        await expect(popup).toBeVisible();
        const box = (await popup.boundingBox())!;
        expect(box.x).toBeGreaterThanOrEqual(0);
        expect(box.x + box.width).toBeLessThanOrEqual(width + 0.5);
        await page.keyboard.press('Escape');
        await expect(popup).toHaveCount(0);
      }
    });
  }

  // The gradual removal as implemented (WebUI-PRD WPAR-AREQ1): the thresholds are checked against
  // the card's measured width at several viewport widths, so the hidden elements are asserted too.
  test('the centre group and its chips give way as the card narrows, at the documented widths', async ({
    page,
  }) => {
    for (const width of [375, 520, 600, 760, 1000, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      await openPage(page);
      const cardWidth = await page
        .getByTestId('instructions-bottom-row')
        .evaluate(row => Math.round(row.getBoundingClientRect().width));
      const centreDrawn = await page.getByTestId('instructions-center').isVisible();
      const rateDrawn = await page.getByTestId('status-chip-rate').isVisible();
      expect(centreDrawn, `centre group at ${width}px (card ${cardWidth}px)`).toBe(
        cardWidth >= 540,
      );
      expect(rateDrawn, `rate chip at ${width}px (card ${cardWidth}px)`).toBe(
        cardWidth >= 600 && centreDrawn,
      );
      if (cardWidth >= 540) {
        await expect(chip(page, 'cost')).toBeVisible();
        await expect(chip(page, 'context')).toBeVisible();
      } else {
        await expect(chip(page, 'cost')).toBeHidden();
        await expect(chip(page, 'context')).toBeHidden();
      }
    }
  });
  /**
   * M9e, the app's fallback, the WebUI half (`specs/Intents.md` § Open a session
   * popup, "Does"): the task page's `?panel=` opens the popup it names with the
   * page, with no click; `version` names no WebUI popup and opens none. The
   * desktop app opens this route when no live viewer takes a popup link.
   */
  async function openAtPanel(page: Page, panel: string) {
    await page.setViewportSize({ width: 1800, height: 1000 });
    await page.goto(`/tasks/${sessionId}?panel=${panel}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 30_000 });
    // No click: the page is as the desktop app leaves it, and a click elsewhere
    // would close the popup (an outside click closes it).
  }

  for (const panel of ['cost', 'context'] as const) {
    test(`?panel=${panel} opens the ${panel} popup with the page`, async ({ page }) => {
      await openAtPanel(page, panel);
      await expect(page.getByTestId(`${panel}-popup`)).toBeVisible({ timeout: 20_000 });
      const other = panel === 'cost' ? 'context' : 'cost';
      await expect(page.getByTestId(`${other}-popup`)).toHaveCount(0);
    });
  }

  test('?panel=version opens the page with no popup', async ({ page }) => {
    await openAtPanel(page, 'version');
    await expect(page.getByTestId('cost-popup')).toHaveCount(0);
    await expect(page.getByTestId('context-popup')).toHaveCount(0);
  });
});
