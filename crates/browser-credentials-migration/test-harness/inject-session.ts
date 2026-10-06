/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M7 Injector: apply a SessionBundle's storageState into a FRESH Chromium
 * context on the target executor and run verifyLogin against the mock's
 * protected page.
 *
 * Usage:
 *   npx tsx inject-session.ts --browser chromium --storage-state /path/to.json \
 *       --url http://localhost:PORT
 *
 * Prints, as the LAST line of stdout, JSON of the form
 *   { "authenticated": boolean, "localStorage": { ... } }
 * so the Rust harness can decide whether to keep or discard the injected
 * session. The context is always non-persistent (a fresh target profile).
 */

import { readFileSync } from 'node:fs';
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
  const storageStatePath = requireArg('--storage-state');
  const serverUrl = requireArg('--url');

  const browserType = getBrowserType(browserName);
  const storageState = JSON.parse(readFileSync(storageStatePath, 'utf8'));

  const launchArgs =
    browserName === 'chromium'
      ? ['--no-sandbox', '--disable-blink-features=AutomationControlled', '--no-first-run']
      : undefined;

  const browser = await browserType.launch({ headless: true, timeout: 60000, args: launchArgs });
  try {
    // Fresh context seeded with the injected bundle (cookies + localStorage).
    const context = await browser.newContext({ storageState });
    const page = await context.newPage();

    const response = await page.goto(`${serverUrl}/session/protected`, {
      waitUntil: 'networkidle',
      timeout: 15000,
    });
    const body = await page.textContent('body');
    const parsed = JSON.parse(body ?? '{}');
    const authenticated = response?.status() === 200 && parsed.authenticated === true;

    // Confirm localStorage was seeded too (visit the app origin and read it).
    await page.goto(`${serverUrl}/session/protected`, { timeout: 15000 }).catch(() => {});
    const localStorageDump = await page.evaluate(() => {
      const out: Record<string, string> = {};
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (k) out[k] = localStorage.getItem(k) ?? '';
      }
      return out;
    });

    console.error(`Injection verifyLogin authenticated=${authenticated}`);
    console.log(JSON.stringify({ authenticated, localStorage: localStorageDump }));
  } finally {
    await browser.close();
  }
}

main().catch(err => {
  console.error(`Error: ${err.message}`);
  process.exit(1);
});
