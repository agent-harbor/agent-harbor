/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Verify cookies in a browser profile by visiting the test server.
 *
 * Usage:
 *   npx tsx verify-profile.ts --browser chromium|firefox|webkit \
 *       --profile /path/to/profile --url http://localhost:PORT
 *
 * The script launches a headless persistent browser context with the given
 * profile, navigates to the /check-cookies endpoint, and prints the JSON
 * response to stdout for the Rust test harness to parse.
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

  console.error(`Verifying ${browserName} profile at ${profilePath}`);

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

    // Navigate to check-cookies endpoint
    const response = await page.goto(`${serverUrl}/check-cookies`, {
      waitUntil: 'networkidle',
      timeout: 15000,
    });

    if (!response || response.status() !== 200) {
      console.error(`Failed to check cookies: HTTP ${response?.status()}`);
      process.exit(1);
    }

    const body = await page.textContent('body');
    const result = JSON.parse(body ?? '{}');
    const cookieCount = Object.keys(result.cookies ?? {}).length;

    console.error(`Found ${cookieCount} cookies in ${browserName} profile`);

    // Also check /subpath/check for path-scoped cookies
    const subpathResponse = await page.goto(`${serverUrl}/subpath/check`, {
      waitUntil: 'networkidle',
      timeout: 15000,
    });

    let subpathCookies = {};
    if (subpathResponse && subpathResponse.status() === 200) {
      const subpathBody = await page.textContent('body');
      const subpathResult = JSON.parse(subpathBody ?? '{}');
      subpathCookies = subpathResult.cookies ?? {};
    }

    // Output the combined result as JSON to stdout
    console.log(
      JSON.stringify({
        success: true,
        cookies: result.cookies,
        subpathCookies,
        cookieCount,
      }),
    );
  } finally {
    await context.close();
  }
}

main().catch(err => {
  console.error(`Error: ${err.message}`);
  process.exit(1);
});
