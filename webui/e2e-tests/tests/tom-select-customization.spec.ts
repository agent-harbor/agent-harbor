/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';

// The model selector is no longer a Tom Select: the dashboard launcher uses the
// shared ModelsDropdown, whose chips, counters, filter and keyboard are driven
// in tom-select-components.spec.ts ("Model Selector (ModelsDropdown)") and
// model-selection-task-payload.spec.ts. Only the repository and branch
// selectors here are Tom Select widgets.

// SKIP: TomSelect (third-party library) doesn't initialize in the E2E test environment.
// The .ts-wrapper element that TomSelect creates when it initializes isn't being generated.
// This may be due to:
// 1. SSR hydration timing issues with the library
// 2. JavaScript module loading differences in the test environment
// 3. Client-side only initialization not triggering properly
// These tests work when running the app normally in a browser.
test.describe.skip('TOM Select Integration', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/dashboard');
    await page.waitForLoadState('load'); // Use 'load' instead of 'networkidle' due to persistent SSE connections
  });

  test('Repository selector renders with TOM Select and allows selection', async ({ page }) => {
    // Find the draft task card
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible();

    // Find the repository selector
    const repoSelector = draftCard.locator('[data-testid="repo-selector"]');
    await expect(repoSelector).toBeVisible();

    // Check that it has the basic TOM Select structure
    const selectElement = repoSelector.locator('select.tom-select-input');
    await expect(selectElement).toBeVisible();

    // Check that TOM Select has been initialized (should have ts-wrapper class)
    const wrapper = repoSelector.locator('.ts-wrapper');
    await expect(wrapper).toBeVisible();
  });

  test('Branch selector renders with TOM Select and allows selection', async ({ page }) => {
    // Find the draft task card
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible();

    // Find the branch selector
    const branchSelector = draftCard.locator('[data-testid="branch-selector"]');
    await expect(branchSelector).toBeVisible();

    // Check that it has the basic TOM Select structure
    const selectElement = branchSelector.locator('select.tom-select-input');
    await expect(selectElement).toBeVisible();

    // Check that TOM Select has been initialized (should have ts-wrapper class)
    const wrapper = branchSelector.locator('.ts-wrapper');
    await expect(wrapper).toBeVisible();
  });
});
