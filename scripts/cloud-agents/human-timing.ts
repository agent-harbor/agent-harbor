/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Human-Like Input Timing Utilities
 *
 * Provides functions to simulate human-like interaction timing to avoid
 * triggering bot detection based on timing analysis.
 *
 * Design rationale:
 * - Bot detection systems analyze input timing patterns
 * - Perfectly consistent timing is a strong bot signal
 * - Human typing has natural variation and occasional pauses
 * - Click timing varies based on UI complexity
 * - Random delays prevent pattern recognition
 *
 * References:
 * - docs/Browser-Automation-Development-Guide.md - "Use slowly: true for typing"
 * - Playwright pressSequentially() - Human-like typing simulation
 */

import type { Locator, Page } from 'playwright';

/**
 * Timing configuration for human-like interactions
 */
export interface HumanTimingConfig {
  /** Base delay between keystrokes in milliseconds (default: 50-150ms range) */
  baseKeystrokeDelay?: number;

  /** Maximum random variance to add to keystroke delay (default: 100ms) */
  keystrokeVariance?: number;

  /** Delay before clicking after hovering (default: 100-300ms) */
  preClickDelay?: number;

  /** Delay after clicking before next action (default: 200-500ms) */
  postClickDelay?: number;

  /** Minimum delay for any random delay (default: 10ms) */
  minDelay?: number;

  /** Maximum delay for any random delay (default: 2000ms) */
  maxDelay?: number;
}

/**
 * Default timing configuration based on empirical human behavior
 */
export const DEFAULT_TIMING_CONFIG: Required<HumanTimingConfig> = {
  baseKeystrokeDelay: 100, // Average human typing: 100ms between keystrokes
  keystrokeVariance: 100, // Variance: 0-100ms additional delay
  preClickDelay: 200, // Humans typically pause before clicking
  postClickDelay: 350, // Humans pause after clicks to see results
  minDelay: 10,
  maxDelay: 2000,
};

/**
 * Generate a random delay within a range
 *
 * @param min - Minimum delay in milliseconds
 * @param max - Maximum delay in milliseconds
 * @returns Random delay value
 */
export function randomDelay(min: number, max: number): number {
  return Math.floor(Math.random() * (max - min + 1)) + min;
}

/**
 * Wait for a random duration
 *
 * Useful for adding unpredictable delays between actions to avoid
 * timing-based bot detection.
 *
 * @param min - Minimum delay in milliseconds
 * @param max - Maximum delay in milliseconds
 * @param page - Playwright page instance (for waitForTimeout)
 */
export async function waitRandom(page: Page, min: number, max: number): Promise<void> {
  const delay = randomDelay(min, max);
  await page.waitForTimeout(delay);
}

/**
 * Type text with human-like timing
 *
 * This function uses Playwright's pressSequentially() which:
 * - Triggers individual keydown/keypress/keyup events for each character
 * - Allows customizable delay between keystrokes
 * - Properly triggers JavaScript event handlers
 *
 * The timing variation prevents detection based on perfectly uniform typing speed.
 *
 * @param locator - Playwright locator for the input element
 * @param text - Text to type
 * @param config - Optional timing configuration
 */
export async function humanTypeText(
  locator: Locator,
  text: string,
  config: HumanTimingConfig = {},
): Promise<void> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };

  // Calculate delay for this typing session
  // Base delay + random variance
  const delay = timingConfig.baseKeystrokeDelay + randomDelay(0, timingConfig.keystrokeVariance);

  // Use Playwright's pressSequentially with delay between keystrokes
  await locator.pressSequentially(text, {
    delay,
  });
}

/**
 * Click an element with human-like timing
 *
 * Adds natural delays before and after clicking to simulate human behavior:
 * 1. Small random delay before clicking (human decision time)
 * 2. Perform the click
 * 3. Longer random delay after clicking (human observes result)
 *
 * @param locator - Playwright locator for the element to click
 * @param config - Optional timing configuration
 */
export async function humanClick(locator: Locator, config: HumanTimingConfig = {}): Promise<void> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };
  const page = locator.page();

  // Pre-click delay: human decision/aim time
  const preDelay = randomDelay(timingConfig.preClickDelay * 0.5, timingConfig.preClickDelay * 1.5);
  await page.waitForTimeout(preDelay);

  // Perform the click
  await locator.click();

  // Post-click delay: human observes result
  const postDelay = randomDelay(
    timingConfig.postClickDelay * 0.5,
    timingConfig.postClickDelay * 1.5,
  );
  await page.waitForTimeout(postDelay);
}

/**
 * Hover over an element with human-like timing
 *
 * Simulates the natural movement delay before hovering.
 *
 * @param locator - Playwright locator for the element to hover
 * @param config - Optional timing configuration
 */
export async function humanHover(locator: Locator, config: HumanTimingConfig = {}): Promise<void> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };
  const page = locator.page();

  // Pre-hover delay: mouse movement time
  const delay = randomDelay(timingConfig.minDelay, timingConfig.preClickDelay);
  await page.waitForTimeout(delay);

  await locator.hover();
}

/**
 * Scroll with human-like behavior
 *
 * Humans don't scroll perfectly smoothly - they scroll in chunks with pauses.
 * This function simulates that behavior.
 *
 * @param page - Playwright page instance
 * @param targetY - Target Y position to scroll to
 * @param config - Optional timing configuration
 */
export async function humanScroll(
  page: Page,
  targetY: number,
  config: HumanTimingConfig = {},
): Promise<void> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };

  // Get current scroll position
  const currentY = await page.evaluate(() => window.scrollY);

  // Calculate scroll distance
  const distance = targetY - currentY;
  const direction = distance > 0 ? 1 : -1;
  const absDistance = Math.abs(distance);

  // Scroll in chunks (humans don't scroll perfectly smooth)
  const chunkSize = randomDelay(100, 300);
  let scrolled = 0;

  while (scrolled < absDistance) {
    const nextChunk = Math.min(chunkSize, absDistance - scrolled);
    const nextY = currentY + direction * (scrolled + nextChunk);

    await page.evaluate(y => window.scrollTo(0, y), nextY);

    scrolled += nextChunk;

    // Pause between scroll chunks
    if (scrolled < absDistance) {
      await page.waitForTimeout(randomDelay(50, 150));
    }
  }

  // Final pause after scrolling
  await page.waitForTimeout(randomDelay(timingConfig.minDelay, timingConfig.postClickDelay));
}

/**
 * Select option from dropdown with human-like timing
 *
 * @param locator - Playwright locator for the select element
 * @param value - Value to select
 * @param config - Optional timing configuration
 */
export async function humanSelectOption(
  locator: Locator,
  value: string,
  config: HumanTimingConfig = {},
): Promise<void> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };
  const page = locator.page();

  // Pre-selection delay
  await page.waitForTimeout(randomDelay(timingConfig.minDelay, timingConfig.preClickDelay));

  // Perform selection
  await locator.selectOption(value);

  // Post-selection delay
  await page.waitForTimeout(randomDelay(timingConfig.minDelay, timingConfig.postClickDelay));
}

/**
 * Wait for a condition with human-like checking intervals
 *
 * Instead of polling at fixed intervals, use random intervals to avoid
 * timing-based detection.
 *
 * @param checkFn - Function that returns true when condition is met
 * @param timeoutMs - Maximum time to wait in milliseconds
 * @param config - Optional timing configuration
 * @returns true if condition was met, false if timeout
 */
export async function waitForCondition(
  checkFn: () => Promise<boolean> | boolean,
  timeoutMs: number = 30000,
  config: HumanTimingConfig = {},
): Promise<boolean> {
  const timingConfig = { ...DEFAULT_TIMING_CONFIG, ...config };
  const startTime = Date.now();

  while (Date.now() - startTime < timeoutMs) {
    if (await checkFn()) {
      return true;
    }

    // Wait with random interval between checks
    const checkInterval = randomDelay(timingConfig.minDelay * 10, timingConfig.minDelay * 50);
    await new Promise(resolve => setTimeout(resolve, checkInterval));
  }

  return false;
}
