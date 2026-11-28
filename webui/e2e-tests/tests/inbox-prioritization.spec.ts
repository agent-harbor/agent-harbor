/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Inbox Prioritization M5 (Playwright e2e): the WebUI renders the server's
 * inbox order (`GET /api/v1/inbox`), walks it with ‹ Prev / Next › beside the
 * bell onto each item's task-details page, counts the cache down, shows the
 * priority chips and shows money only in WUI-AREQ1's allowed forms (here none:
 * no unlabelled amount and no API-rate figure outside a details popup); keys 1 to 4 set the shown session's
 * priority (specs/Inbox-Prioritization.md § "Navigation", § "WebUI Changes").
 *
 * The backend is the established WebUI E2E harness's mock server: the real
 * ah-rest-server router over the mock session store, whose real inbox fold,
 * selector and warmth estimate order the sessions. Sessions are seeded
 * through `/__mock__/state` and their events pushed through
 * `/__mock__/push-events`, as a recorder reports them; the server clock is
 * real, so the deadlines are minutes away.
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh (AH_E2E_WEBUI_LIVE=1).
 *
 * @tag inbox-prioritization
 * @spec specs/Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell
 */

import { expect, test, type Page } from '@playwright/test';
import { MockServerClient, TestContext } from '../test-helpers/mock-server';
import { moneyForms } from '../../app/src/test/money-forms';

const LIVE = process.env.AH_E2E_WEBUI_LIVE === '1';

// Each test seeds its own sessions (the ids carry the test's id): the mock
// server's session index is shared by the tests that run in parallel.
let WARM = '';
let HIGH = '';
let LOW = '';

/** An OpenCode session on the Claude API: a priced, token-billed surface. */
const claudeApiAgent = {
  agent: { software: 'Opencode', version: 'latest' },
  model: 'claude-sonnet-4-5',
  count: 1,
  settings: {},
};

function parked(atMs: number) {
  return { type: 'session_awaiting_input', request: 'claude-stop-hook', timestamp: atMs };
}

/** A captured request that wrote a 150,000-token prefix on a 5-minute cache. */
function captured(atMs: number) {
  return {
    type: 'llm_request',
    model: 'claude-sonnet-4-5',
    messageCount: 3,
    responseSummary: 'done',
    hasToolCalls: false,
    usage: {
      source: 'proxy_response',
      inputTokens: 20,
      outputTokens: 400,
      cacheReadInputTokens: 0,
      cacheCreationInputTokens: 150_000,
    },
    isSessionTied: true,
    timestamp: atMs,
    capture: { providerHost: 'api.anthropic.com' },
  };
}

/** This test's session ids (they carry the running test's id). */
function assignIds() {
  const suffix = test.info().testId.slice(0, 12);
  WARM = `inbox-m5-warm-${suffix}`;
  HIGH = `inbox-m5-high-${suffix}`;
  LOW = `inbox-m5-low-${suffix}`;
}

/**
 * Seed three waiting sessions in every tenant context the app may read:
 * WARM (normal, a warm cache, parked 15 s ago: raised to high), HIGH (high,
 * parked two hours ago) and LOW (low, a question 30 minutes ago). The server
 * orders them WARM, HIGH, LOW.
 */
async function seed(contexts: TestContext[]) {
  const now = Date.now();
  const sessions = [
    // Created oldest first in inbox order, so "Newest" lists them reversed
    // and "Inbox order" has something to change.
    {
      id: WARM,
      status: 'running',
      prompt: 'Warm cache task',
      agent: claudeApiAgent,
      createdAt: new Date(now - 3 * 3600_000).toISOString(),
    },
    {
      id: HIGH,
      status: 'running',
      prompt: 'High priority task',
      priority: 'high',
      createdAt: new Date(now - 2 * 3600_000).toISOString(),
    },
    {
      id: LOW,
      status: 'stopped',
      prompt: 'Low priority task',
      priority: 'low',
      createdAt: new Date(now - 3600_000).toISOString(),
    },
  ];
  for (const context of contexts) {
    await context.setSessionsState(sessions);
    await context.pushEvents(WARM, [captured(now - 20_000), parked(now - 15_000)]);
    await context.pushEvents(HIGH, [parked(now - 2 * 3600_000)]);
    await context.pushEvents(LOW, [
      {
        type: 'agent_question',
        request: 'q-low',
        kind: 'free_form',
        prompt: 'Should the low-priority job retry?',
        options: [],
        timestamp: now - 30 * 60_000,
      },
      { type: 'session_awaiting_input', request: 'q-low', timestamp: now - 30 * 60_000 },
    ]);
  }
}

async function open(page: Page, context: TestContext, path = '/dashboard') {
  await page.goto(`${path}?${new URLSearchParams(context.getQueryParams())}`, {
    waitUntil: 'domcontentloaded',
  });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
}

/**
 * One Prev / Next step onto `session`'s page: `act` (a click or a key), repeated
 * until the page is there. Between two task pages a step loads the page
 * afresh, and the access gate re-renders the shell once after hydration, so
 * an input that lands during it is lost.
 */
async function step(page: Page, act: () => Promise<unknown>, session: string) {
  await expect(async () => {
    if (!new RegExp(`/tasks/${session}`).test(page.url())) await act();
    await expect(page).toHaveURL(new RegExp(`/tasks/${session}`), { timeout: 3000 });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
  }).toPass({ timeout: 30_000 });
}

/** Seconds left on a "warm m:ss" chip. */
function secondsLeft(label: string): number {
  const match = /warm (\d+):(\d{2})/.exec(label);
  if (!match) throw new Error(`no countdown in ${JSON.stringify(label)}`);
  return Number(match[1]) * 60 + Number(match[2]);
}

test.describe('Inbox Prioritization M5', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');

  test('inbox follows the server order and explains it', async ({ page }) => {
    // Each step between task pages is a page load.
    test.setTimeout(120_000);
    const mockServer = new MockServerClient();
    assignIds();
    const context = mockServer.createTestContext('inbox-m5-order');
    await seed([context]);
    await open(page, context);

    // The bell counts the three waiting items and lists them in the server's
    // order, each with its explanation.
    await expect(page.locator('[data-testid="input-required-trigger"]:visible')).toContainText('3');
    await page.locator('[data-testid="input-required-trigger"]:visible').click();
    const rows = page.locator('[data-testid="inbox-list-item"]:visible');
    await expect(rows).toHaveCount(3);
    expect(
      await rows.evaluateAll(els => els.map(el => el.getAttribute('data-session-id'))),
    ).toEqual([WARM, HIGH, LOW]);
    await expect(rows.nth(1)).toContainText('High priority · waiting 2 hours');
    await expect(rows.nth(2)).toContainText('Should the low-priority job retry?');
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-testid="inbox-list"]:visible')).toHaveCount(0);

    // Next walks the server's order onto each item's page, with its place.
    // The access gate may re-render the shell once after hydration, so the
    // first click is retried until it lands on the settled header.
    await expect(async () => {
      await page.locator('[data-testid="inbox-next"]:visible').click();
      await expect(page).toHaveURL(new RegExp(`/tasks/${WARM}`), { timeout: 2000 });
    }).toPass();
    const strip = page.locator('[data-testid="inbox-item-strip"]:visible');
    await expect(strip.getByTestId('inbox-position')).toHaveText('1 of 3');
    // The 5-minute cache was written 20 s before seeding; how much is left
    // depends on how long the run took to get here.
    await expect(strip.getByTestId('inbox-explanation')).toHaveText(
      /^Normal priority, raised · cache warm, [0-4]:\d{2} left · stopped (just now|\d+ minutes? ago)$/,
    );

    // The countdown runs on the client, against the server's clock.
    const chip = strip.getByTestId('warmth-chip');
    await expect(chip).toHaveAttribute('data-warmth', 'warm');
    const first = secondsLeft(await chip.innerText());
    await expect.poll(async () => secondsLeft(await chip.innerText())).toBeLessThan(first);

    await step(page, () => page.locator('[data-testid="inbox-next"]:visible').click(), HIGH);
    await expect(strip.getByTestId('inbox-position')).toHaveText('2 of 3');
    await expect(strip.getByTestId('inbox-explanation')).toHaveText(
      'High priority · waiting 2 hours',
    );
    // The priority is the light before the task name, not a chip in the strip (TDP-AREQ5).
    await expect(page.locator('[data-testid="priority-light"]:visible')).toHaveAttribute(
      'data-priority',
      'high',
    );
    await expect(strip.getByTestId('priority-chip')).toHaveCount(0);

    // Alt+[ walks the visited items back, not the order (the status bar has no
    // Prev button since 2026-11-19).
    await step(page, () => page.keyboard.press('Alt+BracketLeft'), WARM);

    // An item opened from the bell's list is on screen too: LOW, last.
    await step(
      page,
      async () => {
        await page.locator('[data-testid="input-required-trigger"]:visible').click();
        await page.locator(`[data-testid="inbox-list-item"][data-session-id="${LOW}"]`).click();
      },
      LOW,
    );
    await expect(strip.getByTestId('inbox-position')).toHaveText('3 of 3');
    // Next is the top of the order without the item on screen, so it still
    // leads somewhere: back to WARM, which nobody answered.
    await expect(page.locator('[data-testid="inbox-next"]:visible')).toBeEnabled();

    // Alt+] and Alt+[ walk the inbox (in text fields too, matched on the
    // physical key). They are pressed on the dashboard: Alt+] opens the top
    // item (nothing is on screen there), Alt+[ the item visited last. A fresh load starts a new inbox
    // pass, so the way back to the dashboard is in the app.
    await open(page, context);
    await step(page, () => page.locator('body').press('Alt+BracketRight'), WARM);
    // The way back to the dashboard is the top bar's menu (TDP-AREQ8): the task
    // page has no global navbar (TDP-AREQ2).
    await page.locator('[data-testid="nav-hamburger-menu"]:visible').click();
    await page.locator('[data-testid="nav-menu-dashboard"]:visible').click();
    await expect(page).not.toHaveURL(/\/tasks\//);
    await step(page, () => page.locator('body').press('Alt+BracketLeft'), WARM);
    // No modal exists, and money only in WUI-AREQ1's allowed forms: no unlabelled
    // amount and no API-rate figure outside a details popup. These sessions report no
    // usage, so the page has no cost chip either.
    await expect(page.locator('[data-testid="input-required-modal"]:visible')).toHaveCount(0);
    expect(await page.locator('body').evaluate(moneyForms)).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: [],
    });

    // The cards carry the priority chips (none for normal).
    await open(page, context);
    const card = (id: string) =>
      page.locator(`[data-testid="task-card"][data-task-id="${id}"]`).first();
    await expect(card(HIGH).getByTestId('priority-chip')).toHaveText('High');
    await expect(card(LOW).getByTestId('priority-chip')).toHaveText('Low');
    await expect(card(WARM).getByTestId('priority-chip')).toHaveCount(0);
    await expect(card(WARM).getByTestId('warmth-chip')).toContainText('warm');
    expect(await page.locator('body').evaluate(moneyForms)).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: [],
    });

    // "Inbox order" sorts the list by the server's order. Newest first (the
    // default) lists the seeded sessions the other way round.
    const seededOrder = async () => {
      const ids = await page
        .locator('[data-testid="task-card"]')
        .evaluateAll(elements => elements.map(element => element.getAttribute('data-task-id')));
      return [...new Set(ids.filter(id => id === WARM || id === HIGH || id === LOW))];
    };
    await expect.poll(seededOrder).toEqual([LOW, HIGH, WARM]);
    await page.locator('[data-testid="sort-order"]:visible').selectOption('inbox');
    await expect.poll(seededOrder).toEqual([WARM, HIGH, LOW]);
  });

  test("priority keys set the shown session's priority", async ({ page }) => {
    const mockServer = new MockServerClient();
    assignIds();
    const context = mockServer.createTestContext('inbox-m5-keys');
    await seed([context]);
    await open(page, context, `/tasks/${LOW}`);
    await expect(page.locator('[data-testid="priority-light"]:visible')).toHaveAttribute(
      'data-priority',
      'low',
    );

    // The inline question card is on the Activity tab (a coding session
    // opens on its native terminal).
    await page.getByRole('tab', { name: 'GUI' }).click();

    // Negative control: digits typed into the answer field change nothing,
    // and no priority change is sent.
    const patches: string[] = [];
    page.on('request', request => {
      if (request.method() === 'PATCH' && request.url().includes(`/sessions/${LOW}`)) {
        patches.push(request.url());
      }
    });
    const answer = page
      .locator('[data-testid="agent-question-card"]:visible')
      .first()
      .locator('textarea')
      .first();
    await answer.click();
    await answer.pressSequentially('12');
    await expect(answer).toHaveValue('12');
    await expect(page.locator('[data-testid="priority-light"]:visible')).toHaveAttribute(
      'data-priority',
      'low',
    );
    expect(patches).toEqual([]);

    // `2` outside a text field sets high, and the chip follows.
    await answer.blur();
    await page.locator('body').press('2');
    await expect(page.locator('[data-testid="priority-light"]:visible')).toHaveAttribute(
      'data-priority',
      'high',
    );
    // Vacuity: the control did not move on its own; one PATCH carried it.
    expect(patches).toHaveLength(1);

    // The card on the dashboard shows the new level.
    await open(page, context);
    await expect(
      page
        .locator(`[data-testid="task-card"][data-task-id="${LOW}"]`)
        .first()
        .getByTestId('priority-chip'),
    ).toHaveText('High');
  });
});
