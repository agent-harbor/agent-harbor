#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Launch Browser with Profile
 *
 * Opens a Chromium browser with a specific agent browser profile.
 * Use this to manually log into services (ChatGPT, Claude, Gemini, etc.)
 * and the sessions will be saved to the profile directory.
 *
 * These saved sessions will then be reused by:
 * - Playwright MCP tools (when launching claude-with-playwright --profile <name>)
 * - Test scripts (when running with --profile <name>)
 * - Chat sync scripts (when running with --profile <name>)
 *
 * Usage:
 *   npx tsx scripts/launch-profile-browser.ts [--profile <name>] [url]
 *
 * Options:
 *   --profile <name>   Profile to use (default: from AGENT_BROWSER_PROFILE or "default")
 *   url                Optional starting URL (default: about:blank)
 *
 * Examples:
 *   npx tsx scripts/launch-profile-browser.ts --profile zahary
 *   npx tsx scripts/launch-profile-browser.ts --profile metacraft https://chatgpt.com
 *   npx tsx scripts/launch-profile-browser.ts https://claude.ai
 *
 * Workflow:
 *   1. Run this script with desired profile
 *   2. Log into all the services you need
 *   3. Close the browser when done
 *   4. Sessions are saved to the profile directory
 *   5. Use AGENT_BROWSER_PROFILE=<name> claude-with-playwright to use those sessions
 */

import { chromium } from 'playwright';
import {
  parseProfileFromArgs,
  removeProfileFromArgs,
  getProfilePath,
} from './agent-browser-profiles.js';
import * as fs from 'fs';

async function main() {
  console.log('='.repeat(80));
  console.log('Launch Browser with Profile');
  console.log('='.repeat(80));
  console.log();

  // Parse profile from args
  const profileName = parseProfileFromArgs();
  const remainingArgs = removeProfileFromArgs(process.argv.slice(2));
  const startUrl = remainingArgs[0] || 'about:blank';

  // Get profile path
  const profilePath = getProfilePath(profileName);

  console.log(`Profile: ${profileName}`);
  console.log(`Profile directory: ${profilePath}`);
  console.log(`Starting URL: ${startUrl}`);
  console.log();

  // Ensure profile directory exists
  if (!fs.existsSync(profilePath)) {
    console.log('Creating profile directory...');
    fs.mkdirSync(profilePath, { recursive: true });
  }

  // Get chromium path from environment (set by Nix flake)
  const chromiumPath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (!chromiumPath) {
    console.error('ERROR: PLAYWRIGHT_CHROMIUM_EXECUTABLE not set');
    console.error('Make sure you are running in the Nix dev shell');
    process.exit(1);
  }

  console.log('Launching browser...');
  console.log('(Close the browser window when you are done setting up logins)');
  console.log();

  // Launch persistent context with the profile
  const context = await chromium.launchPersistentContext(profilePath, {
    headless: false, // Visible so user can interact
    executablePath: chromiumPath,
    timeout: 0, // No timeout - allow unlimited time for user to set up logins
    args: [
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
    ],
    viewport: { width: 1280, height: 900 },
  });

  const page = context.pages()[0] || (await context.newPage());

  // Set a generous default timeout for all page operations (2 minutes)
  // This prevents timeouts while user is manually interacting with the browser
  page.setDefaultTimeout(120000);

  // Navigate to starting URL
  if (startUrl !== 'about:blank') {
    await page.goto(startUrl, { timeout: 60000 });
  }

  console.log('Browser launched successfully!');
  console.log();
  console.log('Tips:');
  console.log('  - Log into ChatGPT, Claude, Gemini, Grok, etc.');
  console.log('  - All sessions will be saved to the profile directory');
  console.log('  - Close the browser when done');
  console.log('  - Use: AGENT_BROWSER_PROFILE=' + profileName + ' claude-with-playwright');
  console.log('  - Or: export AGENT_BROWSER_PROFILE=' + profileName);
  console.log();

  // Wait for context to close (when user closes browser)
  // Set timeout to 0 (infinite) to allow unlimited time for setup
  await context.waitForEvent('close', { timeout: 0 });

  console.log();
  console.log('='.repeat(80));
  console.log('Browser closed. Sessions saved to profile directory.');
  console.log('='.repeat(80));
}

main().catch(error => {
  console.error('Error:', error);
  process.exit(1);
});
