/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Populate a browser profile with cookies by visiting the test server.
 *
 * Usage:
 *   npx tsx populate-profile.ts --browser chromium|firefox|webkit \
 *       --profile /path/to/profile --url http://localhost:PORT
 *
 * The script launches a headless persistent browser context, navigates to
 * the /set-cookies endpoint to populate the cookie store, then closes the
 * browser so cookies are flushed to disk.
 */

import { chromium, firefox, webkit, type BrowserType } from 'playwright';

function getArg(name: string): string | undefined {
  const idx = process.argv.indexOf(name);
  return idx !== -1 && idx + 1 < process.argv.length ? process.argv[idx + 1] : undefined;
}

function requireArg(name: string): string {
  const value = getArg(name);
  if (!value) {
    console.error(`Missing required argument: ${name}`);
    process.exit(1);
  }
  return value;
}

function getBrowserType(name: string): BrowserType {
  switch (name) {
    case 'chromium':
      return chromium;
    case 'firefox':
      return firefox;
    case 'webkit':
      return webkit;
    default:
      console.error(`Unknown browser: ${name}. Use chromium, firefox, or webkit.`);
      process.exit(1);
  }
}

async function main() {
  const browserName = requireArg('--browser');
  const profilePath = requireArg('--profile');
  const serverUrl = requireArg('--url');
  const executablePath = getArg('--executable-path');

  const browserType = getBrowserType(browserName);

  console.error(`Populating ${browserName} profile at ${profilePath}`);

  const launchOptions: Parameters<BrowserType['launchPersistentContext']>[1] = {
    headless: true,
    timeout: 60000,
  };

  // Chromium-specific flags (not valid for Firefox/WebKit)
  if (browserName === 'chromium') {
    launchOptions.args = [
      '--no-sandbox',
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ];
  }

  if (executablePath) {
    launchOptions.executablePath = executablePath;
  }

  const context = await browserType.launchPersistentContext(profilePath, launchOptions);

  try {
    const page = await context.newPage();

    // Navigate to set-cookies endpoint
    const response = await page.goto(`${serverUrl}/set-cookies`, {
      waitUntil: 'networkidle',
      timeout: 15000,
    });

    if (!response || response.status() !== 200) {
      console.error(`Failed to set cookies: HTTP ${response?.status()}`);
      process.exit(1);
    }

    // Wait a moment for cookies to be flushed
    await page.waitForTimeout(500);

    // Verify cookies were set by checking them
    await page.goto(`${serverUrl}/check-cookies`, {
      waitUntil: 'networkidle',
      timeout: 15000,
    });

    const body = await page.textContent('body');
    const result = JSON.parse(body ?? '{}');
    const cookieCount = Object.keys(result.cookies ?? {}).length;

    console.error(`Set ${cookieCount} cookies in ${browserName} profile`);
    console.log(JSON.stringify({ success: true, cookieCount, cookies: result.cookies }));
  } finally {
    await context.close();
  }
}

main().catch(err => {
  console.error(`Error: ${err.message}`);
  process.exit(1);
});
