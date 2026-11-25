/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The home page in a real browser (specs/WebUI-PRD.md § Home: the
 * Conversation Page, WHOME-AREQ1..WHOME-AREQ4; FM18's "home page opens on new
 * conversation" in milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).
 *
 * The page is `/` (WHOME-AREQ1, Q17). It runs
 * against the harness's mock server, which has no Manager conversation or
 * initiative routes yet, so the page serves those from its fixture and says
 * so; the session list is the server's. This is the configuration the
 * operator demos, so it is the one tested.
 */

import { expect, test } from '@playwright/test';

const HOME = '/';

test.describe('home: the conversation page', () => {
  test('opens on a new conversation with the left sidebar, the input and the changes sidebar', async ({
    page,
  }) => {
    await page.goto(HOME);
    const tree = page.getByTestId('left-sidebar');
    await expect(tree).toBeVisible();
    await expect(tree.locator('[data-group="conversations"]')).toBeVisible();
    await expect(tree.locator('[data-group="initiatives"]')).toBeVisible();
    await expect(page.getByTestId('home-new-conversation')).toBeVisible();
    await expect(page.getByTestId('instructions-input')).toBeFocused();
    await expect(page.getByLabel('Model selection')).toHaveCount(0);
    await expect(page.getByTestId('home-send-to-chip')).toHaveCount(0);
    await expect(page.getByTestId('home-changes-sidebar')).toBeVisible();
    // Production shows no fixture data, so there is no fixture banner (HOME-27).
    await expect(page.getByTestId('home-mock-badge')).toHaveCount(0);
  });

  test("a double click on the sidebar toggle maximizes the left sidebar; Escape and the toggle's click restore it, its double click hides it", async ({
    page,
  }) => {
    await page.goto(HOME);
    const shell = page.getByTestId('home-page');
    const toggle = page.getByTestId('task-details-left-sidebar-toggle');
    await expect(page.getByTestId('left-sidebar-fullscreen')).toHaveCount(0);
    await toggle.dblclick();
    await expect(shell).toHaveAttribute('data-expanded', 'left');
    await expect(toggle).toHaveAttribute('data-maximized', '');
    await expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.press('Escape');
    await expect(shell).not.toHaveAttribute('data-expanded', 'left');
    // Maximized, a click restores the normal width.
    await toggle.dblclick();
    await expect(shell).toHaveAttribute('data-expanded', 'left');
    await toggle.click();
    await expect(shell).not.toHaveAttribute('data-expanded', 'left');
    await expect(page.getByTestId('left-sidebar')).toBeVisible();
    // Maximized, a double click hides it; shown again, it is at its normal width.
    await toggle.dblclick();
    await expect(shell).toHaveAttribute('data-expanded', 'left');
    await toggle.dblclick();
    await expect(page.getByTestId('left-sidebar')).toBeHidden();
    await expect(shell).not.toHaveAttribute('data-expanded', 'left');
    await toggle.click();
    await expect(page.getByTestId('left-sidebar')).toBeVisible();
    await expect(shell).not.toHaveAttribute('data-expanded', 'left');
  });

  test('a double click on the changes toggle maximizes the changes sidebar; toggling the left one restores both', async ({
    page,
  }) => {
    await page.goto(HOME);
    const shell = page.getByTestId('home-page');
    const toggle = page.getByTestId('task-details-right-sidebar-toggle');
    await expect(page.getByTestId('home-changes-fullscreen')).toHaveCount(0);
    await toggle.dblclick();
    await expect(shell).toHaveAttribute('data-expanded', 'right');
    await toggle.click();
    await expect(shell).not.toHaveAttribute('data-expanded', 'right');
    await expect(page.getByTestId('home-changes-sidebar')).toBeVisible();
    await toggle.dblclick();
    await expect(shell).toHaveAttribute('data-expanded', 'right');
    await page.getByTestId('task-details-left-sidebar-toggle').click();
    await expect(shell).not.toHaveAttribute('data-expanded', 'right');
    await expect(page.getByTestId('home-changes-sidebar')).toBeVisible();
    await expect(page.getByTestId('left-sidebar')).toBeVisible();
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
    const selected = page.locator('[data-node="conversation"] [aria-current="page"]');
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
