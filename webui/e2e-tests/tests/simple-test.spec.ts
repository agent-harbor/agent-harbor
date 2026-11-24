/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';

test('simple test for reporter validation', async ({ page }) => {
  await page.goto('/dashboard');

  // Wait for client-side JavaScript to load and hydrate the header
  await page.waitForFunction(() => !!document.querySelector('header h1'), { timeout: 15000 });

  // Generate some console output to test logging
  await page.evaluate(() => {
    console.log('Test console log message');
    console.warn('Test console warning');
  });

  // Wait a moment for logging to complete
  await page.waitForTimeout(100);

  // Basic assertion
  await expect(page.locator('h1')).toContainText('Agent Harbor');

  console.log('Test completed successfully');
});
