#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Interactive investigation tool for new chat services.
 * Opens a visible browser with manual login, then captures DOM structure.
 */

import { chromium } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import { execSync } from 'child_process';
import * as readline from 'readline';

const services = [
  { name: 'DeepSeek', url: 'https://chat.deepseek.com' },
  { name: 'Kimi', url: 'https://kimi.moonshot.cn' },
  { name: 'ChatZAI', url: 'https://chat.z.ai' },
];

async function promptUser(question: string): Promise<string> {
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stdout,
  });

  return new Promise(resolve => {
    rl.question(question, answer => {
      rl.close();
      resolve(answer);
    });
  });
}

async function investigateService(serviceName: string, serviceUrl: string) {
  console.log(`\n${'='.repeat(60)}`);
  console.log(`Investigating: ${serviceName}`);
  console.log(`URL: ${serviceUrl}`);
  console.log('='.repeat(60));

  const chromiumPath = execSync('which chromium', { encoding: 'utf-8' }).trim();
  const tempProfile = `/tmp/investigation-${serviceName.toLowerCase()}`;

  // Clean up old temp profile if exists
  if (fs.existsSync(tempProfile)) {
    fs.rmSync(tempProfile, { recursive: true, force: true });
  }

  console.log('\nLaunching browser with temporary profile...');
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
    viewport: { width: 1400, height: 900 },
  });

  const page = await browser.newPage();

  console.log(`Navigating to ${serviceUrl}...`);
  await page.goto(serviceUrl, { waitUntil: 'domcontentloaded', timeout: 30000 });
  await page.waitForTimeout(2000);

  console.log('\n' + '='.repeat(60));
  console.log('MANUAL STEP: Please log in to the service');
  console.log('Press ENTER when you are logged in and see your chat history');
  console.log('='.repeat(60));
  await promptUser('Press ENTER to continue...');

  console.log('\nInvestigating DOM structure...');

  // Save HTML snapshot
  const outputDir = './chat-exports/investigations';
  if (!fs.existsSync(outputDir)) {
    fs.mkdirSync(outputDir, { recursive: true });
  }

  const html = await page.content();
  const htmlFile = path.join(outputDir, `${serviceName.toLowerCase()}-snapshot.html`);
  fs.writeFileSync(htmlFile, html);
  console.log(`✓ HTML snapshot saved: ${htmlFile}`);

  // Take screenshot
  const screenshotFile = path.join(outputDir, `${serviceName.toLowerCase()}-screenshot.png`);
  await page.screenshot({ path: screenshotFile, fullPage: false });
  console.log(`✓ Screenshot saved: ${screenshotFile}`);

  // Analyze structure
  console.log('\nAnalyzing DOM structure...');

  const analysis = await page.evaluate(`
    (() => {
      const results = {
        chatLinks: [],
        navElements: [],
        messageContainers: [],
        buttons: [],
      };

      // Find potential chat links
      const links = document.querySelectorAll('a');
      links.forEach((link) => {
        const href = link.getAttribute('href');
        const text = link.textContent?.trim().substring(0, 50);
        if (href && (href.includes('/chat') || href.includes('/c/'))) {
          results.chatLinks.push({ href, text, classes: link.className });
        }
      });

      // Find navigation elements
      const navs = document.querySelectorAll('nav, aside, [role="navigation"], [class*="sidebar"]');
      navs.forEach((nav, i) => {
        results.navElements.push({
          index: i,
          tagName: nav.tagName,
          classes: nav.className,
          hasLinks: nav.querySelectorAll('a').length,
        });
      });

      // Find message-like containers
      const messageDivs = document.querySelectorAll(
        'div[class*="message"], div[data-role], article, [role="article"]',
      );
      results.messageContainers.push({
        count: messageDivs.length,
        samples: Array.from(messageDivs)
          .slice(0, 5)
          .map((div) => ({
            tagName: div.tagName,
            classes: div.className,
            dataAttrs: Array.from(div.attributes)
              .filter((attr) => attr.name.startsWith('data-'))
              .map((attr) => attr.name + '="' + attr.value + '"'),
          })),
      });

      // Find buttons that might indicate user/assistant messages
      const buttons = document.querySelectorAll('button');
      const buttonTexts = new Set();
      buttons.forEach((btn) => {
        const ariaLabel = btn.getAttribute('aria-label');
        const text = btn.textContent?.trim();
        if (ariaLabel) buttonTexts.add('aria-label="' + ariaLabel + '"');
        if (text && text.length < 30 && text.length > 0) buttonTexts.add('text="' + text + '"');
      });
      results.buttons = Array.from(buttonTexts).slice(0, 20);

      return results;
    })()
  `);

  // Save analysis
  const analysisFile = path.join(outputDir, `${serviceName.toLowerCase()}-analysis.json`);
  fs.writeFileSync(analysisFile, JSON.stringify(analysis, null, 2));
  console.log(`✓ Analysis saved: ${analysisFile}`);

  console.log('\nQuick Analysis:');
  console.log(`  Chat links found: ${analysis.chatLinks.length}`);
  if (analysis.chatLinks.length > 0) {
    console.log('  Sample chat links:');
    analysis.chatLinks.slice(0, 3).forEach((link: any) => {
      console.log(`    - ${link.href} | ${link.text}`);
    });
  }
  console.log(`  Navigation elements: ${analysis.navElements.length}`);
  console.log(`  Message containers: ${analysis.messageContainers.count}`);
  console.log(`  Unique button labels: ${analysis.buttons.length}`);

  console.log('\nPress ENTER to close browser and continue...');
  await promptUser('');

  await browser.close();

  // Clean up temp profile
  if (fs.existsSync(tempProfile)) {
    fs.rmSync(tempProfile, { recursive: true, force: true });
  }
}

async function main() {
  console.log('Service Investigation Tool');
  console.log('This tool helps discover DOM selectors for new chat services\n');

  for (const service of services) {
    const answer = await promptUser(`\nInvestigate ${service.name}? (y/n/q): `);
    if (answer.toLowerCase() === 'q') {
      console.log('Quitting...');
      break;
    }
    if (answer.toLowerCase() !== 'y') {
      console.log(`Skipping ${service.name}`);
      continue;
    }

    await investigateService(service.name, service.url);
  }

  console.log('\n' + '='.repeat(60));
  console.log('Investigation complete!');
  console.log('Check ./chat-exports/investigations/ for captured data');
  console.log('='.repeat(60));
}

main().catch(console.error);
