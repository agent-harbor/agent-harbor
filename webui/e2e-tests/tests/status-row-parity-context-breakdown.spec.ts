/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12b, the task details page: the context popup's
 * breakdown rows (WPAR-AREQ2 of specs/WebUI-PRD.md; SVSB-AREQ3, § Context breakdown
 * of specs/Session-Viewer-Status-Bar.md; LRC-AREQ4 of specs/LLM-Request-Capture.md).
 *
 * What is real and what is not (specs/WebUI-Testing-Architecture.md
 * "Programmable Mock Server"):
 *
 * - Real: the SSR WebUI in a real browser, the page's REST client, the mock
 *   REST server's real usage-summary route and its watch stream (level=detail) (the usage records
 *   are the ones the Rust tests replay, as in `status-row-parity-cost-context`;
 *   the latest main request is `req_08`, and a later one pushed through
 *   `push-events` makes the server send a new frame), and the mock's captured
 *   request log, which counts the asks the server received.
 * - Fixtures, not the endpoint: the mock has no component holding a request's
 *   plaintext, so `GET /api/v1/sessions/{id}/context-breakdown` is answered by
 *   the mock-control `expectRequest` surface with the contract's bodies: the
 *   literals of `crates/ah-tui/tests/context_breakdown_endpoint.rs` (`answer`:
 *   `src/foo.rs` at lines 1-200 and 410-460, the parts, the largest results, a
 *   5-minute cache with 184.9 s left and a cost if cold of 79,240
 *   micro-dollars), and the Problem+JSON refusals of REST-Service/API.md
 *   § Context Breakdown. The counts the page shows are therefore the
 *   fixtures' own; the endpoint's counting is covered by the Rust suites
 *   (`context_breakdown_hub`, `context_breakdown_endpoint`) and the client's
 *   types against the contract by `js-libs/rest-client/tests/
 *   context-breakdown.test.ts`.
 * - Not covered (the WebUI e2e harness starts no remote proxy and no replay
 *   provider; issues/2026-11-14-webui-e2e-cannot-prove-an-account-pinned-launch-
 *   reaches-the-replayed-provider.org): the files and line ranges coming from
 *   a replayed Claude Code conversation's own tool calls through the real hub,
 *   the ask count the hub received (the count here is the mock's log and the
 *   browser's own requests), and the authorization negative control (a viewer
 *   who may not see the session gets `not available` from the real route: here
 *   the refusal is a fixture, and the assertion is only that no file name from
 *   an earlier answer reaches the page).
 * - A pushed record makes the page's next frame carry a new `context.requestId`;
 *   the page asks nothing because of it, which is asserted from both request
 *   logs.
 */

import { expect, test, type Page } from '@playwright/test';

import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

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

function replayedRecords(now: number) {
  const start = now - 10 * MINUTE;
  return REQUESTS.map(([id, role, model, tokens], index) =>
    usageEvent(id, role, model, tokens, start + (index + 1) * MINUTE),
  );
}

/** The contract's answer (`ContextBreakdown`, camelCase) for `requestId`; the Rust test's literals. */
function breakdown(sessionId: string, requestId: string, estimated: boolean, files = FOO_FILES) {
  const part = (kind: string, tokens: number) => ({ kind, tokens, estimated });
  return {
    sessionId,
    requestId,
    model: 'claude-opus-5-5',
    answeredAtMs: 1_762_500_123_456,
    computedAtMs: 1_762_500_101_000,
    window: { tokens: 200_000, source: 'catalog' },
    prompt: { tokens: 21_057 },
    output: { tokens: 287 },
    counting: {
      method: estimated ? 'claude-legacy-bpe' : 'tiktoken',
      estimated,
      reason: estimated ? 'proportional' : 'ok',
      scale: 0.97,
    },
    parts: [
      part('system', 3_120),
      part('tools', 9_410),
      part('memory', 1_850),
      part('messages', 6_677),
    ],
    toolSets: [
      { label: 'built-in', tokens: 7_010, tools: 17 },
      { label: 'mcp__playwright', tokens: 2_400, tools: 21 },
    ],
    files: files.map(file => ({ ...file, estimated })),
    filesOmitted: { count: 0, tokens: 0 },
    otherToolResults: { tokens: 840, count: 6 },
    largestItems: [
      { kind: 'toolResult', tool: 'Bash', turn: 14, tokens: 1_900, estimated },
      { kind: 'attachment', mediaType: 'image/png', turn: 3, tokens: 1_250, estimated: true },
    ],
    cache: {
      readTokens: 21_054,
      write5mTokens: 0,
      write1hTokens: 0,
      writeDefaultTokens: 0,
      uncachedTokens: 3,
      lifetime: '5m',
      expiresInMs: 184_900,
      expired: false,
    },
    costIfColdMicroUsd: 79_240,
    priceBasis: { tableVersion: '2026-11-05', model: 'claude-opus-5-5' },
  };
}

const FOO_FILES = [
  {
    path: 'src/foo.rs',
    tokens: 3_100,
    ranges: [
      { start: 1, end: 200 },
      { start: 410, end: 460 },
    ],
    rangesTruncated: false,
    access: ['read', 'edit'],
    calls: 3,
  },
  {
    path: 'CLAUDE.md',
    tokens: 1_850,
    ranges: null,
    rangesTruncated: false,
    access: ['memory'],
    calls: 1,
  },
];

const BAR_FILES = [
  {
    path: 'src/bar.rs',
    tokens: 2_000,
    ranges: [{ start: 5, end: 9 }],
    rangesTruncated: false,
    access: ['read'],
    calls: 1,
  },
];

/** A Problem+JSON refusal of the endpoint (REST-Service/API.md § Context Breakdown, Errors). */
function problem(status: number, code: string, extra: Record<string, unknown> = {}) {
  return {
    type: 'about:blank',
    title: 'Context Breakdown Unavailable',
    status,
    detail: 'The holder refused.',
    code,
    ...extra,
  };
}

test.describe('The context popup breakdown rows (WPAR-AREQ2)', () => {
  // The first visit to the task page compiles it on the dev server.
  test.setTimeout(120_000);

  let context: TestContext;
  let sessionId: string;
  let askPath: string;
  /** The asks the browser made, as path and query. */
  let asks: string[];

  test.beforeEach(async ({ page }, testInfo) => {
    const marker = `${testInfo.workerIndex}-${testInfo.testId.slice(0, 8)}-${Date.now()}`;
    sessionId = `m12b-ctx-${marker}`;
    askPath = `/api/v1/sessions/${sessionId}/context-breakdown`;
    const now = Date.now();
    context = new TestContext(getMockApiBaseUrl(), 'default');
    await context.setSessionsState([
      {
        id: sessionId,
        status: 'running',
        prompt: `Context breakdown ${marker}`,
        startedAt: new Date(now - 11 * MINUTE).toISOString(),
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
      },
    ]);
    await context.pushEvents(sessionId, replayedRecords(now));
    asks = [];
    page.on('request', request => {
      const url = new URL(request.url());
      if (url.pathname === askPath) asks.push(`${url.pathname}${url.search}`);
    });
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  /** Serves `body` for the asks whose URL holds `pattern`; the first registered pattern wins. */
  async function serve(pattern: string, status: number, body: unknown) {
    await context.expectRequest({
      method: 'GET',
      urlPattern: `${askPath}${pattern}`,
      response: { status, body },
    });
  }

  /** The asks the mock server received (its captured request log). */
  async function serverAsks(): Promise<string[]> {
    const captured = await context.verifyRequest({ method: 'GET', urlPattern: askPath });
    return captured.map(request => request.url);
  }

  async function openPage(page: Page) {
    await page.goto(`/tasks/${sessionId}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 30_000 });
  }

  const chip = (page: Page) => page.getByTestId('status-chip-context');

  async function openContextPopup(page: Page) {
    await expect(chip(page)).toHaveAttribute('title', '3% ctx', { timeout: 20_000 });
    await chip(page).click();
    const popup = page.getByTestId('context-popup');
    await expect(popup).toBeVisible();
    return popup;
  }

  test('asks on open, shows counting... under the usage rows, then the files with their line ranges first', async ({
    page,
  }) => {
    await serve('?requestId=req_08', 200, breakdown(sessionId, 'req_08', false));
    // Holds the ask open, then lets it through to the mock, so the `counting...` state is observable.
    let release!: () => void;
    const gate = new Promise<void>(resolve => {
      release = resolve;
    });
    await page.route(`**${askPath}*`, async route => {
      await gate;
      await route.continue();
    });
    await openPage(page);
    // Nothing asks before the popup opens.
    await expect(chip(page)).toHaveAttribute('title', '3% ctx', { timeout: 20_000 });
    await page.waitForTimeout(1_000);
    expect(asks).toEqual([]);

    const popup = await openContextPopup(page);
    // The usage rows are drawn at once; the endpoint's rows say `counting...`.
    await expect(popup.getByTestId('context-popup-occupancy')).toHaveText(
      '3% of 1M (33,400 tokens)',
    );
    await expect(popup.getByTestId('context-breakdown-loading')).toHaveText('counting...');
    await expect(popup.getByTestId('context-breakdown-files')).toHaveCount(0);
    release();

    const files = popup.getByTestId('context-breakdown-files');
    await expect(files).toBeVisible();
    await expect(files.locator('dt').first()).toHaveText('src/foo.rs 1-200, 410-460');
    await expect(files.locator('dd').first()).toHaveText('3.1K');
    await expect(files.locator('dt').nth(1)).toHaveText('CLAUDE.md');
    await expect(popup.getByTestId('context-breakdown-loading')).toHaveCount(0);

    const parts = popup.getByTestId('context-breakdown-parts');
    await expect(parts).toContainText('System prompt3.1K');
    await expect(parts).toContainText('Tool definitions9.4K');
    await expect(parts).toContainText('built-in (17)7.0K');
    await expect(parts).toContainText('mcp__playwright (21)2.4K');
    await expect(parts).toContainText('Memory files1.9K');
    await expect(parts).toContainText('Messages6.7K');
    const largest = popup.getByTestId('context-breakdown-largest');
    await expect(largest).toContainText('Bash result, turn 141.9K');
    await expect(largest).toContainText('image/png, turn 3~1.3K');
    await expect(largest).toContainText('Other tool results (6)840');
    const cache = popup.getByTestId('context-breakdown-cache');
    await expect(cache).toContainText('Lifetime5 minutes');
    await expect(cache.locator('dd').nth(1)).toHaveText(/^[0-3]:\d\d$/);
    await expect(cache).toContainText('Cost if cold$0.0792');
    // Exact counts: no estimate footnote.
    await expect(popup.getByTestId('context-breakdown-footnote')).toHaveCount(0);

    // Order: the usage rows, then the files first, the parts, the largest results, the cache.
    const order = await popup.evaluate(root => {
      const position = (id: string) => {
        const element = root.querySelector(`[data-testid="${id}"]`);
        return element ? [...root.querySelectorAll('*')].indexOf(element) : -1;
      };
      return [
        'context-popup-usage',
        'context-breakdown-files',
        'context-breakdown-parts',
        'context-breakdown-largest',
        'context-breakdown-cache',
      ].map(position);
    });
    expect(order.every(index => index >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);

    // The usage rows are still there, and the one ask named the latest main request.
    await expect(popup.getByTestId('context-popup-usage')).toContainText('Cached30,000');
    expect(asks).toEqual([`${askPath}?requestId=req_08`]);
    expect(await serverAsks()).toEqual([`${askPath}?requestId=req_08`]);
  });

  test('reopening the popup for the same request asks nothing', async ({ page }) => {
    await serve('?requestId=req_08', 200, breakdown(sessionId, 'req_08', false));
    await openPage(page);
    const popup = await openContextPopup(page);
    await expect(popup.getByTestId('context-breakdown-files')).toBeVisible();
    expect(asks).toHaveLength(1);

    await page.keyboard.press('Escape');
    await expect(page.getByTestId('context-popup')).toHaveCount(0);
    await chip(page).click();
    const again = page.getByTestId('context-popup');
    await expect(again).toBeVisible();
    // The kept answer is drawn at once.
    await expect(again.getByTestId('context-breakdown-files')).toContainText(
      'src/foo.rs 1-200, 410-460',
    );
    await page.waitForTimeout(1_000);
    expect(asks).toHaveLength(1);
    expect(await serverAsks()).toHaveLength(1);
  });

  test('a later main request marks the answer stale without asking, and Refresh asks again', async ({
    page,
  }) => {
    await serve('?requestId=req_plan', 200, breakdown(sessionId, 'req_plan', false, BAR_FILES));
    await serve('?requestId=req_08', 200, breakdown(sessionId, 'req_08', false));
    await openPage(page);
    const popup = await openContextPopup(page);
    await expect(popup.getByTestId('context-breakdown-files')).toContainText(
      'src/foo.rs 1-200, 410-460',
    );
    await expect(popup.getByTestId('context-breakdown-stale')).toHaveCount(0);
    expect(asks).toHaveLength(1);

    // A main request completes while the popup is open: the next frame names it.
    await context.pushEvents(sessionId, [
      usageEvent('req_plan', 'main', 'claude-opus-5-5', [0, 0, 0, 0, 100_000], Date.now() - 10_000),
    ]);
    await expect(chip(page)).toHaveAttribute('title', '10% ctx', { timeout: 15_000 });
    await expect(popup.getByTestId('context-breakdown-stale')).toHaveText(
      'stale: a newer request finished; press Refresh',
    );
    // The old rows stay; nothing was asked because the request completed.
    await expect(popup.getByTestId('context-breakdown-files')).toContainText('src/foo.rs');
    await page.waitForTimeout(2_500);
    expect(asks).toHaveLength(1);
    expect(await serverAsks()).toHaveLength(1);

    await popup.getByTestId('context-breakdown-refresh').click();
    await expect(popup.getByTestId('context-breakdown-files')).toContainText('src/bar.rs 5-9');
    await expect(popup.getByTestId('context-breakdown-stale')).toHaveCount(0);
    await expect(popup.getByTestId('context-breakdown-files')).not.toContainText('src/foo.rs');
    expect(asks).toEqual([`${askPath}?requestId=req_08`, `${askPath}?requestId=req_plan`]);
    expect(await serverAsks()).toEqual(asks);
  });

  test('shows ~ for estimated counts, with a footnote', async ({ page }) => {
    await serve('?requestId=req_08', 200, breakdown(sessionId, 'req_08', true));
    await openPage(page);
    const popup = await openContextPopup(page);
    const files = popup.getByTestId('context-breakdown-files');
    await expect(files.locator('dd').first()).toHaveText('~3.1K');
    await expect(popup.getByTestId('context-breakdown-parts')).toContainText('System prompt~3.1K');
    await expect(popup.getByTestId('context-breakdown-footnote')).toContainText('~ estimated');
  });

  const refusals: Array<[string, number, Record<string, unknown>, string]> = [
    [
      '409',
      409,
      problem(409, 'request_superseded', { latestRequestId: 'req_09' }),
      'a newer request finished; press Refresh',
    ],
    ['503', 503, problem(503, 'holder_unreachable'), 'the proxy did not answer'],
    [
      'an ended session (410)',
      410,
      problem(410, 'body_unavailable', { reason: 'session_ended' }),
      'the session has ended, so its request is no longer held',
    ],
    ['not available (404)', 404, problem(404, 'session_not_found'), 'not available'],
  ];

  for (const [name, status, body, words] of refusals) {
    test(`a ${name} refusal is shown in words without hiding the usage rows`, async ({ page }) => {
      await serve('?requestId=req_08', status, body);
      await openPage(page);
      const popup = await openContextPopup(page);
      await expect(popup.getByTestId('context-breakdown-error')).toHaveText(words);
      // The usage rows are untouched, and no file name reaches the page.
      await expect(popup.getByTestId('context-popup-occupancy')).toHaveText(
        '3% of 1M (33,400 tokens)',
      );
      await expect(popup.getByTestId('context-popup-usage')).toContainText('Cached30,000');
      await expect(popup.getByTestId('context-breakdown-files')).toHaveCount(0);
      await expect(page.locator('body')).not.toContainText('src/foo.rs');
      // Refresh is offered, and the page asked once.
      await expect(popup.getByTestId('context-breakdown-refresh')).toBeEnabled();
      expect(asks).toHaveLength(1);
    });
  }

  test('a refusal does not leak a file name an earlier answer carried (negative control)', async ({
    page,
  }) => {
    await serve('?requestId=req_plan', 404, problem(404, 'session_not_found'));
    await serve('?requestId=req_08', 200, breakdown(sessionId, 'req_08', false));
    await openPage(page);
    const popup = await openContextPopup(page);
    await expect(popup.getByTestId('context-breakdown-files')).toContainText('src/foo.rs');

    await context.pushEvents(sessionId, [
      usageEvent('req_plan', 'main', 'claude-opus-5-5', [0, 0, 0, 0, 100_000], Date.now() - 10_000),
    ]);
    await expect(chip(page)).toHaveAttribute('title', '10% ctx', { timeout: 15_000 });
    await popup.getByTestId('context-breakdown-refresh').click();
    await expect(popup.getByTestId('context-breakdown-error')).toHaveText('not available');
    await expect(page.locator('body')).not.toContainText('src/foo.rs');
    await expect(page.locator('body')).not.toContainText('CLAUDE.md');
  });
});
