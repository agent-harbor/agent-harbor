/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Storybook test-runner configuration.
 *
 * This file configures the @storybook/test-runner package which transforms
 * each story into a Jest test case running in a headless Playwright browser.
 *
 * Each story is validated in two ways:
 * 1. It renders without throwing (default behavior)
 * 2. No console.error() calls during rendering (custom postVisit hook)
 *
 * Reference: https://storybook.js.org/docs/writing-tests/integrations/test-runner
 */
import type { TestRunnerConfig } from '@storybook/test-runner';
import { getStoryContext } from '@storybook/test-runner';

const config: TestRunnerConfig = {
  /**
   * Tags-based filtering for test execution.
   *
   * Stories tagged with 'skip-test' will be excluded from automated test runs.
   * This is useful for stories that require manual interaction or have known
   * environment-specific issues (e.g., stories needing network access).
   */
  tags: {
    skip: ['skip-test'],
  },

  /**
   * Pre-visit hook that runs before each story renders.
   *
   * Resets the collector installed by `.storybook/preview.tsx`. The preview
   * iframe is reused across stories in a worker, so without this an error
   * emitted by one story would fail every story that follows it.
   */
  async preVisit(page) {
    await page.evaluate(() => {
      (window as any).__STORYBOOK_CONSOLE_ERRORS__ = [];
    });
  },

  /**
   * Post-visit hook that runs after each story renders.
   *
   * Collects console.error() messages emitted during rendering and fails
   * the test if any are found. This catches runtime errors that don't throw
   * (e.g., SolidJS warnings promoted to errors, rejected fetches surfaced by
   * a component, missing context providers).
   *
   * The collector itself lives in `.storybook/preview.tsx` — it has to be
   * installed inside the preview iframe, and the test-runner does not provide
   * one. Before that was wired up this hook read an undefined global, so it
   * always saw zero errors and never failed anything.
   */
  async postVisit(page, context) {
    // Collect console errors from the story iframe
    const storyContext = await getStoryContext(page, context);

    // Skip console error checking for stories that opt out
    if (storyContext.tags?.includes('skip-console-errors')) {
      return;
    }

    const logs = await page.evaluate(() => {
      const collected = (window as any).__STORYBOOK_CONSOLE_ERRORS__;
      if (!Array.isArray(collected)) {
        // The collector is a hard requirement: silently treating a missing
        // one as "no errors" is exactly how this check sat dead.
        throw new Error(
          'Storybook console-error collector missing. Expected ' +
            '`window.__STORYBOOK_CONSOLE_ERRORS__` to be installed by ' +
            '.storybook/preview.tsx.',
        );
      }
      return collected;
    });

    if (logs.length > 0) {
      throw new Error(
        `Story "${context.title} / ${context.name}" emitted ${logs.length} console error(s):\n` +
          logs.map((msg: string) => `  • ${msg}`).join('\n'),
      );
    }
  },
};

export default config;
