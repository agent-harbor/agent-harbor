/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent-Question-Automation M6 — inbox-on-stop (Playwright e2e).
 *
 * e2e_webui_stopped_question_routes_to_input_required_inbox: a session that
 * stopped/parked (Dormant) on an unanswered blocking `agent_question` appears in
 * the inbox: the bell counts it in the `blocked` (agent stopped) level, and
 * Next opens its task-details page (the Input Required Modal is retired,
 * specs/Inbox-Prioritization.md § "Navigation: Prev and Next beside the Bell").
 * Answering it there uses the same answer path as every inline card
 * (`ApiClient.answerQuestion` → session-scoped feedback `respond` →
 * `Session::deliver`), which unblocks (and resumes) the session.
 *
 * Only the network/API boundary is mocked (the respond endpoint and the page's
 * event stream). The session's events are pushed into the mock server, whose
 * real inbox fold and order (`GET /api/v1/inbox`) route it; the answer-shaping
 * client path runs for real.
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh. The WebUI E2E CI job sets AH_E2E_WEBUI_LIVE=1; focused
 * local runs must set it too. An all-skipped selection fails the harness.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const LIVE = process.env.AH_E2E_WEBUI_LIVE === '1';

const SESSION_ID = 'aqa-m6-inbox-session';
const TASK_TITLE = 'Blocked-on-question task';
const REQUEST_ID = 'q-req-inbox-1';

const AGENT_QUESTION_EVENT = {
  type: 'agent_question',
  request: REQUEST_ID,
  kind: 'single_choice',
  prompt: 'Which database should the module use?',
  options: [
    { id: 'pg', label: 'Postgres' },
    { id: 'sqlite', label: 'SQLite' },
  ],
  timestamp: 1_700_000_000,
};

test.describe('AQA M6 — inbox-on-stop', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');

  test('e2e_webui_stopped_question_routes_to_input_required_inbox', async ({ page }) => {
    // The first visit to a task page compiles it on the dev server.
    test.setTimeout(120_000);
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('aqa-m6-inbox');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    // A stopped/dormant session parked on an unanswered blocking question.
    const sessions = [
      {
        id: SESSION_ID,
        status: 'stopped',
        prompt: TASK_TITLE,
        startedAt: '2026-07-03T10:00:00Z',
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
        recent_events: [AGENT_QUESTION_EVENT],
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);
    // The question and the park, as the recorder reports them.
    const parked = [
      AGENT_QUESTION_EVENT,
      { type: 'session_awaiting_input', request: REQUEST_ID, timestamp: 1_700_000_000 },
    ];
    await context.pushEvents(SESSION_ID, parked);
    await defaultContext.pushEvents(SESSION_ID, parked);

    let answered: { url: string; body: unknown } | null = null;
    await page.route(
      new RegExp(`/api/v1/sessions/${SESSION_ID}/feedback/${REQUEST_ID}/respond$`),
      async route => {
        answered = {
          url: route.request().url(),
          body: JSON.parse(route.request().postData() ?? '{}'),
        };
        await route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
      },
    );

    await page.route(`**/api/v1/sessions/${SESSION_ID}/events*`, route =>
      route.fulfill({
        status: 200,
        contentType: 'text/event-stream',
        body: [
          AGENT_QUESTION_EVENT,
          { type: 'status', sessionId: SESSION_ID, status: 'stopped', ts: '2026-07-03T10:01:00Z' },
        ]
          .map(event => `event: session\ndata: ${JSON.stringify(event)}\n\n`)
          .join(''),
      }),
    );
    // The task page's status bar shows the inbox place ("1 of 1") in its
    // start group, which the frame's footer shows from the 2xl breakpoint
    // (1536 px; PageStatusBar), so the window is that wide.
    await page.setViewportSize({ width: 1600, height: 900 });
    await page.goto(`/dashboard?${new URLSearchParams(context.getQueryParams())}`, {
      waitUntil: 'domcontentloaded',
    });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');

    // The bell counts the blocked (agent-stopped) session.
    const indicator = page.locator('[data-testid="input-required-indicator"]:visible');
    await expect(indicator).toBeVisible();
    await expect(page.locator('[data-testid="input-required-trigger"]:visible')).toContainText('1');

    // Next opens the item on its own page; no modal exists any more.
    // The access gate may re-render the shell once after hydration, so the
    // first click is retried until it lands on the settled header. A click
    // that landed disables Next (the item is the place now) while the dev
    // server may still be compiling the task page, so it is not clicked again.
    const next = page.locator('[data-testid="inbox-next"]:visible');
    await expect(async () => {
      if (await next.isEnabled()) await next.click();
      await expect(page).toHaveURL(new RegExp(`/tasks/${SESSION_ID}`), { timeout: 2000 });
    }).toPass();
    await expect(page.locator('[data-testid="input-required-modal"]:visible')).toHaveCount(0);
    const strip = page.locator('[data-testid="inbox-item-strip"]:visible');
    await expect(strip).toContainText('1 of 1');

    // A coding session opens on its native terminal (the WebUI terminal
    // bridge); the inline card is on the Activity tab.
    await page.getByRole('tab', { name: 'GUI' }).click();
    // Answer the single-choice question on its inline card.
    const card = page.locator('[data-testid="agent-question-card"]:visible').first();
    await expect(card).toContainText('Which database should the module use?');
    await card.getByRole('radio', { name: 'SQLite' }).click();
    await card.getByTestId('agent-question-submit').click();

    // The answer reached the same respond/deliver seam.
    await expect.poll(() => answered).not.toBeNull();
    expect(answered!.body).toMatchObject({ response: { optionIds: ['sqlite'] } });
  });
});
