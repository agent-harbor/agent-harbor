/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent-Question-Automation M6 — inbox-on-stop (Playwright e2e).
 *
 * e2e_webui_stopped_question_routes_to_input_required_inbox: a session that
 * stopped/parked (Dormant) on an unanswered blocking `agent_question` appears in
 * the Input-Required inbox in the `blocked` bucket (ahead of async feedback).
 * Answering it from the inbox uses the same answer path as the inline card
 * (`ApiClient.answerQuestion` → session-scoped feedback `respond` →
 * `Session::deliver`), which unblocks (and resumes) the session.
 *
 * Only the network/API boundary is mocked (sessions list + the respond
 * endpoint). The blocked-bucket routing and the answer-shaping client path run
 * for real.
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
    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`, {
      waitUntil: 'domcontentloaded',
    });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');

    // The Input-Required indicator surfaces the blocked (agent-stopped) session.
    const indicator = page.getByTestId('input-required-indicator');
    await expect(indicator).toBeVisible();
    await page.getByTestId('input-required-trigger').click();

    // The inbox modal shows the blocked question ahead of async feedback.
    const modal = page.getByTestId('input-required-modal');
    await expect(modal).toBeVisible();
    await expect(modal).toContainText(TASK_TITLE);
    await expect(modal).toContainText('Agent has stopped and is waiting for your input');

    // Answer the single-choice question from the inbox.
    await modal.getByRole('radio', { name: 'SQLite' }).click();
    await modal.getByTestId('agent-question-submit').click();

    // The answer reached the same respond/deliver seam.
    await expect.poll(() => answered).not.toBeNull();
    expect(answered!.body).toMatchObject({ response: { optionIds: ['sqlite'] } });
  });
});
