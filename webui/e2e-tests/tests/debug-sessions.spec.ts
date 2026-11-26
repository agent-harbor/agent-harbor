/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';

test.describe('Debug: Session Data', () => {
  test('Check what sessions are loaded', async ({ page }) => {
    // Intercept API call to see what's returned
    const sessionResponses: any[] = [];

    page.on('response', async response => {
      if (response.url().includes('/api/v1/sessions')) {
        try {
          const data = await response.json();
          console.log('Sessions API response:', JSON.stringify(data, null, 2));
          sessionResponses.push(data);
        } catch (e) {
          console.log('Failed to parse response:', e);
        }
      }
    });

    await page.goto('/dashboard');
    await page.waitForTimeout(3000); // Wait for any async loading

    // Check what's in the DOM
    const taskCards = await page.locator('[data-testid="task-card"]').count();
    const draftCards = await page.locator('[data-testid="draft-task-card"]').count();

    console.log('Task cards found:', taskCards);
    console.log('Draft cards found:', draftCards);
    console.log('Total session responses:', sessionResponses.length);

    // Check HTML content
    const bodyText = await page.textContent('body');
    const hasAuthText = bodyText?.includes('authentication');
    const hasCheckoutText = bodyText?.includes('checkout');

    console.log('Body contains "authentication":', hasAuthText);
    console.log('Body contains "checkout":', hasCheckoutText);

    // This test always passes - it's just for diagnostics
    expect(true).toBe(true);
  });
});
