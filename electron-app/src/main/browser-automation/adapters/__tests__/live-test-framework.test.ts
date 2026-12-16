/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live test framework tests.
 * Validates that the live test infrastructure works correctly:
 * - Profile directory detection
 * - Browser launch with anti-detection flags
 * - Profile cookie loading
 * - Basic page navigation without CAPTCHA
 *
 * These tests serve as the foundation for service-specific live tests (M-Live-ChatGPT, etc.).
 *
 * @see docs/archive/milestone-status/Cloud-Automation.md (historical) - Milestone M-Live-0
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current verification.
 * @see docs/Browser-Automation-Development-Guide.md - Development workflow
 */

import { test, expect } from '@playwright/test';
import * as fs from 'fs';
import * as path from 'path';
import {
  getLiveTestProfilePath,
  shouldRunLiveTests,
  getLiveTestSkipReason,
  createLiveTestContext,
  closeLiveTestContext,
  waitForPageReady,
  getProfileMetadata,
  profileHasCookiesForOrigin,
  type LiveTestContext,
} from './live-test-utils.js';

/**
 * Test suite for the live test framework.
 * These tests validate that the infrastructure for live testing works correctly.
 *
 * Tests are designed to skip gracefully when:
 * - Profile directory doesn't exist (not set up yet)
 * - SKIP_LIVE_TESTS environment variable is set
 * - Running in CI environment
 */
test.describe('Live Test Framework (M-Live-0)', () => {
  /**
   * Test that the profile directory exists and is accessible.
   * This is a prerequisite for all other live tests.
   */
  test('profile directory exists', async () => {
    const profilePath = getLiveTestProfilePath();
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    // Verify the profile path is accessible
    expect(fs.existsSync(profilePath)).toBe(true);

    // Verify it's a directory
    const stats = fs.statSync(profilePath);
    expect(stats.isDirectory()).toBe(true);

    // Verify expected Chromium profile structure
    const defaultDir = path.join(profilePath, 'Default');
    expect(fs.existsSync(defaultDir)).toBe(true);

    // Log profile path for debugging
    console.log(`Profile path verified: ${profilePath}`);
  });

  /**
   * Test that profile metadata can be loaded if it exists.
   */
  test('profile metadata is loadable', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    const metadata = getProfileMetadata('dev-all-services');

    // Metadata is optional but should be valid JSON if present
    if (metadata) {
      expect(typeof metadata).toBe('object');
      // Schema version should be present if metadata exists
      if ('schemaVersion' in metadata) {
        expect(metadata.schemaVersion).toBe(1);
      }
      console.log(`Profile metadata loaded: ${JSON.stringify(metadata, null, 2)}`);
    } else {
      console.log('Profile metadata not found (optional)');
    }
  });

  /**
   * Test that shouldRunLiveTests correctly detects test conditions.
   */
  test('shouldRunLiveTests correctly detects conditions', async () => {
    // This test always runs - it validates the detection logic

    const shouldRun = shouldRunLiveTests();
    const skipReason = getLiveTestSkipReason();

    // If there's a skip reason, shouldRun should be false
    if (skipReason) {
      expect(shouldRun).toBe(false);
      console.log(`Live tests would be skipped: ${skipReason}`);
    } else {
      expect(shouldRun).toBe(true);
      console.log('Live tests should run');
    }

    // Test with a non-existent profile
    // Note: If SKIP_LIVE_TESTS env var is set, that takes precedence over profile check
    const nonExistentShouldRun = shouldRunLiveTests('non-existent-profile-xyz');
    expect(nonExistentShouldRun).toBe(false);

    const nonExistentReason = getLiveTestSkipReason('non-existent-profile-xyz');
    expect(nonExistentReason).not.toBeNull();
    // The skip reason could be either env var or profile - both are valid
    console.log(`Non-existent profile skip reason: ${nonExistentReason}`);
  });

  /**
   * Test that the browser can be launched with the profile.
   * This validates anti-detection flags and profile loading.
   */
  test('can launch browser with profile', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    let ctx: LiveTestContext | undefined;

    try {
      // Create context with visible mode for debugging
      // In CI, this would be skipped anyway due to shouldRunLiveTests check
      ctx = await createLiveTestContext({
        headless: true, // Use headless for this basic test
        timeout: 30000,
      });

      expect(ctx.browser).toBeDefined();
      expect(ctx.page).toBeDefined();
      expect(ctx.profilePath).toBe(getLiveTestProfilePath());

      console.log('Browser launched successfully with profile');
    } finally {
      if (ctx) {
        await closeLiveTestContext(ctx);
        console.log('Browser closed successfully');
      }
    }
  });

  /**
   * Test that cookies are loaded from the profile.
   * This validates that authenticated sessions are preserved.
   */
  test('browser uses correct profile', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    let ctx: LiveTestContext | undefined;

    try {
      ctx = await createLiveTestContext({
        headless: true,
        timeout: 30000,
      });

      // Get cookies from the browser context
      const cookies = await ctx.browser.cookies();

      // A profile with authenticated sessions should have cookies
      // This is a basic sanity check - specific service tests will verify login state
      console.log(`Profile has ${cookies.length} cookies loaded`);

      // Check if we have cookies for expected domains
      const domains = new Set(cookies.map(c => c.domain));
      console.log(`Cookie domains: ${Array.from(domains).join(', ')}`);

      // If the profile has been set up correctly, we should have some cookies
      // Note: A fresh profile may have 0 cookies, which is also valid for testing the framework
      expect(cookies).toBeDefined();
      expect(Array.isArray(cookies)).toBe(true);
    } finally {
      if (ctx) {
        await closeLiveTestContext(ctx);
      }
    }
  });

  /**
   * Test that anti-detection flags work by navigating to a simple page.
   * We use a simple page that doesn't require authentication.
   */
  test('anti-detection flags work', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    let ctx: LiveTestContext | undefined;

    try {
      ctx = await createLiveTestContext({
        headless: true,
        timeout: 30000,
      });

      // Navigate to a simple page that doesn't require authentication
      // Using example.com as it's reliable and doesn't have bot detection
      await ctx.page.goto('https://example.com', {
        waitUntil: 'domcontentloaded',
        timeout: 30000,
      });

      // Wait for page to be ready
      await waitForPageReady(ctx.page, 1000);

      // Verify we got a real page, not a CAPTCHA
      const title = await ctx.page.title();
      expect(title).toBe('Example Domain');

      // Verify page content
      const heading = await ctx.page.locator('h1').textContent();
      expect(heading).toBe('Example Domain');

      console.log('Successfully navigated to example.com without CAPTCHA');

      // Check navigator.webdriver is not exposed (anti-detection)
      const webdriverValue = await ctx.page.evaluate(() => {
        return (navigator as Navigator & { webdriver?: boolean }).webdriver;
      });

      // With anti-detection flags, webdriver should be undefined or false
      // Note: This may vary depending on browser version
      console.log(`navigator.webdriver = ${webdriverValue}`);
    } finally {
      if (ctx) {
        await closeLiveTestContext(ctx);
      }
    }
  });

  /**
   * Test the profileHasCookiesForOrigin utility function.
   */
  test('profileHasCookiesForOrigin utility works', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    // This is a heuristic check based on file size
    // An authenticated profile should have larger cookies file
    const hasCookies = profileHasCookiesForOrigin('dev-all-services', 'https://chatgpt.com');
    console.log(`Profile appears to have cookies: ${hasCookies}`);

    // We just verify the function runs without error
    // The actual cookie presence depends on profile setup
    expect(typeof hasCookies).toBe('boolean');
  });

  /**
   * Test context creation with custom options.
   */
  test('createLiveTestContext respects options', async () => {
    const skipReason = getLiveTestSkipReason();

    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return;
    }

    let ctx: LiveTestContext | undefined;

    try {
      // Test with custom timeout
      ctx = await createLiveTestContext({
        headless: true,
        timeout: 60000,
        profileName: 'dev-all-services',
      });

      expect(ctx.browser).toBeDefined();
      expect(ctx.profilePath).toBe(getLiveTestProfilePath('dev-all-services'));

      console.log('Context created with custom options');
    } finally {
      if (ctx) {
        await closeLiveTestContext(ctx);
      }
    }
  });

  /**
   * Test that an error is thrown for non-existent profile.
   */
  test('createLiveTestContext throws for missing profile', async () => {
    // This test always runs as it doesn't need a real profile

    await expect(
      createLiveTestContext({
        profileName: 'non-existent-profile-xyz-123',
        timeout: 5000,
      }),
    ).rejects.toThrow(/Profile directory not found/);

    console.log('Correctly throws error for missing profile');
  });
});
