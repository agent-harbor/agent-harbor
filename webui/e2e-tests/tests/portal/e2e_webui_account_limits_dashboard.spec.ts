/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Account-Limits-Dashboard AL5 — the `/portal/account-limits` page end to end,
 * AL7 — the Credentials page's limits summary and its link to the card, and
 * AL11b — the Refresh buttons, over the daemon's real refresh scheduler and
 * routes, which the seed's `refresh` script installs in the mock with one
 * scripted collector standing in for the provider's usage API (no test may
 * call a real provider).
 *
 * The page runs in a real browser against the SSR dev server, whose
 * `/api/v1` proxy forwards to the mock REST server. Nothing on the account
 * limits path is mocked inside that server: the list and the SSE stream are
 * the real `handlers::account_limits` over the mock server's real (in-memory
 * SQLite) database, behind the real SDS5 data-endpoint gate. The test seeds
 * that database through `/__mock__/account-limits`, which writes with the real
 * `AccountLimitStore`, and signs the browser in through the real
 * `/api/v1/auth/ui-login` exchange with a code from `/__mock__/ui-login-code`.
 * The mock server holds a credential registry in a temporary directory, as a
 * daemon holds `accounts.toml`; the seed adds the fixture accounts to it with
 * the real `ah_credentials::storage`, and the Credentials page reads them
 * through the production registry-backed provider (AL7).
 *
 * Why the mock server at all: the e2e harness has no daemon, no real
 * credential and no provider traffic. The seed stands in for the proxy's
 * recorder (AL2) and the mint for the daemon's control socket, which a
 * browser test cannot reach; both are documented in
 * `crates/ah-rest-server/src/mock_account_limits.rs`. The live check against
 * a real daemon is AL5's NEEDS-LIVE step.
 *
 * All account names and device ids are invented fixtures. The rows live in
 * the mock's default organization, which no other spec writes account limits
 * to; the tests run serially and reset the rows first.
 *
 * AL41 — the page on the hub's view. The mock daemon runs the daemon's real
 * read-through relay (`account_limits::relay`, AL40), configured from a hub
 * file the harness names (`--account-limits-hub-config`), and the hub is a
 * second `mock_server` process: a server that relays nothing is a hub, with
 * the same handlers, database and named-key authentication. The test starts,
 * kills and restarts that process (`test-helpers/account-limits-hub.ts`), so
 * the outage the page sees is a real one: a refused connection, an upstream
 * stream that ends. Nothing on the path between the page and either server is
 * replaced. What the harness cannot provide is the daemon's sync worker (the
 * AL16 pull), so its copy has never merged the hub's rows and its fallback is
 * this device's own readings (`scope: own_device`); the merged copy's line
 * is covered by the view model and component tests.
 *
 * AL44 addendum (one adaptive layout, 2026-11-02) — the hub's view, its
 * fallback and a profile with no account are the same dense table
 * (`expectOneLayout`); the full state matrix is
 * `webui/app/src/__tests__/account-limits-one-layout.test.tsx`.
 *
 * AL51 — a rolled-over window shows its reset time only (Open Question 23,
 * Option B), with the account still available now.
 */

import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { test, expect, type Page } from '@playwright/test';

import {
  resetAccountLimits,
  seedAccountLimits,
  SCRIPTED_COLLECTOR_ID,
  signInWebUi,
  type WindowSeed,
} from '../../test-helpers/account-limits';
import {
  connectDaemonToHub,
  createHubKey,
  disconnectDaemonFromHub,
  removeHubKey,
  startHub,
  type HubKey,
  type HubProcess,
} from '../../test-helpers/account-limits-hub';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

function claudeWindow(name: string, overrides: Partial<WindowSeed>): WindowSeed {
  return {
    account_id: `claude:${name}`,
    agent: 'claude',
    limit_provider: 'anthropic',
    window_kind: 'rolling_5h',
    status: 'ok',
    observed_at_ms: Date.now() - 2 * MINUTE,
    source: 'proxy_header',
    source_detail: 'anthropic-ratelimit-unified',
    device_id: 'device-e2e-a',
    ...overrides,
  };
}

function codexWindow(overrides: Partial<WindowSeed>): WindowSeed {
  return {
    account_id: 'codex:work-a',
    agent: 'codex',
    limit_provider: 'openai-chatgpt',
    window_kind: 'rolling_5h',
    status: 'ok',
    observed_at_ms: Date.now() - MINUTE,
    source: 'proxy_header',
    source_detail: 'x-codex',
    device_id: 'device-e2e-a',
    ...overrides,
  };
}

/** The fixture: two Claude accounts (one held), a Codex account, a no-source account. */
async function seedFixture(): Promise<void> {
  const now = Date.now();
  await seedAccountLimits({
    // A daemon lists only its registry's accounts (AL7).
    registry: [
      { agent: 'claude', name: 'work-a' },
      { agent: 'claude', name: 'work-b' },
      { agent: 'codex', name: 'work-a' },
      { agent: 'opencode', name: 'work-a' },
    ],
    windows: [
      claudeWindow('work-a', {
        used_percent: 40,
        reset_at_ms: now + 10 * MINUTE,
        window_seconds: 18_000,
      }),
      claudeWindow('work-a', {
        window_kind: 'weekly',
        used_percent: 62,
        reset_at_ms: now + 3 * DAY,
        window_seconds: 604_800,
      }),
      claudeWindow('work-b', {
        window_kind: 'weekly',
        status: 'limited',
        used_percent: 100,
        reset_at_ms: now + 30 * MINUTE,
        window_seconds: 604_800,
      }),
      codexWindow({ used_percent: 10, reset_at_ms: now + 4 * HOUR, window_seconds: 18_000 }),
      codexWindow({
        window_kind: 'weekly',
        used_percent: 20,
        reset_at_ms: now + 5 * DAY,
        window_seconds: 604_800,
      }),
      codexWindow({ window_kind: 'credits', limit_value: 50, unit: 'credits' }),
    ],
    credentials: [
      {
        account_id: 'claude:work-a',
        device_id: 'device-e2e-a',
        signed_in: 'signed_in',
        credential_kind: 'rotating-token',
        access_expires_at_ms: now + 6 * HOUR,
        session_expires_at_ms: now + 9 * DAY + HOUR,
        plan_tier: 'max',
        factors: [{ kind: 'totp', label: 'phone', enrolled_at: now - 30 * DAY }],
        observed_at_ms: now - MINUTE,
        source: 'legacy_accounts_toml',
      },
      {
        // A provider no collector can read: "no limit source", not an error.
        account_id: 'opencode:work-a',
        device_id: 'device-e2e-a',
        signed_in: 'signed_in',
        credential_kind: 'static-key',
        observed_at_ms: now - MINUTE,
        source: 'legacy_accounts_toml',
      },
    ],
  });
}

async function cardOrder(page: Page): Promise<string[]> {
  return page
    .locator('[data-testid^="account-limits-card-"]')
    .evaluateAll(cards => cards.map(card => card.getAttribute('data-account-id') ?? ''));
}

/** The dense table's column headers, in order, in every data state. */
const TABLE_HEADERS = ['Account', '5h limit', 'Weekly limit', 'Resets in', 'Resets', 'Data'];

/**
 * One adaptive layout (AL44 addendum, 2026-11-02; spec § WebUI dashboard,
 * "One adaptive layout"): whatever the data state, the page is the one
 * dense table, every table with the same six headers in the same order,
 * every account a row with its provider icon and no percentage printed.
 * Read at a desktop width, where the Data column is shown.
 */
async function expectOneLayout(page: Page, rows: number): Promise<void> {
  await expect(page.getByTestId('account-limits-dashboard')).toHaveCount(1);
  await expect(page.getByTestId('account-limits-view')).toHaveAttribute('role', 'status');
  const tables = page.getByTestId('account-limits-dashboard').locator('table');
  expect(await tables.count()).toBeGreaterThan(0);
  for (const table of await tables.all()) {
    const heads = await table
      .locator('thead th')
      .evaluateAll(cells => cells.map(cell => (cell.textContent ?? '').replace('▾', '').trim()));
    expect(heads).toEqual(TABLE_HEADERS);
  }
  const rowLocator = page.locator('tr[data-testid^="account-limits-row-"]');
  await expect(rowLocator).toHaveCount(rows);
  for (const row of await rowLocator.all()) {
    await expect(row.locator('[data-testid^="account-limits-provider-icon-"]')).toHaveAttribute(
      'role',
      'img',
    );
    expect(await row.textContent()).not.toMatch(/\d\s*%/);
  }
  // Every account is a table body, never a card of another layout.
  for (const card of await page.locator('[data-testid^="account-limits-card-"]').all()) {
    expect(await card.evaluate(element => element.tagName)).toBe('TBODY');
  }
}

/**
 * Open an account's row detail (AL28: the dense table keeps the per-window
 * meters, the credential and the Refresh button in a single-open accordion).
 */
async function openRow(page: Page, testId: string): Promise<void> {
  const toggle = page.getByTestId(`account-limits-toggle-${testId}`);
  if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
  await expect(toggle).toHaveAttribute('aria-expanded', 'true');
  await expect(page.getByTestId(`account-limits-detail-${testId}`)).toBeVisible();
}

test.describe('Account limits dashboard', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(90_000);

  test.beforeEach(async () => {
    await resetAccountLimits();
  });

  test('e2e_webui_account_limits_dashboard_shows_windows_live', async ({ page, baseURL }) => {
    await seedFixture();
    await signInWebUi(page.context(), baseURL!);

    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-dashboard')).toBeVisible({ timeout: 30_000 });
    // The stream is connected (the snapshot arrived).
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live');
    await expect(page.getByTestId('account-limits-sign-in-required')).toHaveCount(0);

    // AL28: the page opens in the 5h underutilization order, one flat table:
    // Claude A (40 % of a window almost over, the slowest pace), Codex (10 %
    // one hour in), then the account with no 5-hour reading, then the one
    // whose weekly window is depleted.
    const sort = page.getByTestId('account-limits-sort');
    await expect(sort).toHaveValue('underutilization');
    await expect
      .poll(() => cardOrder(page))
      .toEqual(['claude:work-a', 'codex:work-a', 'opencode:work-a', 'claude:work-b']);
    // The dense row: the 5-hour bar under its ideal-burn marker, the weekly
    // bar, the compact reset times and the bankable column.
    await expect(page.getByTestId('account-limits-5h-claude-work-a')).toHaveAttribute(
      'data-pace',
      'under',
    );
    // AL44: no percentage beside the bar; the meter carries the share.
    await expect(page.getByTestId('account-limits-5h-claude-work-a-percent')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-5h-claude-work-a-meter')).toHaveAttribute(
      'aria-valuenow',
      '40',
    );
    await expect(page.getByTestId('account-limits-5h-claude-work-a-marker')).toHaveCount(1);
    await expect(page.getByTestId('account-limits-weekly-claude-work-b')).toHaveAttribute(
      'data-pace',
      'depleted',
    );
    await expect(page.getByTestId('account-limits-reset-claude-work-a-rolling_5h')).toContainText(
      /5h \d+m/,
    );
    // R13 (2026-10-28): a Claude account whose count was not observed yet is
    // "not observed", not "unsupported" (this assertion predated R13).
    const resets = page.getByTestId('account-limits-bankable-claude-work-a');
    await expect(resets).toHaveAttribute('data-supported', 'true');
    await expect(resets).toHaveAttribute('data-observed', 'false');

    // AL44: provider icons named by the provider, the "Resets" column, no
    // percentage in any row, and the ETA under each bar.
    await expect(page.getByTestId('account-limits-provider-icon-claude-work-a')).toHaveAttribute(
      'aria-label',
      'Claude subscription',
    );
    await expect(page.getByRole('img', { name: 'ChatGPT / Codex' })).toHaveText('CG');
    await expect(page.getByTestId('account-limits-resets-header')).toHaveText('Resets');
    await expect(page.locator('thead')).not.toContainText('Bankable');
    for (const id of ['claude-work-a', 'codex-work-a', 'opencode-work-a', 'claude-work-b']) {
      const rowText = (await page.getByTestId(`account-limits-row-${id}`).textContent()) ?? '';
      expect(rowText, id).not.toMatch(/\d+%/);
    }
    // 40 % with ten minutes left: the window resets first. 62 % four days
    // into a week: the weekly limit comes in about two and a half days.
    await expect(page.getByTestId('account-limits-5h-claude-work-a-eta')).toHaveText(
      'ok until reset',
    );
    const weeklyEta = page.getByTestId('account-limits-weekly-claude-work-a-eta');
    await expect(weeklyEta).toHaveText(/^limit in ~2d\d+h$/);
    await expect(weeklyEta).toHaveAttribute(
      'title',
      /^At this rate the weekly limit is reached at /,
    );
    await expect(page.getByTestId('account-limits-weekly-claude-work-b-eta')).toHaveText('limited');

    // Grouped by limit provider.
    await sort.selectOption('provider');
    const anthropic = page.getByTestId('account-limits-group-anthropic');
    await expect(anthropic.getByRole('heading', { name: 'Claude subscription' })).toBeVisible();
    await expect(anthropic.getByTestId('account-limits-card-claude-work-a')).toBeVisible();
    await expect(anthropic.getByTestId('account-limits-card-claude-work-b')).toBeVisible();
    // AL45: within a provider the weekly-depleted account comes first.
    await expect
      .poll(() =>
        anthropic
          .locator('[data-testid^="account-limits-card-"]')
          .evaluateAll(cards => cards.map(card => card.getAttribute('data-account-id') ?? '')),
      )
      .toEqual(['claude:work-b', 'claude:work-a']);
    const openai = page.getByTestId('account-limits-group-openai-chatgpt');
    await expect(openai.getByTestId('account-limits-card-codex-work-a')).toBeVisible();
    await openRow(page, 'opencode-work-a');
    await expect(page.getByTestId('account-limits-no-source-opencode-work-a')).toBeVisible();

    // 5-hour and weekly meters with a ticking countdown, in the row detail.
    await openRow(page, 'claude-work-a');
    await expect(page.getByTestId('account-limits-detail-opencode-work-a')).toBeHidden();
    const fiveHour = page.getByTestId('limit-window-claude-work-a-rolling_5h-');
    const weekly = page.getByTestId('limit-window-claude-work-a-weekly-');
    await expect(fiveHour.getByTestId('limit-window-claude-work-a-rolling_5h--percent')).toHaveText(
      '40%',
    );
    await expect(weekly.getByTestId('limit-window-claude-work-a-weekly--percent')).toHaveText(
      '62%',
    );
    await expect(weekly.getByRole('meter')).toHaveAttribute('aria-valuenow', '62');
    await expect(weekly.getByTestId('limit-window-claude-work-a-weekly--reset')).toContainText(
      /resets in [23]d \d\dh/,
    );
    // AL44: no raw timestamp anywhere on the page, the open detail's
    // expiries and enrolled factor included.
    expect((await page.getByTestId('account-limits-page').textContent()) ?? '').not.toMatch(
      /\d{4}-\d{2}-\d{2}/,
    );
    const countdown = fiveHour.getByTestId('limit-window-claude-work-a-rolling_5h--reset');
    await expect(countdown).toContainText(/resets in \d+m \d\ds/);
    const first = await countdown.textContent();
    await expect(countdown).not.toHaveText(first ?? '', { timeout: 5_000 });

    // The credential expiry row, provenance and freshness.
    await expect(page.getByTestId('expiry-claude-work-a-access')).toContainText(/in [56]h/);
    // AL4b: the server's credential summary, in the CLI's words.
    await expect(page.getByTestId('account-limits-agent-credential-claude-work-a')).toHaveText(
      'OAuth',
    );
    await expect(page.getByTestId('account-limits-soft-hard-claude-work-a')).toHaveText(
      'Soft: session 9d · Hard: TOTP',
    );
    await expect(page.getByTestId('account-limits-provenance-claude-work-a')).toContainText(
      'From proxy',
    );
    await expect(page.getByTestId('account-limits-freshness-claude-work-a')).toHaveText('fresh');

    // The held account: limited until its reset, available in about 30
    // minutes. Opening its row closes Claude A's (one detail at a time).
    await openRow(page, 'claude-work-b');
    await expect(page.getByTestId('account-limits-detail-claude-work-a')).toBeHidden();
    await expect(page.getByTestId('limit-window-claude-work-b-weekly-')).toHaveAttribute(
      'data-freshness',
      'held',
    );
    await expect(page.getByTestId('account-limits-availability-claude-work-b')).toContainText(
      /Available in (29|30)m/,
    );

    // A credits window is a balance, not a meter.
    await openRow(page, 'codex-work-a');
    await expect(page.getByTestId('limit-window-codex-work-a-credits--balance')).toHaveText(
      '50.00 credits',
    );

    // Re-sort by soonest availability: available now by peak usage (Codex
    // 20 %, Claude A 62 %), then the held account, then the unknown one.
    await sort.selectOption('availability');
    await expect(sort).toHaveValue('availability');
    await expect
      .poll(() => cardOrder(page))
      .toEqual(['codex:work-a', 'claude:work-a', 'claude:work-b', 'opencode:work-a']);
    // The choice is kept in the browser: a reload opens in the same order.
    await page.reload();
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    await expect(sort).toHaveValue('availability');
    await expect
      .poll(() => cardOrder(page))
      .toEqual(['codex:work-a', 'claude:work-a', 'claude:work-b', 'opencode:work-a']);
    await openRow(page, 'claude-work-a');

    // An observation recorded while the page is open arrives over SSE as
    // `window_updated` and is applied in place, without a reload.
    await page.evaluate(() => {
      (window as unknown as { __al5NoReload: boolean }).__al5NoReload = true;
    });
    // The card element itself survives the one-second ticks and the update
    // (it is updated in place, not rebuilt), so an expanded section or the
    // keyboard focus inside it is not lost.
    const workACard = page.getByTestId('account-limits-card-claude-work-a');
    await workACard.evaluate(card => {
      (card as unknown as { __al5Same: boolean }).__al5Same = true;
    });
    await seedAccountLimits({
      windows: [
        claudeWindow('work-a', {
          used_percent: 95,
          status: 'warning',
          reset_at_ms: Date.now() + 10 * MINUTE,
          window_seconds: 18_000,
          observed_at_ms: Date.now(),
        }),
      ],
    });
    await expect(page.getByTestId('limit-window-claude-work-a-rolling_5h--percent')).toHaveText(
      '95%',
      { timeout: 10_000 },
    );
    await expect(page.getByTestId('limit-window-claude-work-a-rolling_5h-')).toHaveAttribute(
      'data-tone',
      'warning',
    );
    expect(
      await page.evaluate(
        () => (window as unknown as { __al5NoReload?: boolean }).__al5NoReload === true,
      ),
    ).toBe(true);
    expect(
      await workACard.evaluate(card => (card as unknown as { __al5Same?: boolean }).__al5Same),
    ).toBe(true);

    // Codex's limit is hit: it moves behind the account it now waits on.
    await seedAccountLimits({
      windows: [
        codexWindow({
          status: 'limited',
          used_percent: 100,
          reset_at_ms: Date.now() + 2 * HOUR,
          window_seconds: 18_000,
          observed_at_ms: Date.now(),
        }),
      ],
    });
    await expect
      .poll(() => cardOrder(page), { timeout: 10_000 })
      .toEqual(['claude:work-a', 'claude:work-b', 'codex:work-a', 'opencode:work-a']);

    // The page never shows a secret-looking value (no token was seeded, and
    // the response types have no field for one).
    const body = (await page.textContent('body')) ?? '';
    expect(body).not.toMatch(/sk-ant-|Bearer |ah_ui_session/);
  });

  test('e2e_webui_account_limits_dashboard_shows_sign_in_notice_on_401', async ({ page }) => {
    // Rows exist, but this browser context never signed in: the data
    // endpoint answers 401 data-auth-required, and the page says how to sign
    // in instead of showing an empty list.
    await seedFixture();
    const refused = page.waitForResponse(
      response =>
        new URL(response.url()).pathname === '/api/v1/account-limits' && response.status() === 401,
    );
    await page.goto('/portal/account-limits');
    await refused;

    const notice = page.getByTestId('account-limits-sign-in-required');
    await expect(notice).toBeVisible({ timeout: 30_000 });
    await expect(notice).toContainText('ah webui --open');
    await expect(page.locator('[data-testid^="account-limits-card-"]')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-empty')).toHaveCount(0);
    expect(new URL(page.url()).pathname).toBe('/portal/account-limits');
  });

  test('e2e_webui_account_limits_empty_keeps_the_one_layout', async ({ page, baseURL }) => {
    // AL44 addendum (one adaptive layout): a fresh profile with no account
    // is the same dense table, its headers drawn, the "No accounts yet"
    // placeholder in its body; not a separate empty page.
    await signInWebUi(page.context(), baseURL!);
    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    const empty = page.getByTestId('account-limits-empty');
    await expect(empty).toBeVisible();
    await expect(empty).toContainText('No accounts yet');
    await expect(page.getByTestId('account-limits-placeholder')).toHaveAttribute(
      'data-kind',
      'empty',
    );
    await expect(
      page.getByTestId('account-limits-table-all').getByTestId('account-limits-empty'),
    ).toBeVisible();
    await expect(page.getByTestId('account-limits-view')).not.toHaveAttribute(
      'data-origin',
      'pending',
    );
    await expectOneLayout(page, 0);
  });

  test('e2e_webui_account_limits_verified_account_has_no_5h_cap', async ({ page, baseURL }) => {
    // AL48 (spec § "Accounts with no 5-hour limit"): a usage-API marker
    // `absent`, newer than the account's 5-hour reading, makes the server
    // serve `five_hour_limit: absent` and leave the superseded 5-hour row out.
    // The 5h cell adapts to "No 5h cap", named, with no bar; the columns stay.
    const now = Date.now();
    await seedAccountLimits({
      registry: [
        { agent: 'claude', name: 'verified-e2e' },
        { agent: 'claude', name: 'capped-e2e' },
      ],
      windows: [
        claudeWindow('verified-e2e', {
          used_percent: 80,
          reset_at_ms: now + 2 * HOUR,
          window_seconds: 18_000,
          observed_at_ms: now - 30 * MINUTE,
        }),
        claudeWindow('verified-e2e', {
          window_kind: 'weekly',
          used_percent: 20,
          reset_at_ms: now + 4 * DAY,
          window_seconds: 604_800,
        }),
        claudeWindow('verified-e2e', {
          window_kind: 'other',
          scope: 'five_hour_limit/api',
          label: 'absent',
          source: 'provider_api',
          source_detail: null,
          observed_at_ms: now - 5 * MINUTE,
        }),
        claudeWindow('capped-e2e', {
          used_percent: 30,
          reset_at_ms: now + 3 * HOUR,
          window_seconds: 18_000,
        }),
        claudeWindow('capped-e2e', {
          window_kind: 'weekly',
          used_percent: 20,
          reset_at_ms: now + 4 * DAY,
          window_seconds: 604_800,
        }),
      ],
    });
    await signInWebUi(page.context(), baseURL!);
    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    const noCapName = 'No 5-hour limit: verified account; the weekly limit is the only one';
    const cap = page.getByTestId('account-limits-5h-claude-verified-e2e-no-cap');
    await expect(cap).toHaveText('No 5h cap');
    await expect(cap).toHaveAttribute('title', noCapName);
    await expect(page.getByRole('img', { name: noCapName })).toHaveCount(1);
    const cell = page.locator('td', { has: cap });
    await expect(cell.locator('[role="meter"], [role="progressbar"]')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-5h-claude-verified-e2e-eta')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-weekly-claude-verified-e2e-meter')).toBeVisible();
    // The capped account keeps its 5-hour bar in the same column.
    await expect(page.getByTestId('account-limits-5h-claude-capped-e2e-meter')).toBeVisible();
    await expectOneLayout(page, 2);
  });

  test('e2e_webui_account_limits_a_rolled_over_window_shows_its_reset_only', async ({
    page,
    baseURL,
  }) => {
    // AL51 (Open Question 23, Option B; spec § Staleness and presumed
    // resets): a 5-hour window read before its reset, which has passed, is
    // served rolled over (used_percent 0, status unknown); the cell shows
    // its reset time only, named, with no meter, and the account is still
    // available now.
    const now = Date.now();
    await seedAccountLimits({
      registry: [{ agent: 'claude', name: 'rolled-e2e' }],
      windows: [
        claudeWindow('rolled-e2e', {
          status: 'warning',
          used_percent: 85,
          reset_at_ms: now - 55 * MINUTE,
          window_seconds: 18_000,
          observed_at_ms: now - 150 * MINUTE,
        }),
        claudeWindow('rolled-e2e', {
          window_kind: 'weekly',
          used_percent: 40,
          reset_at_ms: now + 3 * DAY,
          window_seconds: 604_800,
        }),
      ],
    });
    await signInWebUi(page.context(), baseURL!);
    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    const reset = page.getByTestId('account-limits-5h-claude-rolled-e2e-reset');
    await expect(reset).toHaveText(/^reset at \S/);
    const text = (await reset.textContent()) ?? '';
    const name = `5h limit ${text}; not read since`;
    await expect(reset).toHaveAttribute('title', name);
    await expect(page.getByRole('img', { name })).toHaveCount(1);
    const cell = page.locator('td', { has: reset });
    await expect(cell.locator('[role="meter"], [role="progressbar"]')).toHaveCount(0);
    await expect(cell.locator('[class*="dashed"]')).toHaveCount(0);
    await expect(cell).not.toContainText('%');
    await expect(page.getByTestId('account-limits-5h-claude-rolled-e2e-eta')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-weekly-claude-rolled-e2e-meter')).toBeVisible();
    // Still available now: the availability keeps the presumed reset.
    await openRow(page, 'claude-rolled-e2e');
    await expect(page.getByTestId('account-limits-availability-claude-rolled-e2e')).toHaveText(
      'Available now',
    );
    await expect(page.getByTestId('limit-window-claude-rolled-e2e-rolling_5h-')).toHaveAttribute(
      'data-freshness',
      'rolled_over',
    );
    await expect(page.getByTestId('limit-window-claude-rolled-e2e-rolling_5h--reset')).toHaveText(
      / — not observed since$/,
    );
    await expect(
      page.getByTestId('limit-window-claude-rolled-e2e-rolling_5h--percent'),
    ).toHaveCount(0);
    await expectOneLayout(page, 1);
  });

  test('e2e_webui_credentials_page_shows_sign_in_notice_on_401', async ({ page }) => {
    // The registry holds accounts, but this browser context never signed in:
    // the credentials reads are data endpoints of the `account-limits` source
    // (AL7 review), so the list answers 401 data-auth-required and the page
    // says how to sign in instead of listing nothing.
    await seedFixture();
    const refused = page.waitForResponse(
      response =>
        new URL(response.url()).pathname === '/api/v1/credentials' && response.status() === 401,
    );
    await page.goto('/portal/credentials');
    await refused;

    const notice = page.getByTestId('credentials-sign-in-required');
    await expect(notice).toBeVisible({ timeout: 30_000 });
    await expect(notice).toContainText('ah webui --open');
    await expect(page.getByTestId('credentials-matrix')).toHaveCount(0);
    await expect(page.locator('[data-testid^="limits-summary-"]')).toHaveCount(0);
    const body = (await page.textContent('body')) ?? '';
    expect(body).not.toContain('work-a');
  });

  test('e2e_webui_credentials_page_links_to_account_limits_card', async ({ page, baseURL }) => {
    // A short window, so the last card is below the fold until the page
    // scrolls to it.
    await page.setViewportSize({ width: 900, height: 480 });
    await seedFixture();
    // AL28: the dense table fits the four fixture rows on one screen, so
    // accounts with nothing observed are added. They sort before the target
    // (unknown pace, then by account id), which puts its row below the fold.
    await seedAccountLimits({
      registry: Array.from({ length: 16 }, (_, index) => ({
        agent: 'claude',
        name: `filler-${String(index).padStart(2, '0')}`,
      })),
    });
    await signInWebUi(page.context(), baseURL!);

    // Vacuity guard: opened without a fragment, the target card is drawn
    // below the fold and nothing is marked.
    await page.goto('/portal/account-limits');
    const target = page.getByTestId('account-limits-card-opencode-work-a');
    await expect(target).toBeVisible({ timeout: 30_000 });
    await expect(target).not.toBeInViewport();
    await expect(page.locator('[data-focused="true"]')).toHaveCount(0);

    // The Credentials page lists the registry's accounts through the
    // production provider, each with its limits summary.
    await page.goto('/portal/credentials');
    await expect(page.getByTestId('credentials-matrix')).toBeVisible({ timeout: 30_000 });
    for (const id of ['claude:work-a', 'claude:work-b', 'codex:work-a', 'opencode:work-a']) {
      await expect(page.getByTestId(`credential-${id}`)).toBeVisible();
    }
    const held = page.getByTestId('limits-summary-claude:work-b');
    await expect(held).toHaveAttribute('data-state', 'at');
    await expect(held).toContainText(/Available in (29|30)m/);
    await expect(page.getByTestId('limits-summary-window-claude:work-b')).toContainText(
      'Weekly 100%',
    );
    const workA = page.getByTestId('limits-summary-claude:work-a');
    await expect(workA).toContainText('Available now');
    // The worst window is the fuller weekly one (62 %), not the 5-hour one.
    await expect(page.getByTestId('limits-summary-window-claude:work-a')).toContainText(
      'Weekly 62%',
    );
    const noSource = page.getByTestId('limits-summary-opencode:work-a');
    await expect(noSource).toContainText('Unknown (no limit source)');
    await expect(page.getByTestId('limits-summary-window-opencode:work-a')).toHaveCount(0);
    await expect(noSource).toHaveAttribute('href', '/portal/account-limits#opencode%3Awork-a');

    // The link opens the dashboard on that account's card: scrolled into
    // view and marked, and no other card is.
    await noSource.click();
    await expect(page).toHaveURL(/\/portal\/account-limits#opencode%3Awork-a$/);
    const card = page.getByTestId('account-limits-card-opencode-work-a');
    await expect(card).toHaveAttribute('data-focused', 'true', { timeout: 30_000 });
    await expect(card).toBeInViewport();
    await expect(page.locator('[data-focused="true"]')).toHaveCount(1);
    // AL28: the linked row is opened, and only that one.
    await expect(page.getByTestId('account-limits-detail-opencode-work-a')).toBeVisible();
    await expect(page.locator('tbody[data-open="true"]')).toHaveCount(1);

    // Neither page shows a secret-looking value.
    const body = (await page.textContent('body')) ?? '';
    expect(body).not.toMatch(/sk-ant-|Bearer |ah_ui_session/);
  });

  test('e2e_webui_account_limits_refresh_button_shows_backoff', async ({ page, baseURL }) => {
    // AL11b. The mock runs the daemon's real refresh scheduler and routes
    // (`refresh` in the seed); only the provider's usage API is scripted.
    // work-a reads two windows, work-b's collector is backing off (stored
    // bookkeeping the real `prepare_refresh` refuses on), and the Codex
    // account has no stored credential.
    const backoffUntil = Date.now() + 2 * HOUR;
    await seedAccountLimits({
      registry: [
        { agent: 'claude', name: 'work-a' },
        { agent: 'claude', name: 'work-b' },
        { agent: 'codex', name: 'work-a' },
      ],
      collectors: [
        {
          account_id: 'claude:work-b',
          collector: SCRIPTED_COLLECTOR_ID,
          backoff_until_ms: backoffUntil,
          last_attempt_at_ms: Date.now() - MINUTE,
          consecutive_failures: 1,
          last_outcome: 'throttled',
        },
      ],
      refresh: {
        answers: {
          'claude:work-a': [
            {
              outcome: 'ok',
              windows: [
                { window_kind: 'rolling_5h', used_percent: 12, reset_in_seconds: 3 * 3600 },
                { window_kind: 'weekly', used_percent: 30, reset_in_seconds: 4 * 86_400 },
              ],
            },
          ],
          'claude:work-b': [
            {
              outcome: 'ok',
              windows: [{ window_kind: 'rolling_5h', used_percent: 1, reset_in_seconds: 3600 }],
            },
          ],
        },
        // Long enough to see the button busy between the two events.
        call_delay_ms: 1_500,
      },
    });
    await signInWebUi(page.context(), baseURL!);

    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    const workA = page.getByTestId('account-limits-card-claude-work-a');
    await openRow(page, 'claude-work-a');
    await expect(page.getByTestId('account-limits-no-windows-claude-work-a')).toBeVisible();
    await workA.evaluate(card => {
      (card as unknown as { __al11bSame: boolean }).__al11bSame = true;
    });

    // Refresh work-a: the POST carries the WebUI header, the button is busy
    // while the refresh runs, and refresh_finished brings the outcome while
    // window_updated fills the meters in place.
    const button = page.getByRole('button', { name: 'Refresh limits of work-a (claude)' });
    const status = page.getByTestId('account-limits-refresh-status-claude-work-a');
    await expect(status).toHaveAttribute('role', 'status');
    const posted = page.waitForRequest(
      request =>
        request.method() === 'POST' &&
        new URL(request.url()).pathname === '/api/v1/account-limits/claude%3Awork-a/refresh',
    );
    await button.click();
    const request = await posted;
    expect(request.headers()['x-ah-requested-with']).toBe('webui');
    expect((await request.response())?.status()).toBe(202);
    await expect(button).toHaveAttribute('aria-disabled', 'true');
    await expect(button).toHaveAttribute('aria-busy', 'true');
    await expect(status).toHaveText('Refreshing…');
    await expect(status).toHaveText('Refreshed from the provider API (2 windows)', {
      timeout: 15_000,
    });
    await expect(button).not.toHaveAttribute('aria-disabled');
    await expect(page.getByTestId('limit-window-claude-work-a-rolling_5h--percent')).toHaveText(
      '12%',
      { timeout: 10_000 },
    );
    await expect(page.getByTestId('limit-window-claude-work-a-weekly--percent')).toHaveText('30%');
    await expect(page.getByTestId('account-limits-provenance-claude-work-a')).toContainText(
      'From provider API',
    );
    expect(
      await workA.evaluate(card => (card as unknown as { __al11bSame?: boolean }).__al11bSame),
    ).toBe(true);

    // Refresh work-b: the daemon refuses with 409 backoff, and the card says
    // so with the time it ends (on the browser's clock) and holds the button.
    const refused = page.waitForResponse(
      response =>
        new URL(response.url()).pathname === '/api/v1/account-limits/claude%3Awork-b/refresh',
    );
    // AL28: each Refresh button is in its row's detail; opening work-b's
    // closes work-a's, whose outcome line keeps its text.
    await openRow(page, 'claude-work-b');
    const workB = page.getByRole('button', { name: 'Refresh limits of work-b (claude)' });
    await workB.click();
    const answer = await refused;
    expect(answer.status()).toBe(409);
    const body = (await answer.json()) as { reason: string; until_ms: number };
    expect(body).toEqual({ reason: 'backoff', until_ms: backoffUntil });
    // The page's friendly time (AL44, `formatClockTime`): the clock alone on
    // today's date, with the short weekday once it is another day, which a
    // backoff two hours ahead is from 22:00 local time on.
    const clock = await page.evaluate(at => {
      const otherDay = new Date(at).toDateString() !== new Date().toDateString();
      return new Intl.DateTimeFormat(undefined, {
        hour: '2-digit',
        minute: '2-digit',
        hourCycle: 'h23',
        ...(otherDay ? { weekday: 'short' as const } : {}),
      }).format(at);
    }, backoffUntil);
    const workBStatus = page.getByTestId('account-limits-refresh-status-claude-work-b');
    await expect(workBStatus).toHaveText(`Backing off until ${clock}`);
    await expect(workBStatus).toHaveAttribute('data-tone', 'warning');
    await expect(workB).toHaveAttribute('aria-disabled', 'true');
    // Pressing it again sends nothing while the backoff holds.
    let extraPosts = 0;
    page.on('request', r => {
      if (r.method() === 'POST' && r.url().includes('claude%3Awork-b/refresh')) extraPosts += 1;
    });
    await workB.click({ force: true });

    // The Codex account has no stored credential: refused, in plain words.
    await openRow(page, 'codex-work-a');
    await page.getByRole('button', { name: 'Refresh limits of work-a (codex)' }).click();
    await expect(page.getByTestId('account-limits-refresh-status-codex-work-a')).toHaveText(
      'No credential is stored for this account',
    );

    // Refresh all: work-a runs again (its last answer repeats), the two
    // others are skipped with their reasons.
    await page.getByTestId('account-limits-refresh-all').click();
    await expect(page.getByTestId('account-limits-refresh-all-status')).toHaveText(
      'Refreshed 1 account; 2 accounts not refreshed (each row says why)',
      { timeout: 15_000 },
    );
    await expect(status).toHaveText('Refreshed from the provider API (2 windows)');
    await expect(workBStatus).toHaveText(`Backing off until ${clock}`);
    expect(extraPosts).toBe(0);
    // AL44: the refreshed account is fresh with no word in its row; each
    // skipped account says why in its own row, without opening it.
    await expect(page.getByTestId('account-limits-liveness-claude-work-a')).toHaveAttribute(
      'data-freshness',
      'fresh',
    );
    await expect(page.getByTestId('account-limits-row-refresh-claude-work-a')).toHaveCount(0);
    await expect(page.getByTestId('account-limits-row-refresh-claude-work-b')).toHaveText(
      `Not refreshed: backing off until ${clock}`,
    );
    await expect(page.getByTestId('account-limits-row-refresh-codex-work-a')).toHaveText(
      'Not refreshed: credential unavailable',
    );

    const text = (await page.textContent('body')) ?? '';
    expect(text).not.toMatch(/sk-ant-|Bearer |ah_ui_session|mock-access/);
  });

  test('e2e_webui_account_limits_dashboard_collapses_least_important_first', async ({
    page,
    baseURL,
  }) => {
    // AL44 (the AL28 collapse order, kept): below `md` the Data column goes,
    // below `sm` the agent and plan line; the provider icon, the bars, the
    // reset times and the Resets count stay.
    await seedFixture();
    await signInWebUi(page.context(), baseURL!);
    await page.setViewportSize({ width: 700, height: 900 });
    await page.goto('/portal/account-limits');
    await expect(page.getByTestId('account-limits-live')).toHaveAttribute('data-live', 'live', {
      timeout: 30_000,
    });
    const stays = [
      'account-limits-provider-icon-claude-work-a',
      'account-limits-5h-claude-work-a',
      'account-limits-weekly-claude-work-a',
      'account-limits-reset-claude-work-a-rolling_5h',
      'account-limits-bankable-claude-work-a',
    ];
    await expect(page.getByTestId('account-limits-liveness-claude-work-a')).toBeHidden();
    await expect(page.getByTestId('account-limits-provider-claude-work-a')).toBeVisible();
    for (const testId of stays) await expect(page.getByTestId(testId), testId).toBeVisible();

    await page.setViewportSize({ width: 375, height: 900 });
    await expect(page.getByTestId('account-limits-provider-claude-work-a')).toBeHidden();
    await expect(page.getByTestId('account-limits-liveness-claude-work-a')).toBeHidden();
    for (const testId of stays) {
      await page.getByTestId(testId).scrollIntoViewIfNeeded();
      await expect(page.getByTestId(testId), testId).toBeVisible();
    }
  });
});

// =============================================================================
// AL41: the page on the hub's view, and its fallback
// =============================================================================

/** The hub's invented catalog name, and the daemon's invented key on it. */
const HUB_NAME = 'al41-hub';
const HUB_KEY_NAME = 'al41-workstation';
const HUB_KEY = 'al41-invented-hub-key-not-a-secret-7d3f';
/** Another device the hub's view holds readings of (an invented executor). */
const EXECUTOR_DEVICE = 'al41-executor-invented';
/** This device, as the daemon's own reading names it (invented). */
const OWN_DEVICE = 'al41-workstation-invented';

/** The hub's rows: this device's account and one only another device used. */
async function seedHub(hubUrl: string): Promise<void> {
  const now = Date.now();
  await seedAccountLimits(
    {
      registry: [
        { agent: 'claude', name: 'al41-own' },
        { agent: 'claude', name: 'al41-fleet' },
      ],
      windows: [
        claudeWindow('al41-own', {
          used_percent: 30,
          reset_at_ms: now + 2 * HOUR,
          window_seconds: 18_000,
          device_id: OWN_DEVICE,
        }),
        claudeWindow('al41-fleet', {
          used_percent: 70,
          reset_at_ms: now + 3 * HOUR,
          window_seconds: 18_000,
          device_id: EXECUTOR_DEVICE,
        }),
      ],
    },
    hubUrl,
  );
}

test.describe('Account limits page on the hub view (AL41)', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(180_000);

  let hub: HubProcess | null = null;
  let key: HubKey | null = null;

  test.afterEach(async () => {
    // The other specs read a daemon without a hub, as before.
    await disconnectDaemonFromHub();
    await hub?.stop();
    hub = null;
    if (key) await removeHubKey(key);
    key = null;
    await resetAccountLimits();
  });

  test('account limits page follows the hub and its fallback', async ({ page, baseURL }) => {
    const logFile = join(process.env.TEST_RUN_DIR ?? tmpdir(), 'al41-hub.log');
    await resetAccountLimits();
    // The daemon's own store: this device's reading of its own account only.
    await seedAccountLimits({
      registry: [{ agent: 'claude', name: 'al41-own' }],
      windows: [
        claudeWindow('al41-own', {
          used_percent: 30,
          reset_at_ms: Date.now() + 2 * HOUR,
          window_seconds: 18_000,
          device_id: OWN_DEVICE,
        }),
      ],
    });
    key = await createHubKey(HUB_KEY_NAME, HUB_KEY);
    hub = await startHub(key, 0, logFile);
    await seedHub(hub.url);
    await connectDaemonToHub(HUB_NAME, hub, key);

    await signInWebUi(page.context(), baseURL!);
    await page.goto('/portal/account-limits');
    const view = page.getByTestId('account-limits-view');
    const own = page.locator('[data-account-id="claude:al41-own"]');
    const fleet = page.locator('[data-account-id="claude:al41-fleet"]');

    // The hub's view: the account only another device used is listed.
    await expect(view).toHaveText(`Fleet view from hub ${HUB_NAME} · live`, { timeout: 30_000 });
    await expect(view).toHaveAttribute('role', 'status');
    await expect(view).toHaveAttribute('data-banner', 'false');
    await expect(fleet).toBeVisible();
    await expect(own).toBeVisible();
    // One adaptive layout (AL44 addendum): the hub's view is the dense table.
    await expectOneLayout(page, 2);

    // The hub goes away: the open page turns into the marked local copy.
    const port = hub.port;
    await hub.stop();
    hub = null;
    await expect(view).toHaveAttribute('data-banner', 'true', { timeout: 30_000 });
    await expect(view).toHaveAttribute('data-origin', 'local_fallback');
    await expect(view).toContainText(`Hub ${HUB_NAME} unreachable`);
    // This daemon has never merged the hub's rows (no sync worker runs in
    // the harness), so the copy is this device's own readings only. The
    // harness's daemon names no device of its own, so it holds none: its
    // registry's account is listed without them, and the account only the
    // other device used is gone.
    await expect(view).toContainText("showing this device's own readings only");
    await expect(view).not.toContainText('Fleet view');
    await expect(fleet).toHaveCount(0);
    await expect(own).toBeVisible();
    // The fallback is the same table under its banner, not another layout.
    await expectOneLayout(page, 1);
    // A reload reads the same marked copy, at once.
    await page.reload();
    await expect(view).toHaveAttribute('data-banner', 'true', { timeout: 15_000 });
    await expect(fleet).toHaveCount(0);

    // The hub comes back on the same port (an empty database, so it is
    // seeded again): the page returns to the hub's view on its own.
    hub = await startHub(key, port, logFile);
    await seedHub(hub.url);
    await expect(view).toHaveAttribute('data-banner', 'false', { timeout: 60_000 });
    await expect(view).toHaveText(`Fleet view from hub ${HUB_NAME} · live`);
    await expect(fleet).toBeVisible();
  });
});
