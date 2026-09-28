/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M7 SessionBundle Collector A: capture a Playwright `storageState` snapshot
 * (cookies + localStorage + IndexedDB) from an AH-managed Chromium profile.
 *
 * Usage:
 *   npx tsx capture-session.ts --browser chromium --profile /path/to/profile \
 *       --url http://localhost:PORT [--dbsc]
 *
 * The script launches a persistent context on the profile, navigates to the
 * mock's /session/app surface (which sets a session cookie + seeds
 * localStorage), then prints the storageState JSON as the LAST line of stdout
 * for the Rust harness to parse. With --dbsc the mock additionally marks the
 * session device-bound so the migration gate can be exercised.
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
  const dbsc = process.argv.includes('--dbsc');

  const browserType = getBrowserType(browserName);

  const launchOptions: Parameters<BrowserType['launchPersistentContext']>[1] = {
    headless: true,
    timeout: 60000,
  };
  if (browserName === 'chromium') {
    launchOptions.args = [
      '--no-sandbox',
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ];
  }

  const context = await browserType.launchPersistentContext(profilePath, launchOptions);
  try {
    const page = await context.newPage();
    const appUrl = `${serverUrl}/session/app${dbsc ? '?dbsc=1' : ''}`;
    const response = await page.goto(appUrl, { waitUntil: 'networkidle', timeout: 15000 });
    if (!response || response.status() !== 200) {
      console.error(`Failed to establish session: HTTP ${response?.status()}`);
      process.exit(1);
    }

    // storageState with indexedDB:true is the portable cookies+localStorage+
    // IndexedDB snapshot. Some Playwright builds don't accept the option object;
    // fall back to the plain call.
    let state;
    try {
      state = await context.storageState({ indexedDB: true } as never);
    } catch {
      state = await context.storageState();
    }

    console.error(
      `Captured ${state.cookies.length} cookies and ${state.origins.length} origins`,
    );
    // LAST line = the JSON snapshot.
    console.log(JSON.stringify(state));
  } finally {
    await context.close();
  }
}

main().catch(err => {
  console.error(`Error: ${err.message}`);
  process.exit(1);
});
