/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12a, the dashboard half: the compact cost chip on
 * each task card (its cost in subscription-equivalent dollars, WUI-AREQ1; WPAR-AREQ1 of specs/WebUI-PRD.md, and
 * the card chip's data source of specs/REST-Service/API.md § list sessions and
 * § Session watch streams).
 *
 * What is real and what is not (specs/WebUI-Testing-Architecture.md
 * "Programmable Mock Server"):
 *
 * - Real: the SSR WebUI in a real browser on the dashboard, and the mock REST
 *   server's production handlers: `GET /api/v1/sessions` (whose items carry the
 *   `cost` field of `SessionListCost`), the usage-summary and watch routes it
 *   mounts, and `GET`/`PUT /api/v1/user/preferences`. The usage records are the
 *   Rust fixture's (the same replayed session as status-row-parity-cost-context
 *   .spec.ts), pushed through the mock-control `push-events` surface, so the
 *   `$0.61` the card shows was computed by the server's `ah_llm_cost`.
 * - Mocked by the test: the session states (`setSessionsState`) and the usage
 *   records (`pushEvents`). Both are the input the server reads; nothing the page
 *   asserts is produced by the test itself.
 * - Not covered here, and why: the HTTP/2 card stream. Playwright runs the
 *   dashboard over the local HTTP/1.1 server, where the card takes the list
 *   fallback and opens no stream (webui/app/src/components/task-feed/session/
 *   useSessionCardWatch.ts; the transport decision is `WatchTransportGate`).
 *   This spec therefore asserts that over HTTP/1.1 a card opens no watch stream
 *   and makes no usage-summary request, and that its chip comes from the list.
 *   That a card opens a `level=card` stream only while visible, once over HTTP/2,
 *   is asserted by the view-model tests in
 *   webui/app/src/viewmodel/__tests__/watch-stream-vm.test.ts
 *   ("opens nothing while hidden, opens once when visible, and asks for the card
 *   level"), which run the same class against a fake stream.
 * - `AH_USER_PREFERENCES_PATH` keeps the mock's preferences file in the run's
 *   directory (start-servers.sh), so the preference this spec reads never
 *   reaches the developer's own file.
 */

import { expect, test } from '@playwright/test';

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
  };
}

/** The replayed session: request `i` completes `i + 1` minutes after `now - 10 minutes`; req_07 and req_08 are reported a second time by the transcript. */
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

test.describe('Task card compact cost chip on the dashboard (WPAR-AREQ1, WUI-AREQ1)', () => {
  test.setTimeout(120_000);

  let context: TestContext;
  let withUsageId: string;
  let withoutUsageId: string;
  let withUsagePrompt: string;
  let withoutUsagePrompt: string;

  test.beforeEach(async ({ request }, testInfo) => {
    const marker = `${testInfo.workerIndex}-${testInfo.testId.slice(0, 8)}-${Date.now()}`;
    withUsageId = `m12a-card-usage-${marker}`;
    withoutUsageId = `m12a-card-bare-${marker}`;
    withUsagePrompt = `Card with usage ${marker}`;
    withoutUsagePrompt = `Card without usage ${marker}`;
    const now = Date.now();
    // The page's browser-side requests carry no tenant, so the mock serves them
    // from its default tenant (as status-row-parity-cost-context.spec.ts does).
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
      session(withUsageId, withUsagePrompt),
      session(withoutUsageId, withoutUsagePrompt),
    ]);
    await context.pushEvents(withUsageId, replayedRecords(now));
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

  /** The dashboard card whose title is `prompt`. */
  const cardFor = (page: import('@playwright/test').Page, prompt: string) =>
    page.locator('[data-testid="task-card"]').filter({ hasText: prompt });

  test('the card with usage shows the cost figure, and the card without usage shows no chip', async ({
    page,
  }) => {
    // The dashboard reads its list for the mock's tenant from the query parameters.
    await context.gotoWithMockData(page, '/');
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    const withUsage = cardFor(page, withUsagePrompt);
    const withoutUsage = cardFor(page, withoutUsagePrompt);
    await expect(withUsage).toBeVisible({ timeout: 30_000 });
    await expect(withoutUsage).toBeVisible({ timeout: 30_000 });

    // The Rust fixture's real figure, $0.61, with no approximate mark (the default is Show real cost).
    await expect(withUsage.getByTestId('session-cost-chip')).toHaveText('$0.61', {
      timeout: 20_000,
    });
    // No chip on a card without a usage source (no cost in its list item).
    await expect(withoutUsage.getByTestId('session-cost-chip')).toHaveCount(0);
    // The card carries no rate chip and no popup, only the compact cost figure.
    await expect(withUsage.getByTestId('status-chip-rate')).toHaveCount(0);
    await expect(withUsage.getByTestId('status-chip-cost')).toHaveCount(0);
  });

  test('over HTTP/1.1 a card opens no watch stream and no usage-summary request, and its chip comes from the list', async ({
    page,
  }) => {
    const watchRequests: string[] = [];
    const summaryRequests: string[] = [];
    // The most watch streams open at once. While the transport is undecided the page
    // allows one probe at a time (WatchTransportGate); a probe that closes unanswered
    // frees the next card to probe, so the total may exceed one and the concurrency may not.
    let openWatch = 0;
    let maxOpenWatch = 0;
    const isWatch = (url: string) => url.includes('/watch?level=');
    page.on('request', req => {
      const url = req.url();
      if (isWatch(url)) {
        watchRequests.push(url);
        openWatch += 1;
        maxOpenWatch = Math.max(maxOpenWatch, openWatch);
      }
      if (url.includes('/usage-summary')) summaryRequests.push(url);
    });
    const closeWatch = (req: import('@playwright/test').Request) => {
      if (isWatch(req.url())) openWatch -= 1;
    };
    page.on('requestfinished', closeWatch);
    page.on('requestfailed', closeWatch);

    // The dashboard reads its list for the mock's tenant from the query parameters.
    await context.gotoWithMockData(page, '/');
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(cardFor(page, withUsagePrompt).getByTestId('session-cost-chip')).toHaveText(
      '$0.61',
      { timeout: 20_000 },
    );
    // Give any card stream the chance to open after the chip shows.
    await page.waitForTimeout(500);

    // While the transport is undecided at most one `level=card` probe is open at a time;
    // the page then stays on the list fallback. No card opens a `detail` stream and no
    // one-shot summary is made.
    expect(maxOpenWatch).toBeLessThanOrEqual(1);
    for (const url of watchRequests) expect(url).toContain('level=card');
    expect(summaryRequests).toEqual([]);
  });

  test('the card shows money only in its subscription-equivalent chip, and a click on the chip selects the card as a click on the card does', async ({
    page,
  }) => {
    await context.gotoWithMockData(page, '/');
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    const card = cardFor(page, withUsagePrompt);
    const chip = card.getByTestId('session-cost-chip');
    await expect(chip).toHaveText('$0.61', { timeout: 20_000 });

    // WUI-AREQ1: the card's one money form is its chip, the subscription-equivalent
    // figure (the fixture's requests are on an API key, so it equals the API-rate one).
    // No other amount, no rate, and no API-rate figure: a card has no details popup.
    expect(await card.evaluate(moneyForms)).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: ['$0.61'],
    });

    // A click on the chip selects the card, as a click on the card does (the chip's
    // click bubbles to the card's selection handler), and does not navigate away.
    await expect(card).toHaveAttribute('aria-selected', 'false');
    const url = page.url();
    await chip.click();
    await expect(card).toHaveAttribute('aria-selected', 'true');
    expect(page.url()).toBe(url);
  });
});
