/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12c, the task details page: the runway chip, the
 * account popup, Switch Account and the account picker with its confirm step
 * (WPAR-AREQ3 and WPAR-AREQ4 of specs/WebUI-PRD.md; SVSB-AREQ7 and § Account
 * popup of specs/Session-Viewer-Status-Bar.md; TPK-AREQ1 to TPK-AREQ5 of
 * specs/TUI-PRD.md).
 *
 * What is real and what is not (specs/WebUI-Testing-Architecture.md
 * "Programmable Mock Server"):
 *
 * - Real: the SSR WebUI in a real browser (signed in through the real login
 *   exchange, because the account routes are data endpoints), the page's REST
 *   client and its own event subscription (the usage records the session's
 *   event stream serves name the session's account), and the mock REST
 *   server's captured request log, which is where every body the page sent is
 *   read back from and where the asks are counted.
 * - Fixtures, not the routes: the mock hub has no remote proxy, so
 *   `GET /api/v1/account-limits` (with the fleet's `runway`),
 *   `GET /api/v1/account-picker?agent=..&sessionId=..`,
 *   `POST /api/v1/sessions/{id}/account-switch` and the context breakdown
 *   whose cost the confirmation states are answered through the mock-control
 *   `expectRequest` surface with the contract's bodies: the served answers of
 *   `crates/ah-tui/tests/account_switch_picker.rs` (`served_limits`,
 *   `served_picker`) and of `context_breakdown_endpoint.rs`, with the times
 *   moved to the browser's clock. The words on screen are therefore the
 *   fixtures' own; the routes' behaviour is covered by the Rust suites.
 * - NOT covered (the WebUI e2e harness starts no remote proxy, no replay
 *   provider and no agent session;
 *   issues/2026-11-14-webui-e2e-cannot-prove-an-account-pinned-launch-reaches-the-replayed-provider.org):
 *   the plan's real hub, its remote proxy with two enrolled test accounts, that
 *   the replay provider sees the other account's credential on the session's
 *   next request, that the runway follows the switch (the mock serves the same
 *   limits after the switch, so the test asserts only that the page reads the
 *   limits and the alternates again), and that a switch the proxy refuses
 *   (`no_alternate`) leaves the session on its account in the proxy: here the
 *   refusal is a fixture, and the assertions are on the words shown, on the
 *   account the page still names and on the single request the page sent.
 */

import { expect, test, type Page } from '@playwright/test';

import { signInWebUi } from '../test-helpers/account-limits';
import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MINUTE = 60_000;

/** The browser's "now" at registration; every served time is a number of minutes after it. */
let base = 0;
const at = (minutes: number, extraMs = 0) => base + minutes * MINUTE + extraMs;

// ---------------------------------------------------------------------------
// The session's usage records (the page reads the account from them)
// ---------------------------------------------------------------------------

function usageEvent(id: string, completedAtMs: number, account = 'work-api') {
  return {
    type: 'llm_usage',
    requestId: id,
    role: 'main',
    model: 'claude-opus-5-5',
    estimated: false,
    source: 'remote-proxy',
    account,
    startedAtMs: completedAtMs - 20_000,
    completedAtMs,
    timestamp: completedAtMs,
    usage: {
      source: 'proxy_response',
      inputTokens: 300,
      cacheReadInputTokens: 30_000,
      cacheCreationInputTokens: 2_000,
      cacheCreationEphemeral5mInputTokens: 2_000,
      cacheCreationEphemeral1hInputTokens: 0,
      outputTokens: 1_100,
    },
  };
}

// ---------------------------------------------------------------------------
// The contract's answers (the TUI tests' served fixtures)
// ---------------------------------------------------------------------------

function limitWindow(kind: string, used: number, resetInMin: number) {
  return {
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: used,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: at(resetInMin, 90_000),
    window_seconds: null,
    observed_at_ms: base,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'laptop',
  };
}

/** `GET /api/v1/account-limits`: the session's account `work-api`, whose 5-hour window exhausts in ~100 minutes. */
function servedLimits() {
  const account = (name: string) => ({
    account_id: `claude:${name}`,
    agent: 'claude',
    name,
    limit_provider: 'anthropic',
    plan_tier: 'max_20x',
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows: [limitWindow('rolling_5h', 62, 160), limitWindow('weekly', 31, 4560)],
    credentials: [],
    collectors: [],
    no_limit_source: false,
    runway: {
      rolling_5h: { state: 'exhausts_at', at_ms: at(100, 90_000), rate_pct_per_hour: 22.8 },
      weekly: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 1.2 },
      binding: 'rolling_5h',
    },
  });
  return { now_ms: base, accounts: [account('work-api'), account('backup')] };
}

/** `GET /api/v1/account-picker?agent=claude&sessionId=..`: three Auto entries, the session's own account, one to move to, a limited one, a denied one. */
function servedPicker(pinned = false) {
  return {
    agent: 'claude',
    pinned,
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
        account: 'work-api',
        plan: 'Claude Max 20x',
        authMode: 'subscription',
        current: true,
        headroom: { window: '5h', remainingFraction: 0.38 },
        resetsAtMs: at(160, 90_000),
        disabled: { reason: 'current', message: "this session's account now" },
      },
      {
        account: 'backup',
        plan: 'Claude Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: at(125, 90_000),
        disabled: null,
      },
      {
        account: 'spare',
        plan: 'Claude Max 5x',
        authMode: 'subscription',
        current: false,
        headroom: { window: 'weekly', remainingFraction: 0.0 },
        resetsAtMs: at(3000, 90_000),
        disabled: {
          reason: 'limited',
          message: 'weekly limit, resets in 2d 1h',
          untilMs: at(3000, 90_000),
        },
      },
      {
        account: 'client-b',
        plan: null,
        authMode: 'api_key',
        current: false,
        headroom: null,
        resetsAtMs: null,
        disabled: { reason: 'policy', message: 'the repository policy does not permit it' },
      },
    ],
  };
}

/** The contract's context breakdown (`ContextBreakdown`, camelCase) of `req_08`; `cache` and the cost vary. */
function breakdown(
  sessionId: string,
  cache: { expiresInMs: number; expired: boolean },
  costIfColdMicroUsd: number | undefined = 79_240,
) {
  const part = (kind: string, tokens: number) => ({ kind, tokens, estimated: false });
  return {
    sessionId,
    requestId: 'req_08',
    model: 'claude-opus-5-5',
    answeredAtMs: 1_762_500_123_456,
    computedAtMs: 1_762_500_101_000,
    window: { tokens: 200_000, source: 'catalog' },
    prompt: { tokens: 21_057 },
    output: { tokens: 287 },
    counting: { method: 'tiktoken', estimated: false, reason: 'ok', scale: 0.97 },
    parts: [
      part('system', 3_120),
      part('tools', 9_410),
      part('memory', 1_850),
      part('messages', 6_677),
    ],
    toolSets: [],
    files: [],
    filesOmitted: { count: 0, tokens: 0 },
    otherToolResults: { tokens: 0, count: 0 },
    largestItems: [],
    cache: {
      readTokens: 21_054,
      write5mTokens: 0,
      write1hTokens: 0,
      writeDefaultTokens: 0,
      uncachedTokens: 3,
      lifetime: '5m',
      ...cache,
    },
    ...(costIfColdMicroUsd === undefined ? {} : { costIfColdMicroUsd }),
    priceBasis: { tableVersion: '2026-11-05', model: 'claude-opus-5-5' },
  };
}

const WARM = { expiresInMs: 184_900, expired: false };

/** Total minutes of a duration the page words as `1h40m`, `2h`, `3d4h` or `22m`. */
function minutesOf(text: string): number {
  const part = (unit: string) => Number(new RegExp(`(\\d+)\\s*${unit}`).exec(text)?.[1] ?? 0);
  return part('d') * 1440 + part('h') * 60 + part('m');
}

test.describe('The runway chip, the account popup and Switch Account (WPAR-AREQ3, WPAR-AREQ4)', () => {
  // The first visit to the task page compiles it on the dev server.
  test.setTimeout(120_000);

  let context: TestContext;
  let sessionId: string;
  let switchPath: string;
  let breakdownPath: string;
  let registeredAt = 0;

  test.beforeEach(async ({ page, baseURL }, testInfo) => {
    const marker = `${testInfo.workerIndex}-${testInfo.testId.slice(0, 8)}-${Date.now()}`;
    sessionId = `m12c-acct-${marker}`;
    switchPath = `/api/v1/sessions/${sessionId}/account-switch`;
    breakdownPath = `/api/v1/sessions/${sessionId}/context-breakdown`;
    base = Date.now();
    registeredAt = base;
    context = new TestContext(getMockApiBaseUrl(), 'default');
    await context.setSessionsState([
      {
        id: sessionId,
        status: 'running',
        prompt: `Account popup ${marker}`,
        startedAt: new Date(base - 11 * MINUTE).toISOString(),
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
      },
    ]);
    // The session's latest request ran on `work-api`; the earlier one on `backup`, so the
    // chip must follow the latest by completion time.
    await context.pushEvents(sessionId, [
      usageEvent('req_01', base - 9 * MINUTE, 'backup'),
      usageEvent('req_08', base - 2 * MINUTE),
    ]);
    // The account routes are data endpoints (SDS5): the browser signs in as `ah webui --open` does.
    await signInWebUi(page.context(), baseURL!);
    await context.expectRequest({
      method: 'GET',
      urlPattern: '/api/v1/account-limits',
      response: { status: 200, body: servedLimits() },
    });
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  /** Serves the picker of the session (the first registered answer wins). */
  async function servePicker(pinned = false) {
    await context.expectRequest({
      method: 'GET',
      urlPattern: `/api/v1/account-picker?agent=claude&sessionId=${sessionId}`,
      response: { status: 200, body: servedPicker(pinned) },
    });
  }

  async function serveBreakdown(status: number, body: unknown) {
    await context.expectRequest({
      method: 'GET',
      urlPattern: `${breakdownPath}?requestId=req_08`,
      response: { status, body },
    });
  }

  async function serveSwitch(status: number, body: unknown) {
    await context.expectRequest({
      method: 'POST',
      urlPattern: switchPath,
      response: { status, body },
    });
  }

  /** The bodies of the switches the mock server received, from its captured request log. */
  async function sentSwitches(): Promise<unknown[]> {
    const captured = await context.verifyRequest({ method: 'POST', urlPattern: switchPath });
    return captured.map(request => JSON.parse(request.body ?? 'null'));
  }

  async function asked(method: 'GET', pattern: string): Promise<number> {
    return (await context.verifyRequest({ method, urlPattern: pattern })).length;
  }

  async function openPage(page: Page) {
    // The instructions card shows its centre group (the chips) from 540px of its own width, which
    // the two sidebars leave only on a wide screen.
    await page.setViewportSize({ width: 1920, height: 1080 });
    await page.goto(`/tasks/${sessionId}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 30_000 });
    // The chips are in the instructions card's bottom row, which only the GUI view shows
    // (the card is collapsed on the TUI view, which a session with a terminal opens on).
    await page.locator('[data-testid="center-view-tab-activity"]:visible').click();
  }

  const chip = (page: Page) => page.getByTestId('status-chip-runway');

  async function openAccountPopup(page: Page) {
    await expect(chip(page)).toBeVisible({ timeout: 30_000 });
    // The spend and context chips arrive from the usage-summary stream while the runway chip
    // arrives from the account limits, and either side shifts the other: click when all are in.
    await expect(page.getByTestId('status-chip-cost')).toBeVisible({ timeout: 30_000 });
    await expect(page.getByTestId('status-chip-context')).toBeVisible({ timeout: 30_000 });
    await chip(page).click();
    const popup = page.getByTestId('account-popup');
    await expect(popup).toBeVisible();
    // The alternates come with the popup's second read.
    await expect(popup.getByTestId('account-switch-button')).toBeVisible();
    // The alternates are drawn once the hub answered: the `checking…` row is gone.
    await expect(
      popup.locator('[data-testid="account-popup-figure"][data-label="Alternates"]'),
    ).toHaveCount(0);
    await expect(popup).toContainText('Alternates');
    return popup;
  }

  async function openPicker(page: Page) {
    const popup = await openAccountPopup(page);
    await popup.getByTestId('account-switch-button').click();
    const dialog = page.getByTestId('account-picker');
    await expect(dialog).toBeVisible();
    await expect(page.getByTestId('account-picker-option')).not.toHaveCount(0);
    return dialog;
  }

  const option = (page: Page, id: string) =>
    page.locator(`[data-testid="account-picker-option"][data-option-id="${id}"]`);

  // -------------------------------------------------------------------------

  test('the runway chip names the time to rotation and a click opens the account popup', async ({
    page,
  }) => {
    await servePicker();
    await openPage(page);
    // Nothing but the limits is read before the popup opens.
    await expect(chip(page)).toBeVisible({ timeout: 30_000 });
    expect(await asked('GET', '/api/v1/account-picker')).toBe(0);

    // `⟳ 1h40m` less the time the page took to load: the served `at_ms` less the clock.
    const left = minutesOf((await chip(page).textContent()) ?? '');
    const elapsedMinutes = (Date.now() - registeredAt) / MINUTE;
    expect(left).toBeLessThanOrEqual(101);
    expect(left).toBeGreaterThanOrEqual(100 - elapsedMinutes - 1);
    await expect(chip(page)).toHaveText(/^⟳ 1h\d{1,2}m$/);

    const popup = await openAccountPopup(page);
    await expect(popup).toHaveAttribute('role', 'dialog');
    await expect(popup).toHaveAttribute('aria-label', 'Account');
    await expect(chip(page)).toHaveAttribute('aria-expanded', 'true');
    // The active account is the one the session's latest request ran on, not the earlier `backup`.
    await expect(popup.getByTestId('account-popup-heading').first()).toHaveText('work-api');
    const figures = await popup
      .getByTestId('account-popup-figure')
      .evaluateAll(rows =>
        rows.map(row => [row.getAttribute('data-label'), row.lastElementChild?.textContent]),
      );
    const stable = figures.filter(([label]) => /^(Plan|Used|Burn rate)$/.test(label ?? ''));
    expect(stable).toEqual([
      ['Plan', 'Claude Max 20x'],
      ['Used', '62%'],
      ['Burn rate', '22.8%/h'],
      ['Used', '31%'],
      ['Burn rate', '1.2%/h'],
    ]);
    // The runway and the resets are the served instants less the clock; the weekly runway is a word.
    expect(figures.map(([label]) => label)).toEqual([
      'Plan',
      'Used',
      'Resets in',
      'Burn rate',
      'Runway',
      'Used',
      'Resets in',
      'Burn rate',
      'Runway',
      'backup · Claude Pro',
    ]);
    expect(minutesOf(figures[4]![1]!)).toBeGreaterThanOrEqual(100 - elapsedMinutes - 1);
    expect(minutesOf(figures[2]![1]!)).toBeGreaterThanOrEqual(160 - elapsedMinutes - 1);
    expect(figures[8]![1]).toBe('not before the reset');
    // The one alternate: the limited and the policy-denied accounts and the session's own are not.
    expect(figures[9]![1]).toMatch(/^64% left \(5h\) · resets in \d+h( \d+m)?$/);
    await expect(popup).not.toContainText('spare');
    await expect(popup).not.toContainText('client-b');

    // The popup asked the hub again for the limits and, once, for the alternates of the session.
    expect(await asked('GET', '/api/v1/account-limits')).toBeGreaterThanOrEqual(2);
    expect(await asked('GET', '/api/v1/account-picker')).toBe(1);

    // Esc closes it and the focus returns to the chip.
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('account-popup')).toHaveCount(0);
    await expect(chip(page)).toBeFocused();
  });

  test('Switch Account opens the picker with the Auto entries first, then the accounts with plan, headroom and reset', async ({
    page,
  }) => {
    await servePicker();
    await openPage(page);
    await openPicker(page);

    // The filter box has the focus; the items are the endpoint's, in its order.
    await expect(page.getByTestId('account-picker-filter')).toBeFocused();
    const ids = await page
      .getByTestId('account-picker-option')
      .evaluateAll(options => options.map(element => element.getAttribute('data-option-id')));
    expect(ids).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'auto:round-robin',
      'account:work-api',
      'account:backup',
      'account:spare',
      'account:client-b',
    ]);
    await expect(option(page, 'auto:balanced')).toContainText('Auto · Balanced (default)');
    await expect(option(page, 'account:backup')).toContainText('Claude Pro');
    await expect(option(page, 'account:backup')).toContainText('5h 64% left');
    await expect(option(page, 'account:backup')).toContainText(/resets in \d+h/);
    // The popup stays open under the picker.
    await expect(page.getByTestId('account-popup')).toBeVisible();

    // The session's own account, the limited one and the denied one are disabled with their reason,
    // readable by a screen reader, and do nothing on a click or on Enter.
    for (const [id, words] of [
      ['account:work-api', "this session's account now"],
      ['account:spare', 'weekly limit, resets in 2d 1h'],
      ['account:client-b', 'the repository policy does not permit it'],
    ] as const) {
      const row = option(page, id);
      await expect(row).toHaveAttribute('aria-disabled', 'true');
      const reasonId = await row.getAttribute('aria-describedby');
      await expect(page.locator(`[id="${reasonId}"]`)).toHaveText(words);
      // Playwright treats an aria-disabled row as not clickable: the click is the user's, forced.
      await row.click({ force: true });
      await expect(page.getByTestId('account-picker-confirm')).toHaveCount(0);
    }
    await page.getByTestId('account-picker-filter').fill('spare');
    await expect(option(page, 'account:spare')).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker-confirm')).toHaveCount(0);
    await expect(page.getByTestId('account-picker')).toBeVisible();
    expect(await sentSwitches()).toEqual([]);
  });

  test('choosing the other account shows its name and the cost, Back keeps the filter, Confirm switches', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, WARM));
    await serveSwitch(200, { previous_account: 'work-api', account: 'backup' });
    await openPage(page);
    await openPicker(page);

    await page.getByTestId('account-picker-filter').fill('back');
    await option(page, 'account:backup').click();

    const confirmation = page.getByTestId('account-picker-confirm');
    await expect(confirmation).toBeVisible();
    await expect(page.getByTestId('account-picker-confirm-item')).toHaveText('backup');
    const lines = page.getByTestId('account-picker-confirm-line');
    await expect(lines.nth(0)).toHaveText('Switch to backup');
    await expect(lines.nth(1)).toHaveText(
      'The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm',
    );
    await expect(page.getByTestId('account-picker-confirm-accept')).toBeFocused();
    // Nothing was sent by choosing.
    expect(await sentSwitches()).toEqual([]);

    // Back returns to the list with the filter as it was; still nothing sent.
    await page.getByTestId('account-picker-confirm-back').click();
    await expect(page.getByTestId('account-picker-confirm')).toHaveCount(0);
    await expect(page.getByTestId('account-picker-filter')).toHaveValue('back');
    await expect(option(page, 'account:backup')).toBeVisible();
    expect(await sentSwitches()).toEqual([]);

    // Choose again by keyboard and confirm: the one request names the account alone.
    await page.getByTestId('account-picker-filter').press('Enter');
    await expect(confirmation).toBeVisible();
    await page.getByTestId('account-picker-confirm-accept').click();
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('account-switch-notes')).toHaveText(
      'Switched to backup: the next request uses it',
    );
    expect(await sentSwitches()).toEqual([{ target_account: 'backup' }]);
    // The popup read the limits and the alternates again, as an opening does.
    await expect.poll(() => asked('GET', '/api/v1/account-picker')).toBe(2);
  });

  test('the balanced entry sends the strategy alone and names the account it picks', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, WARM));
    await serveSwitch(200, {
      previous_account: 'work-api',
      account: 'backup',
      strategy: 'balanced',
    });
    await openPage(page);
    await openPicker(page);

    await option(page, 'auto:balanced').click();
    await expect(page.getByTestId('account-picker-confirm-line').nth(0)).toHaveText(
      'Switch to the account Balanced (default) picks',
    );
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('account-switch-notes')).toContainText('Switched to backup');
    expect(await sentSwitches()).toEqual([{ strategy: 'balanced' }]);
  });

  test('Escape on the confirmation sends nothing, and a second Escape closes the picker, not the popup', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, WARM));
    await serveSwitch(200, { previous_account: 'work-api', account: 'backup' });
    await openPage(page);
    await openPicker(page);

    await page.getByTestId('account-picker-filter').fill('back');
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker-confirm')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('account-picker-confirm')).toHaveCount(0);
    await expect(page.getByTestId('account-picker-filter')).toHaveValue('back');
    await expect(page.getByTestId('account-picker')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('account-popup')).toBeVisible();
    expect(await sentSwitches()).toEqual([]);
    await expect(page.getByTestId('account-switch-notes')).toHaveCount(0);
  });

  test('a pinned session shows Switch Account disabled with its reason and sends nothing', async ({
    page,
  }) => {
    await servePicker(true);
    await openPage(page);
    const popup = await openAccountPopup(page);

    const button = popup.getByTestId('account-switch-button');
    await expect(button).toHaveAttribute('aria-disabled', 'true');
    await expect(popup.getByTestId('account-switch-reason')).toHaveText('pinned');
    const reasonId = await popup.getByTestId('account-switch-reason').getAttribute('id');
    await expect(button).toHaveAttribute('aria-describedby', reasonId!);
    // It lists no alternate and says so.
    await expect(popup).toContainText(
      'launched with a named account: the proxy picks no alternate',
    );
    await expect(popup).not.toContainText('backup');

    await button.click({ force: true });
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    expect(await sentSwitches()).toEqual([]);
    // It asked for no breakdown either: the picker never opened.
    expect(await asked('GET', breakdownPath)).toBe(0);
  });

  const refusals: Array<[string, number, Record<string, unknown>, string]> = [
    [
      'pinned (409)',
      409,
      { reason: 'pinned', message: 'x' },
      'the session was launched with a named account',
    ],
    [
      'no_alternate (409)',
      409,
      { reason: 'no_alternate', message: 'x' },
      'no other account is permitted and not limited',
    ],
    [
      'target_not_permitted (409)',
      409,
      { reason: 'target_not_permitted', message: 'x' },
      'that account cannot be used now',
    ],
    [
      'a refused request (400)',
      400,
      { error: 'invalid_request', message: 'x' },
      'the hub refused the request',
    ],
    [
      'an unknown strategy (400)',
      400,
      { error: 'unknown_strategy', message: 'x', strategies: ['balanced'] },
      'the proxy host does not serve that strategy',
    ],
    [
      'no proxy serving the session (503)',
      503,
      { error: 'holder_unreachable' },
      'no proxy is serving this session',
    ],
    [
      'a proxy that did not answer (504)',
      504,
      { error: 'holder_timeout' },
      'the proxy did not answer in time',
    ],
  ];

  for (const [name, status, body, words] of refusals) {
    test(`a ${name} refusal is shown in words and the session stays on its account`, async ({
      page,
    }) => {
      await servePicker();
      await serveBreakdown(200, breakdown(sessionId, WARM));
      await serveSwitch(status, body);
      await openPage(page);
      await openPicker(page);
      const before = (await chip(page).textContent()) ?? '';

      await option(page, 'account:backup').click();
      await page.getByTestId('account-picker-confirm-accept').click();
      await expect(page.getByTestId('account-picker')).toHaveCount(0);

      const notes = page.getByTestId('account-switch-notes');
      await expect(notes).toContainText(`Not switched: ${words}`);
      await expect(notes).toContainText('The session stays on its account');
      // The one request was sent, the account is still `work-api`, and the chip still counts down its runway.
      expect(await sentSwitches()).toEqual([{ target_account: 'backup' }]);
      await expect(page.getByTestId('account-popup-heading').first()).toHaveText('work-api');
      await expect(chip(page)).toHaveText(/^⟳ 1h\d{1,2}m$/);
      expect(minutesOf((await chip(page).textContent()) ?? '')).toBeLessThanOrEqual(
        minutesOf(before),
      );
      await expect(notes).not.toContainText('Switched to');
    });
  }

  test('the confirmation says counting… while the breakdown is counted, then the figure; the operator may confirm meanwhile', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, WARM));
    await serveSwitch(200, { previous_account: 'work-api', account: 'backup' });
    // Holds the ask open, then lets it through to the mock, so `counting…` is observable.
    let release!: () => void;
    const gate = new Promise<void>(resolve => {
      release = resolve;
    });
    await page.route(`**${breakdownPath}*`, async route => {
      await gate;
      await route.continue();
    });
    await openPage(page);
    await openPicker(page);

    await option(page, 'account:backup').click();
    const cost = page.getByTestId('account-picker-confirm-line').nth(1);
    await expect(cost).toHaveText('The next request rewrites the cached prefix: counting…');
    release();
    await expect(cost).toHaveText(
      'The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm',
    );
  });

  test('the confirmation says the cache has expired, even when the answer has a cost', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, { expiresInMs: 0, expired: true }));
    await openPage(page);
    await openPicker(page);
    await option(page, 'account:backup').click();
    await expect(page.getByTestId('account-picker-confirm-line').nth(1)).toHaveText(
      'The next request rewrites the cached prefix: the cache has expired: no extra cost',
    );
  });

  test('the confirmation says cost not known when the breakdown is refused or serves no cost', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(404, {
      type: 'about:blank',
      title: 'Context Breakdown Unavailable',
      status: 404,
      detail: 'x',
      code: 'session_not_found',
    });
    await openPage(page);
    await openPicker(page);
    await option(page, 'account:backup').click();
    await expect(page.getByTestId('account-picker-confirm-line').nth(1)).toHaveText(
      'The next request rewrites the cached prefix: cost not known',
    );
  });

  test('the picker keeps the popup open and traps the focus, and the page asks for nothing by itself', async ({
    page,
  }) => {
    await servePicker();
    await serveBreakdown(200, breakdown(sessionId, WARM));
    await openPage(page);
    await openPicker(page);
    await option(page, 'account:backup').click();
    // Tab stays between Confirm and Back.
    await expect(page.getByTestId('account-picker-confirm-accept')).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(page.getByTestId('account-picker-confirm-back')).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(page.getByTestId('account-picker-confirm-accept')).toBeFocused();
    // Enter on Back is Back, not Confirm.
    await page.keyboard.press('Shift+Tab');
    await page.keyboard.press('Enter');
    await expect(page.getByTestId('account-picker-confirm')).toHaveCount(0);
    expect(await sentSwitches()).toEqual([]);
    // A click on the picker's backdrop closes it without sending, and the popup stays.
    await page.getByTestId('account-picker-backdrop').click({ position: { x: 5, y: 5 } });
    await expect(page.getByTestId('account-picker')).toHaveCount(0);
    await expect(page.getByTestId('account-popup')).toBeVisible();
    expect(await sentSwitches()).toEqual([]);
  });
  /**
   * M9e, the app's fallback, the WebUI half (`specs/Intents.md` § Open a session
   * popup, "Does"): `?panel=account` opens the account popup with the page. The
   * desktop app opens this route when no live viewer takes an account popup or
   * an account switch link.
   */
  test('?panel=account opens the account popup with the page', async ({ page }) => {
    await servePicker();
    await page.setViewportSize({ width: 1920, height: 1080 });
    await page.goto(`/tasks/${sessionId}?panel=account`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 30_000 });
    // No click: the page is as the desktop app leaves it, and a click elsewhere
    // would close the popup (an outside click closes it).
    await expect(page.getByTestId('account-popup')).toBeVisible({ timeout: 30_000 });
    await expect(page.getByTestId('cost-popup')).toHaveCount(0);
  });
});
