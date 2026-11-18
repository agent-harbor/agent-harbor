/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The home page in a real browser (specs/WebUI-PRD.md § Home: the
 * Conversation Page, WHOME-AREQ1..WHOME-AREQ4; FM18's "home page opens on new
 * conversation" in milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).
 *
 * The page lives at `/home` until `HOME_IS_ROOT` makes it `/` (Q17). It runs
 * against the harness's mock server, which has no Manager conversation or
 * initiative routes yet, so the page serves those from its fixture and says
 * so; the session list is the server's. This is the configuration the
 * operator demos, so it is the one tested.
 */

import { expect, test } from '@playwright/test';

const HOME = '/home';

test.describe('home: the conversation page', () => {
  test('opens on a new conversation with the tree, the input and the changes sidebar', async ({
    page,
  }) => {
    await page.goto(HOME);
    const tree = page.getByTestId('home-tree');
    await expect(tree).toBeVisible();
    await expect(tree.locator('[data-group="conversations"]')).toBeVisible();
    await expect(tree.locator('[data-group="initiatives"]')).toBeVisible();
    await expect(page.getByTestId('home-new-conversation')).toBeVisible();
    await expect(page.getByTestId('instructions-input')).toBeFocused();
    await expect(page.getByLabel('Model selection')).toHaveCount(0);
    await expect(page.getByTestId('home-send-to-chip')).toHaveCount(0);
    await expect(page.getByTestId('home-changes-sidebar')).toBeVisible();
    await expect(page.getByTestId('home-mock-badge')).toContainText('conversations');
  });

  test('the sidebar full-screen button shows the dashboard at /dashboard and Back returns', async ({
    page,
  }) => {
    await page.goto(HOME);
    await page.getByTestId('home-sidebar-fullscreen').click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.getByTestId('home-tree')).toHaveCount(0);
    await page.goBack();
    await expect(page).toHaveURL(new RegExp(`${HOME}$`));
    await expect(page.getByTestId('home-tree')).toBeVisible();
  });

  test('Escape or the exit button leaves the full-screen dashboard for the page it came from', async ({
    page,
  }) => {
    await page.goto(HOME);
    await page.getByTestId('home-sidebar-fullscreen').click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(new RegExp(`${HOME}$`));
    await page.getByTestId('home-sidebar-fullscreen').click();
    await page.getByTestId('fullscreen-exit').click();
    await expect(page.getByTestId('home-tree')).toBeVisible();
    await page.goto('/');
    await expect(page.getByTestId('fullscreen-exit')).toHaveCount(0);
  });

  test('the first message starts a Manager conversation and opens it', async ({ page }) => {
    await page.goto(HOME);
    await page.getByTestId('instructions-input').fill('Plan the home page demo');
    await page.getByTestId('submit-button').click();
    await expect(page).toHaveURL(/\/c\/[^/]+$/);
    const chat = page.getByTestId('home-chat');
    await expect(chat.locator('[data-role="operator"]')).toContainText('Plan the home page demo');
    await expect(chat.locator('[data-role="manager"]')).toContainText('Fixture reply', {
      timeout: 10_000,
    });
    const selected = page.locator('[data-node="conversation"][aria-current="page"]');
    await expect(selected).toContainText('Plan the home page demo');
  });

  test('the settings icon opens the Advanced Launch Task dialog with Send to', async ({ page }) => {
    await page.goto(HOME);
    await page.getByTestId('options-button').click();
    await expect(page.getByText('Advanced Launch Task')).toBeVisible();
    await page.getByTestId('launch-send-to').selectOption('manager');
    await page.getByTestId('launch-options-apply').click();
    await expect(page.getByTestId('home-send-to-chip')).toContainText('Manager conversation');
  });
});
