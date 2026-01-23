#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Login verification script for browser automation profiles.
 * Checks if each service profile has an authenticated session.
 *
 * Usage:
 *   npx ts-node scripts/verify-logins.ts [options]
 *
 * Options:
 *   --profile <name>   Use specific profile (default: dev-all-services)
 *   --visible          Show browser window (default: headless)
 *   --debug            Show debug info and save screenshots
 *   --service <name>   Check only specific service (ChatGPT, Claude, etc.)
 *
 * Examples:
 *   npx ts-node scripts/verify-logins.ts
 *   npx ts-node scripts/verify-logins.ts --visible --debug
 *   npx ts-node scripts/verify-logins.ts --service ChatGPT --visible
 */

import { chromium } from 'playwright';
import * as path from 'path';
import * as os from 'os';
import * as fs from 'fs';
import { execSync } from 'child_process';

interface ServiceCheck {
  name: string;
  profileDir: string;
  url: string;
  loggedInSelectors: string[];
  loggedOutSelectors: string[];
}

const PROFILES_BASE = path.join(os.homedir(), '.local/share/agent-browser-profiles');

// Default to consolidated profile, with fallback to individual profiles
const CONSOLIDATED_PROFILE = 'dev-all-services';

// Services with aggressive bot detection that require visible mode
const SERVICES_REQUIRING_VISIBLE = ['ChatGPT', 'Claude', 'Gemini', 'Grok'];

const services: ServiceCheck[] = [
  {
    name: 'ChatGPT',
    profileDir: CONSOLIDATED_PROFILE,
    url: 'https://chatgpt.com',
    // Selectors based on accessibility tree exploration (2026-01-23)
    loggedInSelectors: [
      // Email visible in profile menu button (most reliable)
      'button:has-text("@gmail.com")',
      'button:has-text("@")',
      // Profile button with user name
      '[aria-label="Open profile menu"]',
      // Sidebar shows user email
      'nav:has-text("Chat history") >> text=@',
    ],
    loggedOutSelectors: [
      'button:has-text("Log in")',
      'button:has-text("Sign up")',
      'a[href*="/auth/login"]',
    ],
  },
  {
    name: 'Claude',
    profileDir: CONSOLIDATED_PROFILE,
    url: 'https://claude.ai',
    // Selectors based on accessibility tree exploration (2026-01-23)
    loggedInSelectors: [
      // Profile button shows user name and plan (partial match)
      'button:has-text("plan")',
      // New chat link only visible when logged in
      'a[href="/new"]:has-text("New chat")',
      // Sidebar navigation
      'nav[aria-label="Sidebar"]',
    ],
    loggedOutSelectors: [
      'button:has-text("Continue with Google")',
      'button:has-text("Continue with email")',
      'a:has-text("Log in")',
    ],
  },
  {
    name: 'Gemini',
    profileDir: CONSOLIDATED_PROFILE,
    url: 'https://gemini.google.com',
    loggedInSelectors: [
      // Google Account button with email in aria-label
      'button[aria-label*="Google Account"]',
      // Chat input area (textbox role)
      '[role="textbox"][aria-label*="prompt"]',
      // New chat link
      'a[href="/app"]:has-text("New chat")',
      // Chats heading in sidebar
      'h1:has-text("Chats")',
    ],
    loggedOutSelectors: ['a[href*="ServiceLogin"]', 'button:has-text("Sign in")'],
  },
  {
    name: 'Grok',
    profileDir: CONSOLIDATED_PROFILE,
    url: 'https://grok.com',
    // Selectors based on accessibility tree exploration (2026-01-23)
    loggedInSelectors: [
      // Profile picture button
      'button:has-text("pfp")',
      'img[alt="pfp"]',
      // Projects link in sidebar
      'a[href*="/project"]',
      // History section
      'button:has-text("History")',
      // Chat input
      'p:has-text("What do you want to know")',
    ],
    loggedOutSelectors: [
      'button:has-text("Sign in")',
      'a[href*="sign-in"]',
      'button:has-text("Log in")',
    ],
  },
  {
    name: 'GitHub',
    profileDir: CONSOLIDATED_PROFILE,
    url: 'https://github.com',
    loggedInSelectors: [
      'img.avatar',
      '[data-login]',
      'summary[aria-label="View profile and more"]',
      // Dashboard elements only visible when logged in
      'a[href="/dashboard"]',
    ],
    loggedOutSelectors: ['a[href="/login"]', 'a[href="/signup"]', 'a:has-text("Sign in")'],
  },
];

async function checkService(service: ServiceCheck): Promise<{ success: boolean; message: string }> {
  const profilePath = path.join(PROFILES_BASE, service.profileDir, 'browsers/chromium');

  if (!fs.existsSync(profilePath)) {
    return { success: false, message: `Profile directory not found: ${profilePath}` };
  }

  // Use system chromium (from Nix) instead of Playwright's bundled browser
  const chromiumPath =
    process.env.CHROMIUM_PATH || execSync('which chromium', { encoding: 'utf-8' }).trim();

  // Services with aggressive bot detection (Cloudflare CAPTCHA) need visible mode
  const requiresVisible = SERVICES_REQUIRING_VISIBLE.includes(service.name);
  const explicitHeadless = process.argv.includes('--headless');
  const explicitVisible = process.argv.includes('--visible');

  // Use visible mode if: explicitly requested, OR service requires it (unless --headless forced)
  const headless = explicitHeadless ? true : explicitVisible || requiresVisible ? false : true;

  let context;
  try {
    context = await chromium.launchPersistentContext(profilePath, {
      headless,
      executablePath: chromiumPath,
      timeout: 60000,
      // Anti-detection flags (similar to Playwright MCP)
      args: [
        '--disable-blink-features=AutomationControlled',
        '--disable-features=AutomationControlled',
        '--no-first-run',
        '--disable-infobars',
      ],
      ignoreDefaultArgs: ['--enable-automation'],
    });

    const page = await context.newPage();
    // Use 'networkidle' to wait for the page to fully load (including Cloudflare challenges)
    await page.goto(service.url, { waitUntil: 'networkidle', timeout: 60000 });

    // Wait for JavaScript to hydrate the page (SPA frameworks need time)
    // Services with Cloudflare challenges need longer wait times
    const waitTime = SERVICES_REQUIRING_VISIBLE.includes(service.name) ? 12000 : 8000;
    await page.waitForTimeout(waitTime);

    // Some sites (like Claude) use client-side redirects after checking session cookies
    // Wait for URL to potentially change from /login to the main app
    const currentUrl = page.url();
    if (currentUrl.includes('/login') || currentUrl.includes('/auth')) {
      // Wait a bit more for potential redirect
      await page.waitForTimeout(5000);
    }

    const debug = process.argv.includes('--debug');

    if (debug) {
      console.log(`  [debug] Final URL: ${page.url()}`);
      console.log(`  [debug] Profile path: ${profilePath}`);
    }

    // Check for logged-in indicators
    for (const selector of service.loggedInSelectors) {
      try {
        const element = await page.locator(selector).first();
        const visible = await element.isVisible({ timeout: 2000 });
        if (debug) console.log(`  [debug] loggedIn selector "${selector}": ${visible}`);
        if (visible) {
          return { success: true, message: `Logged in (found: ${selector})` };
        }
      } catch (e) {
        if (debug) console.log(`  [debug] loggedIn selector "${selector}": error - ${e}`);
      }
    }

    // Check for logged-out indicators
    for (const selector of service.loggedOutSelectors) {
      try {
        const element = await page.locator(selector).first();
        const visible = await element.isVisible({ timeout: 2000 });
        if (debug) console.log(`  [debug] loggedOut selector "${selector}": ${visible}`);
        if (visible) {
          return { success: false, message: `Not logged in (found: ${selector})` };
        }
      } catch (e) {
        if (debug) console.log(`  [debug] loggedOut selector "${selector}": error - ${e}`);
      }
    }

    if (debug) {
      // Take a screenshot for debugging
      const screenshotPath = `/tmp/verify-${service.profileDir}.png`;
      await page.screenshot({ path: screenshotPath });
      console.log(`  [debug] Screenshot saved to ${screenshotPath}`);
    }

    return { success: false, message: 'Could not determine login state' };
  } catch (error) {
    return {
      success: false,
      message: `Error: ${error instanceof Error ? error.message : String(error)}`,
    };
  } finally {
    if (context) {
      await context.close();
    }
  }
}

function getArg(name: string): string | undefined {
  const idx = process.argv.indexOf(name);
  if (idx !== -1 && idx + 1 < process.argv.length) {
    return process.argv[idx + 1];
  }
  return undefined;
}

async function main() {
  // Parse command line arguments
  const profileArg = getArg('--profile');
  const serviceFilter = getArg('--service');

  // Override profile if specified
  if (profileArg) {
    for (const service of services) {
      service.profileDir = profileArg;
    }
    console.log(`Using profile: ${profileArg}\n`);
  } else {
    console.log(`Using profile: ${CONSOLIDATED_PROFILE}\n`);
  }

  // Filter services if specified
  const servicesToCheck = serviceFilter
    ? services.filter(s => s.name.toLowerCase() === serviceFilter.toLowerCase())
    : services;

  if (servicesToCheck.length === 0) {
    console.error(`Service not found: ${serviceFilter}`);
    console.log(`Available services: ${services.map(s => s.name).join(', ')}`);
    process.exit(1);
  }

  console.log('Verifying browser profile logins...\n');

  const results: { name: string; success: boolean; message: string }[] = [];

  for (const service of servicesToCheck) {
    process.stdout.write(`Checking ${service.name}... `);
    const result = await checkService(service);
    results.push({ name: service.name, ...result });
    console.log(result.success ? `✅ ${result.message}` : `❌ ${result.message}`);
  }

  console.log('\n--- Summary ---');
  const passed = results.filter(r => r.success).length;
  const total = results.length;
  console.log(`${passed}/${total} services verified`);

  if (passed < total) {
    console.log('\nFailed services:');
    results
      .filter(r => !r.success)
      .forEach(r => {
        console.log(`  - ${r.name}: ${r.message}`);
      });
    process.exit(1);
  }
}

main().catch(console.error);
