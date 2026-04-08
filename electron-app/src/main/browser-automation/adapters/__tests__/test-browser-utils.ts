/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared browser launch utility for adapter tests.
 * Configures Chromium with CI-appropriate settings (Nix browser path,
 * sandbox disabled on CI runners where user namespaces are unavailable).
 */

import { chromium } from 'playwright';
import type { Browser } from 'playwright';

/**
 * Launch a headless Chromium browser with CI-appropriate settings.
 *
 * - Uses PLAYWRIGHT_CHROMIUM_EXECUTABLE if set (Nix devshell provides this)
 * - Disables sandbox and /dev/shm usage in CI (runners may lack user namespaces)
 */
export async function launchTestBrowser(): Promise<Browser> {
  const args: string[] = [];

  if (process.env.CI) {
    args.push('--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote');
  }

  return chromium.launch({
    headless: true,
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE || undefined,
    args: args.length > 0 ? args : undefined,
  });
}
