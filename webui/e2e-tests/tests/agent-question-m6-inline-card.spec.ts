/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent-Question-Automation M6 — inline AGENT QUESTION card (Playwright e2e).
 *
 * e2e_webui_inline_question_card_answers_and_unblocks: a blocking
 * `SessionEvent::AgentQuestion` renders as an inline WebUI activity card that is
 * visually distinct from an async feedback card (the agent is STOPPED — blocked
 * amber/red treatment). Submitting the per-kind answer calls the answer endpoint
 * (`ApiClient.answerQuestion` → the session-scoped feedback `respond` path → the
 * production `Session::deliver` seam), and the agent unblocks and continues.
 *
 * Only the network/API boundary is mocked (session GET + events carry the
 * `agent_question` event; the respond endpoint is a stateful double). The card
 * derivation, per-kind controls, and the answer-shaping client path all run for
 * real.
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh. The WebUI E2E CI job sets AH_E2E_WEBUI_LIVE=1; focused
 * local runs must set it too. An all-skipped selection fails the harness.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const LIVE = process.env.AH_E2E_WEBUI_LIVE === '1';

const SESSION_ID = 'aqa-m6-inline-session';
const PROMPT = 'Implement the storage backend';
const REQUEST_ID = 'q-req-1';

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

test.describe('AQA M6 — inline AGENT QUESTION card', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');

  test('e2e_webui_inline_question_card_answers_and_unblocks', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('aqa-m6-inline');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    const sessions = [
      {
        id: SESSION_ID,
        status: 'paused',
        prompt: PROMPT,
        startedAt: '2026-07-03T10:00:00Z',
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
        recent_events: [AGENT_QUESTION_EVENT],
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    // Task details resolves its focused session from the task-scoped listing.
    await page.route(`**/api/v1/tasks/${SESSION_ID}/sessions`, route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: SESSION_ID,
          total: 1,
          sessions: [{ id: SESSION_ID, agent: 'claude', role: 'implementation', status: 'paused' }],
        }),
      }),
    );

    // The session GET carries the blocking question event.
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: SESSION_ID,
          status: 'paused',
          prompt: PROMPT,
          createdAt: '2026-07-03T10:00:00Z',
          recent_events: [AGENT_QUESTION_EVENT],
          links: {
            self: `/api/v1/sessions/${SESSION_ID}`,
            events: `/api/v1/sessions/${SESSION_ID}/events`,
            logs: `/api/v1/sessions/${SESSION_ID}/logs`,
          },
        }),
      }),
    );

    // The answer-submission target: session-scoped feedback respond (the
    // `Session::deliver` seam). Assert it is hit with the selected option.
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
        body: `event: session\ndata: ${JSON.stringify(AGENT_QUESTION_EVENT)}\n\n`,
      }),
    );

    await page.goto(`/tasks/${SESSION_ID}`, { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
    await expect(page.locator('[data-testid="task-details"]:visible')).toBeVisible();

    // A coding session opens on its Terminal (specs/WebUI-PRD.md, "View switch"),
    // where the agent's own TUI shows a question and takes the answer. This spec
    // is about the inline card, which lives in the Activity timeline, so the viewer
    // chooses Activity: "a click on either tab is the viewer's choice". (The mock
    // harness has no PTY, so there is no TUI to answer through.)
    await page.locator('[data-testid="center-view-tab-activity"]:visible').click();

    // The inline card renders, distinct from a feedback card.
    const card = page.locator('[data-testid="agent-question-card"]:visible');
    await expect(card).toBeVisible();
    await expect(card).toHaveAttribute('data-question-kind', 'single_choice');
    await expect(
      page.locator('[data-testid="agent-question-blocked-banner"]:visible'),
    ).toBeVisible();
    // It is NOT a feedback card.
    await expect(page.locator('[data-testid="feedback-request-card"]:visible')).toHaveCount(0);

    // Answer via the single-choice radio, then submit.
    await expect(page.locator('[data-testid="agent-question-radio"]:visible')).toHaveCount(2);
    await page
      .locator('[data-testid="agent-question-radio"]:visible')
      .filter({ hasText: 'SQLite' })
      .click();
    await page.locator('[data-testid="agent-question-submit"]:visible').click();

    // The answer reached the respond/deliver seam shaped by option id.
    await expect.poll(() => answered).not.toBeNull();
    expect(answered!.body).toMatchObject({ response: { optionIds: ['sqlite'] } });
  });

  for (const resolved of [false, true]) {
    test(`read-only share ${resolved ? 'retires resolved' : 'preserves pending'} question without composer`, async ({
      page,
    }) => {
      const context = new MockServerClient().createTestContext(`aqa-readonly-${resolved}`);
      const events = [
        AGENT_QUESTION_EVENT,
        ...(resolved
          ? [
              { type: 'session_resumed', deliverer: 'system', timestamp: 1_700_000_001 },
              { type: 'status', status: 'completed', timestamp: 1_700_000_002 },
            ]
          : []),
      ];
      try {
        await context.setSessionsState([
          {
            id: SESSION_ID,
            status: resolved ? 'completed' : 'paused',
            prompt: PROMPT,
            recent_events: events,
          },
        ]);
        // Replay recorded events through the real SSE client and timeline.
        await page.route(`**/api/v1/sessions/${SESSION_ID}/events*`, route =>
          route.fulfill({
            status: 200,
            contentType: 'text/event-stream',
            body: events
              .map(event => `event: session\ndata: ${JSON.stringify(event)}\n\n`)
              .join(''),
          }),
        );
        await page.goto(`/shared/${SESSION_ID}?${new URLSearchParams(context.getQueryParams())}`, {
          waitUntil: 'domcontentloaded',
        });
        await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
        await expect(page.locator('[data-testid="shared-session-view"]:visible')).toBeVisible();
        const card = page.locator('[data-testid="agent-question-card"]:visible');
        await expect(card).toBeVisible();
        await expect(card).toContainText('Postgres');
        await expect(card).toContainText('SQLite');
        await expect(card.getByRole('button')).toHaveCount(0);
        await expect(card.getByRole('radio')).toHaveCount(0);
        await expect(page.locator('[data-testid="agent-question-submit"]:visible')).toHaveCount(0);
        if (resolved) {
          await expect(
            page.locator('[data-testid="agent-question-blocked-banner"]:visible'),
          ).toHaveCount(0);
          await expect(
            page.locator('[data-testid="agent-question-answered"]:visible'),
          ).toBeVisible();
        } else {
          await expect(
            page.locator('[data-testid="agent-question-blocked-banner"]:visible'),
          ).toHaveText('Agent is waiting for an answer');
        }
      } finally {
        await context.cleanup();
      }
    });
  }
});
