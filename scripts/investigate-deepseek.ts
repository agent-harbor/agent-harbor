#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { chromium } from 'playwright';
import * as fs from 'fs';
import { execSync } from 'child_process';

async function investigate() {
  console.log('Launching browser with temporary profile...');

  const chromiumPath = execSync('which chromium', { encoding: 'utf-8' }).trim();
  const tempProfile = '/tmp/deepseek-investigation-profile';

  // Clean up old temp profile if exists
  if (fs.existsSync(tempProfile)) {
    fs.rmSync(tempProfile, { recursive: true, force: true });
  }

  const browser = await chromium.launchPersistentContext(tempProfile, {
    headless: false,
    executablePath: chromiumPath,
    args: [
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ],
    ignoreDefaultArgs: ['--enable-automation'],
    viewport: { width: 1280, height: 720 },
  });

  const page = await browser.newPage();

  console.log('Navigating to DeepSeek...');
  await page.goto('https://chat.deepseek.com', { waitUntil: 'domcontentloaded', timeout: 30000 });
  await page.waitForTimeout(3000);

  console.log('\n==============================================');
  console.log('MANUAL STEP: Please log in to DeepSeek in the browser window');
  console.log('Press ENTER when you are logged in and see your chat history');
  console.log('==============================================\n');

  // Wait for user input
  await new Promise<void>(resolve => {
    process.stdin.once('data', () => resolve());
  });

  console.log('Continuing investigation...');

  console.log('Saving HTML snapshot...');
  const html = await page.content();
  fs.writeFileSync('/tmp/deepseek-snapshot.html', html);

  console.log('Looking for chat links...');
  const links = await page.locator('a').all();
  for (const link of links) {
    const href = await link.getAttribute('href');
    const text = await link.textContent();
    if (href && (href.includes('/chat') || href.includes('/c/'))) {
      console.log('  Chat link:', href, '|', text?.trim().substring(0, 50));
    }
  }

  console.log('\nLooking for sidebar/nav elements...');
  const navs = await page.locator('nav, aside, [role="navigation"]').all();
  console.log(`  Found ${navs.length} navigation elements`);

  console.log('\nLooking for message-like containers...');
  const messageDivs = await page
    .locator('div[class*="message"], div[data-role], div[class*="chat"]')
    .all();
  console.log(`  Found ${messageDivs.length} message-like containers`);

  await browser.close();
  console.log('\nDone. HTML saved to /tmp/deepseek-snapshot.html');
}

investigate().catch(console.error);
