/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spend Circuit-Breakers M5, deliverable 5 (Playwright e2e): a session paused
 * by a spend circuit-breaker is a Smart Inbox item whose card shows the
 * `PausedByBudget` banner, what consumed the tripped window, the prompt-cache
 * countdown and the one-click **Approve +$10 / +$50 & Resume** actions, in
 * the bell's list and on the item's page (the session's task-details page),
 * with **Custom Top-Up…** and **Cancel Session** on the page
 * (specs/Spend-Circuit-Breakers.md § "Smart Inbox Escalation & Notification
 * Routing", § "Resuming via CLI, REST, and WebUI").
 *
 * The backend is the established WebUI E2E harness's mock server: the real
 * ah-rest-server router over the mock session store, whose real inbox fold
 * builds the `budget_approval_required` item, whose real spend ledger (an
 * in-memory database) the item's breakdown is read from, and whose real
 * approve-budget handler decides the approval. The session's events are
 * pushed through `/__mock__/push-events`, as its recorder reports the trip;
 * the settled turns are written to the ledger through
 * `/__mock__/spend-turns`, as the proxy's turn gate records them (the mock
 * runs no proxy).
 *
 * The browser is not signed in, and the mock server is a solo workspace (no
 * `[org]`): the real server refuses the approval with
 * `spend_approval_forbidden`, because only the operator's local approver
 * credential (which `ah session resume --approve-budget` presents) or an
 * authenticated owner approves there. The test asserts the card's answer to
 * that refusal, and that the session is still paused.
 *
 * Mock, justified: the second approval's response is fulfilled by the test
 * (`page.route`), because no caller the browser can be in this harness is one
 * the server accepts as an approver (see above; whether the WebUI gets an
 * approval path in solo mode is an open operator question). It checks only
 * the WebUI's half of a success:
 * the request it sends (route and body) and what it shows. The server's half
 * of a successful approval runs for real in
 * crates/ah-rest-server/tests/sdk_budget.rs and crates/ah-cli
 * `test_ah_session_resume_approve_budget_enforces_org_envelope_and_resumes`.
 *
 * ENV-GATED: requires the mock control API and SSR server provided by
 * start-servers.sh (AH_E2E_WEBUI_LIVE=1).
 *
 * @tag spend-circuit-breakers
 * @spec specs/Spend-Circuit-Breakers.md#smart-inbox-escalation--notification-routing
 */

import { randomUUID } from 'node:crypto';

import { expect, test, type Page } from '@playwright/test';
import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';
import { moneyForms } from '../../app/src/test/money-forms';

const LIVE = process.env.AH_E2E_WEBUI_LIVE === '1';

/** An OpenCode session on the Claude API: a priced, token-billed cache surface. */
const claudeApiAgent = {
  agent: { software: 'Opencode', version: 'latest' },
  model: 'claude-sonnet-4-5',
  count: 1,
  settings: {},
};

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

/** The session's own $5.00 `per_branch_usd` cap, tripped at $5.02. */
function trip(atMs: number) {
  return {
    type: 'budget_circuit_breaker_tripped',
    scope: 'branch',
    window: 'per_branch',
    unit: 'usd',
    limit: 5_000_000,
    spent: 5_020_000,
    hard_limit_percent: 100,
    suggested_top_up: 20_000 + 1_250_000,
    tripped_at_ms: atMs,
    timestamp: atMs,
  };
}

function usage(fields: Partial<Record<string, number>>) {
  return {
    uncachedInput: 0,
    cacheRead: 0,
    cacheWrite5m: 0,
    cacheWrite1h: 0,
    cacheWriteDefault: 0,
    output: 0,
    ...fields,
  };
}

async function open(page: Page, context: TestContext, path = '/dashboard') {
  await page.goto(`${path}?${new URLSearchParams(context.getQueryParams())}`, {
    waitUntil: 'domcontentloaded',
  });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
}

test.describe('Spend Circuit-Breakers M5 — budget approval in the WebUI', () => {
  test.skip(!LIVE, 'requires the SSR app + mock control API (set AH_E2E_WEBUI_LIVE=1)');

  test('e2e_webui_paused_by_budget_card_and_approval', async ({ page }) => {
    // The first visit to a task page compiles it on the dev server.
    test.setTimeout(120_000);
    const suffix = test.info().testId.slice(0, 12);
    const SESSION = `spend-m5-paused-${suffix}`;
    // The spend ledger keys a session's turns by its organization, which must
    // be a tenant id (a UUID), so this test's tenant is a fresh one rather
    // than `createTestContext`'s named tenant.
    const context = new TestContext(getMockApiBaseUrl(), randomUUID());
    const now = Date.now();
    await context.setSessionsState([
      {
        id: SESSION,
        status: 'paused_by_budget',
        prompt: 'Budget paused task',
        agent: claudeApiAgent,
        createdAt: new Date(now - 3600_000).toISOString(),
      },
    ]);
    // The recorder's trip, then the status event the server's pause writes
    // (`budget_pause::handle_trip`; the mock's pushed events reach no
    // coordinator).
    await context.pushEvents(SESSION, [
      captured(now - 20_000),
      trip(now - 10_000),
      { type: 'status', status: 'paused_by_budget', timestamp: Math.floor((now - 9_000) / 1000) },
    ]);
    // The turns the proxy settled on the branch: two models.
    const seeded = await fetch(`${getMockApiBaseUrl()}/__mock__/spend-turns`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        turns: [
          {
            sessionId: SESSION,
            role: 'implementation',
            requestId: 'turn-1',
            model: 'claude-sonnet-4-5',
            usage: usage({ uncachedInput: 20, cacheWrite5m: 150_000, output: 400 }),
            costMicrodollars: 4_500_000,
          },
          {
            sessionId: SESSION,
            role: 'implementation',
            requestId: 'turn-2',
            model: 'claude-haiku-4-5',
            usage: usage({ cacheRead: 150_000, output: 2_000 }),
            costMicrodollars: 520_000,
          },
        ],
      }),
    });
    expect(seeded.status, await seeded.text()).toBe(200);

    // The bell lists the budget item with its compact card.
    await open(page, context);
    await expect(page.locator('[data-testid="input-required-trigger"]:visible')).toContainText('1');
    await page.locator('[data-testid="input-required-trigger"]:visible').click();
    const entry = page.locator(
      `[data-testid="inbox-list-entry"][data-kind="budget_approval_required"]`,
    );
    await expect(entry).toHaveCount(1);
    const compact = entry.getByTestId('budget-pause-card');
    await expect(compact.getByTestId('budget-pause-banner')).toContainText(
      'This session per-session USD budget reached: 100% used',
    );
    await expect(compact.getByTestId('budget-cache-countdown')).toContainText('Cache warm for');
    await expect(compact.getByTestId('budget-approve-quick')).toHaveText([
      'Approve +$10 & Resume',
      'Approve +$50 & Resume',
    ]);
    await expect(compact.getByTestId('budget-cost-breakdown')).toHaveCount(0);

    // The item opens the session's page, whose card has everything.
    await expect(async () => {
      if (!page.url().includes(`/tasks/${SESSION}`)) {
        if (!(await page.locator('[data-testid="inbox-list"]:visible').count())) {
          await page.locator('[data-testid="input-required-trigger"]:visible').click();
        }
        await page.locator(`[data-testid="inbox-list-item"][data-session-id="${SESSION}"]`).click();
      }
      await expect(page).toHaveURL(new RegExp(`/tasks/${SESSION}`), { timeout: 3000 });
      await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true');
    }).toPass({ timeout: 60_000 });
    const card = page.locator(
      `[data-testid="budget-pause-card"][data-compact="false"][data-session-id="${SESSION}"]`,
    );
    await expect(card.getByTestId('budget-pause-banner')).toContainText(
      'This session per-session USD budget reached: 100% used',
    );
    await expect(card.getByTestId('budget-breakdown-row')).toHaveText([
      /^Uncached input: 20/,
      /^Cache read: 150k/,
      /^Cache write: 150k/,
      /^Output: 2\.4k/,
    ]);
    await expect(card.getByTestId('budget-top-session')).toHaveCount(1);
    await expect(card.getByTestId('budget-top-session')).toContainText('100%');
    // A USD ceiling ranks the models by what they cost: $4.50 of $5.02 is 90%.
    await expect(card.getByTestId('budget-top-model')).toHaveText([
      /^claude-sonnet-4-5 90%/,
      /^claude-haiku-4-5 10%/,
    ]);
    await expect(card.getByTestId('budget-cache-countdown')).toContainText('Cache warm for');
    await expect(card.getByTestId('budget-custom-toggle')).toBeVisible();
    await expect(card.getByTestId('budget-cancel-session')).toBeVisible();
    // WUI-AREQ1: money only in the allowed forms. The details give the real
    // (subscription-equivalent) cost, which the budget does not carry and says so,
    // and the API-rate equivalent, labelled; the top-ups are the operator's budget
    // amounts. No other amount, and no API-rate figure outside the details.
    const money = card.getByTestId('budget-spend-money');
    await expect(money.locator('dt')).toHaveText(['Real cost', 'API-equivalent cost']);
    await expect(money.locator('dd')).toHaveText([
      'not known: the budget counts its spend at API rates',
      '$5.02 of the $5.00 ceiling',
    ]);
    expect(await card.evaluate(moneyForms)).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: [],
    });

    // Approve +$10 against the real server: a solo workspace refuses a
    // browser that is nobody's local approver, and the card says how to
    // approve instead.
    const approval = page.waitForResponse(
      response =>
        response.url().includes(`/sessions/${SESSION}/approve-budget`) &&
        response.request().method() === 'POST',
    );
    await card.getByTestId('budget-approve-quick').first().click();
    const refused = await approval;
    expect(refused.status()).toBe(403);
    expect((await refused.json()).error).toBe('spend_approval_forbidden');
    await expect(card.getByTestId('budget-refusal-title')).toContainText(
      "You can't approve this budget from here",
    );
    await expect(card.getByTestId('budget-refusal-command')).toHaveText(
      `ah session resume ${SESSION} --approve-budget '+$10'`,
    );
    // Nothing was approved: the server still holds the session paused.
    const session = await fetch(
      `${getMockApiBaseUrl()}/api/v1/sessions/${SESSION}?${new URLSearchParams(context.getQueryParams())}`,
    );
    expect((await session.json()).status).toBe('paused_by_budget');

    // An approver the server accepts (fulfilled here, see the header): the
    // card sends +$50 to the session's route and reports the resume.
    let sent: unknown = null;
    await page.route(`**/sessions/${SESSION}/approve-budget**`, async route => {
      sent = route.request().postDataJSON();
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          overrideId: 'o-1',
          scope: 'branch',
          window: 'per_branch',
          unit: 'usd',
          delta: 50_000_000,
          newLimit: 55_000_000,
          spent: 5_020_000,
          approvedBy: 'owner',
          resumed: [{ sessionId: SESSION, status: 'running', woken: true }],
        }),
      });
    });
    await card.getByTestId('budget-approve-quick').nth(1).click();
    await expect(card.getByTestId('budget-approved')).toHaveText(
      'Approved +$50 by owner; 1 session resumed.',
    );
    expect(sent).toEqual({ unit: 'usd', mode: 'add', amount: 50_000_000 });
    await page.unroute(`**/sessions/${SESSION}/approve-budget**`);
  });
});
