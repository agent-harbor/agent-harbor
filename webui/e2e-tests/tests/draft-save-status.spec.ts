/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mock setup: every test seeds a single draft via MockServerClient so the
 * dashboard renders [data-testid="draft-task-card"]. Without a seeded
 * draft TaskFeedDraftsSection short-circuits its <Show when=...> guard
 * and the textarea + save-status indicator the tests inspect never
 * mount.
 */

import { test, expect, type Locator } from '@playwright/test';
import { MockServerClient, TestContext } from '../test-helpers/mock-server';

async function expectSaveStatus(saveStatus: Locator, label: string): Promise<void> {
  await expect(saveStatus).toHaveAttribute('aria-label', `Save status: ${label}`);
}

test.describe('Draft Save Status Algorithm', () => {
  let context: TestContext;

  test.beforeEach(async ({ page }) => {
    const mockServer = new MockServerClient();
    context = mockServer.createTestContext('draft-save-status');

    await context.setDraftsState([
      {
        id: 'draft-save-status-1',
        prompt: '',
        agents: ['opencode-local'],
      },
    ]);

    await context.gotoWithMockData(page, '/', '[data-testid="draft-task-card"]');
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  test("should show 'Saved' status initially for new drafts", async ({ page }) => {
    const saveStatus = page.locator('[aria-label*="Save status"]').first();
    await expectSaveStatus(saveStatus, 'Saved');
  });

  test("should show 'Unsaved' immediately when typing starts", async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await expectSaveStatus(saveStatus, 'Saved');

    await textarea.click();
    await textarea.type('Hello');

    await expectSaveStatus(saveStatus, 'Unsaved');
  });

  test("should settle back to 'Saved' after inactivity", async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await textarea.click();
    await textarea.fill('Test content');

    await expectSaveStatus(saveStatus, 'Unsaved');

    await page.waitForTimeout(600);

    await expectSaveStatus(saveStatus, 'Saved');
  });

  test("should show 'Saved' after successful save", async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await textarea.click();
    await textarea.fill('Content to save');
    await expectSaveStatus(saveStatus, 'Unsaved');

    await page.waitForTimeout(1500);
    await expectSaveStatus(saveStatus, 'Saved');
  });

  test('should invalidate previous save requests when typing continues', async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await textarea.click();
    await textarea.fill('First content');
    await expectSaveStatus(saveStatus, 'Unsaved');

    await page.waitForTimeout(200);
    await textarea.type(' and more');

    await expectSaveStatus(saveStatus, 'Unsaved');

    await page.waitForTimeout(1000);
    await expectSaveStatus(saveStatus, 'Saved');

    await expect(textarea).toHaveValue('First content and more');
  });

  test('should prevent text truncation during concurrent typing', async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await textarea.click();

    await textarea.fill('Initial text');
    await expectSaveStatus(saveStatus, 'Unsaved');

    await page.waitForTimeout(100);
    await textarea.type(' continued');

    await page.waitForTimeout(100);
    await textarea.type(' and finished');

    await page.waitForTimeout(1500);

    await expectSaveStatus(saveStatus, 'Saved');
    await expect(textarea).toHaveValue('Initial text continued and finished');
  });

  test('should handle rapid typing sessions without issues', async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    const testTexts = [
      'First draft version',
      'Second draft with changes',
      'Third version after review',
      'Final version ready',
    ];

    for (const text of testTexts) {
      await textarea.click();
      await textarea.fill(text);
      await expectSaveStatus(saveStatus, 'Unsaved');

      await page.waitForTimeout(1000);
      await expectSaveStatus(saveStatus, 'Saved');
      await expect(textarea).toHaveValue(text);
    }
  });

  test('should maintain status consistency across interactions', async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-task-textarea"]').first();
    const saveStatus = page.locator('[aria-label*="Save status"]').first();

    await textarea.click();
    await textarea.fill('Test content for consistency');
    await page.waitForTimeout(1500);
    await expectSaveStatus(saveStatus, 'Saved');

    await expect(textarea).toHaveValue('Test content for consistency');
  });

  test(
    'should show save status with proper ARIA attributes',
    { tag: '@accessibility' },
    async ({ page }) => {
      const saveStatus = page.locator('[aria-label*="Save status"]').first();
      await expect(saveStatus).toHaveAttribute('role', 'status');
      await expect(saveStatus).toHaveAttribute('aria-live', 'polite');
    },
  );
});
