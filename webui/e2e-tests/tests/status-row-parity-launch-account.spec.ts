/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12d — WebUI parity: the account picker at task
 * launch (WPAR-AREQ4 of specs/WebUI-PRD.md, ACCP-AREQ2 of
 * specs/Credentials-Management.md).
 *
 * The task entry card's Advanced Options modal has an Account row per agent of
 * the draft. A row opens the web account picker over what
 * `GET /api/v1/account-picker` answers; choosing an account pins that agent's
 * launch (`agents[].settings.account`), choosing a non-default Auto entry names
 * a strategy (`settings.accountsStrategy`), and a row left on the default adds
 * neither key.
 *
 * What is real and what is not (specs/WebUI-Testing-Architecture.md
 * "Programmable Mock Server"):
 *
 * - Real: the SSR WebUI in a real browser, the real draft store (the draft is
 *   created through the production `POST /api/v1/drafts`), the page's own
 *   request to create the task, and the mock REST server's request log, which
 *   is where the launch body is read back from.
 * - Real too: the browser signs in through `/api/v1/auth/ui-login`, because the
 *   picker's endpoint is an SDS5 data endpoint behind that gate.
 * - Doubled through the mock-control `expectRequest` surface, once per test:
 *   `GET /api/v1/account-picker` answers the contract-typed fixture below, and
 *   `POST /api/v1/tasks` answers `201` with a task response. Neither stands
 *   for page state: every assertion is on the recorded request body or on the
 *   page's reaction to the endpoint's items.
 * - NOT covered here: the plan's verification against the real hub and a remote
 *   proxy with two enrolled accounts and a replayed provider, where the replay
 *   server sees the pinned account's credential and the other agent's session
 *   takes the scored selection's account. The WebUI e2e harness starts no
 *   remote proxy and no agent session, so that half (a launch actually binding
 *   to the account, which is the server's and the proxy's behaviour) is
 *   recorded in
 *   issues/2026-11-14-webui-e2e-cannot-prove-an-account-pinned-launch-reaches-the-replayed-provider.org.
 *
 * Every account name and figure below is an invented fixture.
 */

import { expect, test, type Page } from '@playwright/test';
import type { AccountPickerItems } from '@agent-harbor/rest-client';

import { signInWebUi } from '../test-helpers/account-limits';
import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MINUTE = 60_000;

/** The endpoint's answer for an agent: two Auto entries, a usable and a limited account. */
function pickerItems(agent: string): AccountPickerItems {
  return {
    agent,
    pinned: false,
    strategies: [
      {
        name: 'balanced',
        title: 'Balanced (default)',
        description: 'Prefers preferred accounts, then weighs load, health and usage windows',
        default: true,
      },
      {
        name: 'highest-limit',
        title: 'Highest limit',
        description: 'The account with the most headroom first',
        default: false,
      },
      {
        name: 'round-robin',
        title: 'Round robin',
        description: 'The least recently used account first',
        default: false,
      },
    ],
    accounts: [
      {
        account: `${agent}-work`,
        plan: 'Max 20x',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: Date.now() + 65 * MINUTE,
        disabled: null,
      },
      {
        account: `${agent}-personal`,
        plan: 'Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0 },
        resetsAtMs: Date.now() + 12 * MINUTE,
        disabled: {
          reason: 'limited',
          message: '5-hour limit, resets in 12m',
          untilMs: Date.now() + 12 * MINUTE,
        },
      },
    ],
  };
}

/** The body of the launch the page sent, as the mock's request log recorded it. */
interface LaunchBody {
  prompt: string;
  agents: Array<{ type: string; version: string; settings?: Record<string, unknown> }>;
}

test.describe('Launch account picker (WPAR-AREQ4, ACCP-AREQ2)', () => {
  let context: TestContext;
  let draftId: string;
  let prompt: string;

  test.beforeEach(async ({ page, request, baseURL }, testInfo) => {
    prompt = `Account picker launch ${testInfo.workerIndex}-${testInfo.retry}-${Date.now()}`;
    // The page's browser-side requests carry no tenant, so the mock serves them
    // from its default tenant; the context removes only what it registered.
    context = new TestContext(getMockApiBaseUrl(), 'default');
    for (const agent of ['claude', 'codex']) {
      await context.expectRequest({
        method: 'GET',
        urlPattern: `/api/v1/account-picker?agent=${agent}`,
        response: { status: 200, body: pickerItems(agent) },
      });
    }
    await context.expectRequest({
      method: 'POST',
      urlPattern: '/api/v1/tasks',
      response: {
        status: 201,
        body: {
          task_id: 'm12d-task',
          session_ids: ['m12d-session-1', 'm12d-session-2'],
          status: 'queued',
          links: {
            self: '/api/v1/tasks/m12d-task',
            events: '/api/v1/tasks/m12d-task/events',
            logs: '/api/v1/tasks/m12d-task/logs',
          },
        },
      },
    });

    // A draft with two agents, through the production draft contract.
    const created = await request.post('/api/v1/drafts', {
      data: {
        prompt,
        repo: { mode: 'none' },
        agents: [
          { type: 'claude', version: 'latest', instances: 1 },
          { type: 'codex', version: 'latest', instances: 1 },
        ],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      },
    });
    expect(created.status()).toBe(200);
    draftId = ((await created.json()) as { id: string }).id;

    // The picker's endpoint is a data endpoint (SDS5): the browser signs in as
    // `ah webui --open` signs it in, through the real login exchange.
    await signInWebUi(page.context(), baseURL!);

    await page.goto('/dashboard', { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });
    await expect(page.locator(`#draft-task-${draftId}`)).toHaveCount(1, { timeout: 15_000 });
  });

  test.afterEach(async ({ request }) => {
    // A launched draft is already deleted by the page; either answer is fine.
    const removed = await request.delete(`/api/v1/drafts/${draftId}`);
    expect([204, 404]).toContain(removed.status());
    await context.cleanup();
  });

  const card = (page: Page) => page.locator(`#draft-task-${draftId}`);

  /** Open the card's Advanced Options modal. */
  async function openOptions(page: Page) {
    await card(page).getByRole('button', { name: 'Launch options', exact: true }).click();
    await expect(page.getByTestId('launch-options-apply')).toBeVisible();
  }

  /** Open the picker of the Account row `row` and wait for the endpoint's items. */
  async function openPicker(page: Page, row: number) {
    await page.getByTestId(`launch-account-row-${row}`).click();
    await expect(page.getByTestId('account-picker')).toBeVisible();
    await expect(page.getByTestId('account-picker-option')).not.toHaveCount(0);
  }

  /** Apply the options (which launches) and read the launch body from the mock's log. */
  async function applyAndReadLaunch(page: Page): Promise<LaunchBody> {
    await page.getByTestId('launch-options-apply').click();
    let found: LaunchBody | undefined;
    await expect
      .poll(
        async () => {
          const requests = await context.verifyRequest({
            method: 'POST',
            urlPattern: '/api/v1/tasks',
          });
          for (const captured of requests) {
            const body = captured.body ? (JSON.parse(captured.body) as LaunchBody) : undefined;
            if (body?.prompt === prompt) found = body;
          }
          return found !== undefined;
        },
        { message: 'the mock server logged the launch the page sent', timeout: 15_000 },
      )
      .toBe(true);
    return found!;
  }

  test('a two-agent draft shows two Account rows, on the default Auto entry', async ({ page }) => {
    await openOptions(page);

    await expect(page.getByTestId(/^launch-account-row-\d+$/)).toHaveCount(2);
    await expect(page.getByTestId('launch-account-row-0')).toHaveText('Auto · balanced');
    await expect(page.getByTestId('launch-account-row-1')).toHaveText('Auto · balanced');
    await expect(page.getByTestId('launch-account-section')).toContainText('Account (claude)');
    await expect(page.getByTestId('launch-account-section')).toContainText('Account (codex)');
  });

  test('choosing an account for one agent launches with agents[0].settings.account only', async ({
    page,
  }) => {
    await openOptions(page);
    await openPicker(page, 0);

    // The picker lists what the endpoint answered, in its order: Auto entries,
    // then the accounts; the filter box has focus on opening.
    await expect(page.getByTestId('account-picker-filter')).toBeFocused();
    const optionIds = await page
      .getByTestId('account-picker-option')
      .evaluateAll(options => options.map(option => option.getAttribute('data-option-id')));
    expect(optionIds).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'auto:round-robin',
      'account:claude-work',
      'account:claude-personal',
    ]);

    // A click chooses at once: there is no confirm step.
    await page.getByTestId('account-picker-option').nth(3).click();
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('launch-account-row-0')).toHaveText('claude-work');
    await expect(page.getByTestId('launch-account-row-1')).toHaveText('Auto · balanced');

    const body = await applyAndReadLaunch(page);
    expect(body.agents).toHaveLength(2);
    expect(body.agents[0]).toMatchObject({ type: 'claude', settings: { account: 'claude-work' } });
    expect(body.agents[0]?.settings).toEqual({ account: 'claude-work' });
    // The other agent carries neither key.
    expect(body.agents[1]?.type).toBe('codex');
    expect(body.agents[1]?.settings).toBeUndefined();
  });

  test('a limited account cannot be chosen and the launch carries none', async ({ page }) => {
    await openOptions(page);
    await openPicker(page, 0);

    const limited = page.locator(
      '[data-testid="account-picker-option"][data-option-id="account:claude-personal"]',
    );
    // Listed, in its place, disabled, with the server's reason readable.
    await expect(limited).toHaveAttribute('aria-disabled', 'true');
    await expect(limited).toContainText('5-hour limit, resets in 12m');
    const reasonId = await limited.getAttribute('aria-describedby');
    await expect(page.locator(`[id="${reasonId}"]`)).toHaveText('5-hour limit, resets in 12m');

    // A click chooses nothing and leaves the picker open. Playwright treats an
    // aria-disabled row as not clickable, so the click is forced: it is the
    // user's click on the disabled row that is under test.
    await limited.click({ force: true });
    await expect(page.getByTestId('account-picker')).toBeVisible();

    // Neither does Enter on it, with the highlight resting on it.
    await page.getByTestId('account-picker-filter').fill('personal');
    await expect(limited).toHaveAttribute('aria-selected', 'true');
    await expect(page.getByTestId('account-picker-hint')).toHaveText('5-hour limit, resets in 12m');
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker')).toBeVisible();

    // Esc closes without choosing, and the row is as it was.
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('launch-account-section')).toBeVisible();
    await expect(page.getByTestId('launch-account-row-0')).toHaveText('Auto · balanced');

    const body = await applyAndReadLaunch(page);
    for (const agent of body.agents) {
      expect(agent.settings).toBeUndefined();
    }
  });

  test('a row left on the default adds neither account nor accountsStrategy', async ({ page }) => {
    await openOptions(page);
    const body = await applyAndReadLaunch(page);

    expect(body.agents.map(agent => agent.type)).toEqual(['claude', 'codex']);
    expect(JSON.stringify(body)).not.toContain('"account"');
    expect(JSON.stringify(body)).not.toContain('accountsStrategy');
    for (const agent of body.agents) {
      expect(agent.settings).toBeUndefined();
    }
  });

  test('choosing the default Auto entry adds neither key either', async ({ page }) => {
    await openOptions(page);
    await openPicker(page, 1);
    // The default strategy is the endpoint's first entry.
    await page.getByTestId('account-picker-option').first().click();
    await expect(page.getByTestId('launch-account-row-1')).toHaveText('Auto · balanced');

    const body = await applyAndReadLaunch(page);
    expect(JSON.stringify(body)).not.toContain('"account"');
    expect(JSON.stringify(body)).not.toContain('accountsStrategy');
  });

  test('an Auto entry other than the default names its strategy, chosen by keyboard', async ({
    page,
  }) => {
    await openOptions(page);
    await openPicker(page, 1);

    // j and k are text while the filter box has the focus, navigation after Tab.
    const filter = page.getByTestId('account-picker-filter');
    await page.keyboard.type('j');
    await expect(filter).toHaveValue('j');
    await filter.fill('');
    await page.keyboard.press('Tab');
    await page.keyboard.press('j');
    await expect(page.getByTestId('account-picker-option').nth(1)).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('launch-account-row-1')).toHaveText('Auto · highest-limit');

    const body = await applyAndReadLaunch(page);
    expect(body.agents[0]?.settings).toBeUndefined();
    expect(body.agents[1]).toMatchObject({
      type: 'codex',
      settings: { accountsStrategy: 'highest-limit' },
    });
    expect(body.agents[1]?.settings).not.toHaveProperty('account');
  });
});
