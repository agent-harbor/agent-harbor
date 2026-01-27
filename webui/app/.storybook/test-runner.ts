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
 * Reference: https://storybook.js.org/docs/writing-tests/integrations/test-runner
 */
import type { TestRunnerConfig } from '@storybook/test-runner';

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
};

export default config;
