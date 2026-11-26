/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Status-Row-And-Cost-Meter M12c, against a real hub: the task page's account
 * popup and the account picker's confirm step, with the hub, the remote LLM
 * proxy and the replay provider all real. Its assertions on the credentials
 * the replay provider saw are made by the Rust launcher that started them
 * (`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`,
 * `webui_account_switch_real_hub`; `just webui-account-switch-real-hub`). This
 * spec does the browser's part and writes what the hub answered to
 * `REAL_HUB_RESULT_FILE`, so the launcher can check the next request of the
 * session against it.
 *
 * What is real: the SSR WebUI in a real browser, signed in through the hub's
 * own login-code exchange (`REAL_HUB_LOGIN_CODE`, minted by the launcher and
 * single-use); the account limits, the picker and the switch are the hub's
 * routes, answered by the real proxy's account registry.
 *
 * Not in this spec: the mock server's fixtures and request log, which
 * `status-row-parity-account-switch.spec.ts` uses. This spec runs only when the
 * launcher sets `REAL_HUB_LOGIN_CODE`; otherwise it is skipped.
 */

import * as fs from 'node:fs';

import { expect, test, type Page } from '@playwright/test';

const loginCode = process.env.REAL_HUB_LOGIN_CODE ?? '';
const sessionId = process.env.REAL_HUB_SESSION_ID ?? '';
const resultFile = process.env.REAL_HUB_RESULT_FILE ?? '';

test.skip(
  loginCode === '',
  'runs under the real-hub launcher (just webui-account-switch-real-hub)',
);

interface SwitchRecord {
  step: 'target' | 'balanced' | 'refused';
  request: Record<string, unknown>;
  status: number;
  answer: Record<string, unknown>;
}

const records: SwitchRecord[] = [];

const chip = (page: Page) => page.getByTestId('status-chip-runway');
const option = (page: Page, id: string) =>
  page.locator(`[data-testid="account-picker-option"][data-option-id="${id}"]`);

async function openPage(page: Page, baseURL: string | undefined, id: string = sessionId) {
  // The login-code exchange sets the `ah_ui_session` cookie in this context.
  const signIn = await page.request.get(
    `${baseURL}/api/v1/auth/ui-login?code=${encodeURIComponent(loginCode)}`,
    { maxRedirects: 0 },
  );
  expect(
    signIn.status(),
    `the WebUI login exchange answered ${signIn.status()}: ${(await signIn.text()).slice(0, 300)}`,
  ).toBe(303);
  // The instructions card shows its centre group (the chips) from 540px of its own width.
  await page.setViewportSize({ width: 1920, height: 1080 });
  await page.goto(`/tasks/${id}`, { waitUntil: 'domcontentloaded' });
  await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
    timeout: 60_000,
  });
  await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 60_000 });
  await page.locator('[data-testid="center-view-tab-activity"]:visible').click();
}

async function openPicker(page: Page) {
  // The spend and context chips arrive after the runway chip: click when all are in.
  await expect(chip(page)).toBeVisible({ timeout: 60_000 });
  await expect(page.getByTestId('status-chip-cost')).toBeVisible({ timeout: 60_000 });
  await expect(page.getByTestId('status-chip-context')).toBeVisible({ timeout: 60_000 });
  // The chips re-render as the hub's answers arrive, so a click can land on a
  // node that is replaced: click again until the popup is open.
  const popup = page.getByTestId('account-popup');
  await expect(async () => {
    if (!(await popup.isVisible())) {
      await chip(page).click();
    }
    await expect(popup).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 60_000 });
  await popup.getByTestId('account-switch-button').click();
  await expect(page.getByTestId('account-picker')).toBeVisible();
  await expect(page.getByTestId('account-picker-option')).not.toHaveCount(0);
}

/** Confirm the picker's current choice and read the hub's answer to the switch. */
async function confirmSwitch(page: Page, step: SwitchRecord['step'], id: string = sessionId) {
  const switched = page.waitForResponse(
    response =>
      response.request().method() === 'POST' &&
      response.url().includes(`/api/v1/sessions/${id}/account-switch`),
    { timeout: 90_000 },
  );
  await page.getByTestId('account-picker-confirm-accept').click();
  const response = await switched;
  records.push({
    step,
    request: (response.request().postDataJSON() ?? {}) as Record<string, unknown>,
    status: response.status(),
    answer: (await response.json()) as Record<string, unknown>,
  });
  expect(response.status(), `the switch answer: ${JSON.stringify(records.at(-1)?.answer)}`).toBe(
    200,
  );
  await expect(page.getByTestId('account-picker')).toHaveCount(0);
}

// The login code is single-use and the switches are not idempotent: a retry
// would replay a consumed code and confirm a switch twice. One attempt, with
// the real stack's time budget.
test.describe.configure({ retries: 0 });
test.setTimeout(240_000);

test.afterAll(() => {
  if (resultFile !== '') {
    fs.writeFileSync(resultFile, JSON.stringify(records, null, 2));
  }
});

// One switch per run: the launcher checks the replay provider between the
// switches, so each step is its own browser run with its own login code.
const step = process.env.REAL_HUB_STEP ?? '';

test('the picker switches the session to a named account', async ({ page, baseURL }) => {
  test.skip(step !== 'target', 'the launcher runs this step with REAL_HUB_STEP=target');
  await openPage(page, baseURL);
  await openPicker(page);
  await page.getByTestId('account-picker-filter').fill('team');
  await option(page, 'account:host-claude-team').click();
  await expect(page.getByTestId('account-picker-confirm-item')).toHaveText('host-claude-team');
  await confirmSwitch(page, 'target');
  await expect(page.getByTestId('account-switch-notes')).toContainText('host-claude-team');
});

test('the picker switches the session to the balanced choice', async ({ page, baseURL }) => {
  test.skip(step !== 'balanced', 'the launcher runs this step with REAL_HUB_STEP=balanced');
  await openPage(page, baseURL);
  await openPicker(page);
  await option(page, 'auto:balanced').click();
  await confirmSwitch(page, 'balanced');
});

// A switch the proxy refuses: the session's policy permits only its own account,
// so the balanced choice has no permitted alternate (`409 no_alternate`). The
// session stays on its account; the page shows the refusal in words.
const refusedId = process.env.REAL_HUB_REFUSED_SESSION_ID ?? '';

test('a switch the proxy refuses leaves the session on its account', async ({ page, baseURL }) => {
  test.skip(step !== 'refused', 'the launcher runs this step with REAL_HUB_STEP=refused');
  await openPage(page, baseURL, refusedId);
  await openPicker(page);
  const refused = page.waitForResponse(
    response =>
      response.request().method() === 'POST' &&
      response.url().includes(`/api/v1/sessions/${refusedId}/account-switch`),
    { timeout: 90_000 },
  );
  await option(page, 'auto:balanced').click();
  await page.getByTestId('account-picker-confirm-accept').click();
  const response = await refused;
  records.push({
    step: 'refused',
    request: (response.request().postDataJSON() ?? {}) as Record<string, unknown>,
    status: response.status(),
    answer: (await response.json()) as Record<string, unknown>,
  });
  expect(response.status()).toBe(409);
  await expect(page.getByTestId('account-switch-notes')).toContainText('Not switched');
});
