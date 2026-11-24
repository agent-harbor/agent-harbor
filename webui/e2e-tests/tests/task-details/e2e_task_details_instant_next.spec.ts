/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1 and TDP-AREQ14 (specs/WebUI-Task-Details-Page.md): Next is a
 * visibility swap. The operator: "The UI should perform some pre-loading and
 * off-screen rendering, so when I click the Next button, this is an immediate
 * change (just something in the DOM gets hidden and another thing gets
 * unhidden)."
 *
 * The backend is the established WebUI E2E harness's mock server (the real
 * ah-rest-server router over the mock session store, whose real inbox selector
 * orders the sessions), as in `../inbox-prioritization.spec.ts`; the browser is
 * real. After the first item's page has opened and its neighbour has warmed up,
 * the test clicks Next and measures, inside the page, at the end of the first
 * animation frame after the click:
 *  - the neighbour's page is the visible one (the same element that was hidden
 *    and inert a moment earlier, now neither), with its URL in the address bar;
 *  - no network request was started since the click (fetch, XMLHttpRequest,
 *    EventSource and WebSocket are wrapped before the page loads, so a request
 *    is recorded when it is made, not when it finishes);
 *  - the document was not reloaded (a marker set on `window` survives).
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh (AH_E2E_WEBUI_LIVE=1).
 */

import { expect, test } from '@playwright/test';
import { MockServerClient } from '../../test-helpers/mock-server';

const LIVE = process.env['AH_E2E_WEBUI_LIVE'] === '1';

function parked(atMs: number) {
  return { type: 'session_awaiting_input', request: 'claude-stop-hook', timestamp: atMs };
}

test.describe('TDP-AREQ1 instant Next', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');

  test('tdp_areq1_next_click_issues_no_request', async ({ page }) => {
    test.setTimeout(120_000);
    const suffix = test.info().testId.slice(0, 12);
    const FIRST = `instant-next-a-${suffix}`;
    const SECOND = `instant-next-b-${suffix}`;
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('instant-next');
    const now = Date.now();
    await context.setSessionsState([
      {
        id: FIRST,
        status: 'running',
        prompt: 'First waiting task',
        priority: 'high',
        createdAt: new Date(now - 2 * 3600_000).toISOString(),
      },
      {
        id: SECOND,
        status: 'running',
        prompt: 'Second waiting task',
        priority: 'normal',
        createdAt: new Date(now - 3600_000).toISOString(),
      },
    ]);
    await context.pushEvents(FIRST, [parked(now - 2 * 3600_000)]);
    await context.pushEvents(SECOND, [parked(now - 3600_000)]);

    // Record every network request when it is made, before any page script runs.
    await page.addInitScript(() => {
      const w = window as unknown as { __requests: string[]; __marker?: number };
      w.__requests = [];
      const note = (kind: string, target: unknown) =>
        w.__requests.push(`${kind} ${String(target)}`);
      const realFetch = window.fetch.bind(window);
      window.fetch = (input, init) => {
        note('fetch', typeof input === 'string' ? input : ((input as Request).url ?? input));
        return realFetch(input, init);
      };
      const realOpen = XMLHttpRequest.prototype.open;
      XMLHttpRequest.prototype.open = function (this: XMLHttpRequest, ...args: unknown[]) {
        note('xhr', args[1]);
        return (realOpen as (...a: unknown[]) => void).apply(this, args);
      } as typeof XMLHttpRequest.prototype.open;
      const RealEventSource = window.EventSource;
      window.EventSource = class extends RealEventSource {
        constructor(url: string | URL, init?: EventSourceInit) {
          note('eventsource', url);
          super(url, init);
        }
      } as typeof EventSource;
      const RealWebSocket = window.WebSocket;
      window.WebSocket = class extends RealWebSocket {
        constructor(url: string | URL, protocols?: string | string[]) {
          note('websocket', url);
          super(url, protocols);
        }
      } as typeof WebSocket;
    });

    await page.goto(`/dashboard?${new URLSearchParams(context.getQueryParams())}`, {
      waitUntil: 'domcontentloaded',
    });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');

    // Open the first item through the inbox (the first Next press is a normal
    // navigation: nothing is warm before an item is on screen).
    await expect(async () => {
      await page.locator('[data-testid="inbox-next"]:visible').click();
      await expect(page).toHaveURL(new RegExp(`/tasks/${FIRST}`), { timeout: 2000 });
    }).toPass();

    // The neighbour warms up: its page is mounted, hidden and inert, and loaded.
    const warm = page.locator(`[data-testid="warm-item"][data-session-id="${SECOND}"]`);
    await expect(warm).toHaveCount(1, { timeout: 30_000 });
    await expect(warm).toHaveAttribute('hidden', '');
    await expect(warm).toHaveAttribute('inert', '');
    await expect(warm.locator('[data-testid="task-details-header"]')).toHaveCount(1, {
      timeout: 30_000,
    });
    await expect(warm.locator('[data-testid="task-details-loading"]')).toHaveCount(0);
    // Let the warm page's own start-up requests finish before the click is measured.
    await page.waitForTimeout(1500);
    await page.evaluate(() => {
      (window as unknown as { __marker?: number }).__marker = 42;
      // Tag every mounted page: the element that is shown after Next must carry the
      // tag of the one that was hidden before it, or the page was rebuilt.
      for (const el of document.querySelectorAll<HTMLElement>('[data-testid="warm-item"]')) {
        el.dataset['tag'] = `before-${el.dataset['sessionId']}`;
      }
    });

    const result = await page.evaluate(
      () =>
        new Promise<{
          requests: string[];
          shown: string[];
          shownTags: string[];
          marker: number | undefined;
          url: string;
        }>(resolve => {
          const w = window as unknown as { __requests: string[]; __marker?: number };
          const before = w.__requests.length;
          (document.querySelector('[data-testid="inbox-next"]') as HTMLButtonElement).click();
          requestAnimationFrame(() => {
            const shownEls = Array.from(
              document.querySelectorAll<HTMLElement>('[data-testid="warm-item"]'),
            ).filter(el => !el.hasAttribute('hidden') && !el.hasAttribute('inert'));
            const ids = shownEls.map(el => el.dataset['sessionId'] ?? '');
            const tags = shownEls.map(el => el.dataset['tag'] ?? 'untagged (a new element)');
            resolve({
              requests: w.__requests.slice(before),
              shown: ids,
              shownTags: tags,
              marker: w.__marker,
              url: location.pathname,
            });
          });
        }),
    );

    expect(result.shown, 'exactly the neighbour is visible after one frame').toEqual([SECOND]);
    expect(result.shownTags, 'the very element that was hidden is now shown').toEqual([
      `before-${SECOND}`,
    ]);
    expect(result.url, 'the address bar names the neighbour').toContain(`/tasks/${SECOND}`);
    expect(result.requests, 'no request was started on the click path').toEqual([]);
    expect(result.marker, 'the document was not reloaded').toBe(42);
    // The item that was left is now the previous one, and stays warm.
    await expect(page.locator(`[data-testid="warm-item"][data-session-id="${FIRST}"]`)).toHaveCount(
      1,
    );
  });
});
