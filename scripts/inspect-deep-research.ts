#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Inspect Deep Research Document Structure
 *
 * This script connects to ChatGPT and inspects the DOM structure of a completed
 * deep research document to understand how to extract:
 * - The research document content
 * - Export buttons (PDF, DOCX)
 * - Sources and citations
 * - Document metadata
 */

import { chromium } from 'playwright';
import * as path from 'path';
import * as fs from 'fs';

const RESEARCH_CHAT_URL = 'https://chatgpt.com/c/6980d6f1-6254-832a-a076-820b442389a4';

async function main() {
  console.log('Inspecting deep research document...');

  // Use a different user data directory to avoid conflicts
  const userDataDir = path.join(process.env.HOME!, '.playwright-inspect-temp');

  // Clean up previous session if exists
  if (fs.existsSync(userDataDir)) {
    fs.rmSync(userDataDir, { recursive: true, force: true });
  }

  const browser = await chromium.launchPersistentContext(userDataDir, {
    headless: false,
    viewport: { width: 1280, height: 1024 },
  });

  const page = browser.pages()[0] || (await browser.newPage());

  console.log(`\nNavigating to: ${RESEARCH_CHAT_URL}`);
  await page.goto(RESEARCH_CHAT_URL);

  console.log('\nWaiting for page to load...');
  await page.waitForLoadState('networkidle');

  console.log('\n=== Searching for Research Document ===\n');

  // Look for research-specific elements
  const researchIndicators = [
    'article[data-testid*="research"]',
    'div[data-research]',
    '[class*="research"]',
    'button:has-text("Export")',
    'button:has-text("PDF")',
    'button:has-text("DOCX")',
    'button:has-text("Download")',
  ];

  for (const selector of researchIndicators) {
    const elements = await page.locator(selector).all();
    if (elements.length > 0) {
      console.log(`Found ${elements.length} element(s) matching: ${selector}`);

      // Get detailed info about the first match
      const first = elements[0];
      const tagName = await first.evaluate(el => el.tagName);
      const classes = await first.getAttribute('class');
      const textContent = await first.textContent();

      console.log(`  Tag: ${tagName}`);
      console.log(`  Classes: ${classes || 'none'}`);
      console.log(`  Text: ${textContent?.substring(0, 100)}...`);
      console.log();
    }
  }

  console.log('\n=== Looking for Article Elements ===\n');

  // Find all article elements (ChatGPT messages)
  const articles = await page.locator('article').all();
  console.log(`Found ${articles.length} article elements`);

  for (let i = 0; i < articles.length; i++) {
    const article = articles[i];
    const role =
      (await article.getAttribute('data-role')) ||
      (await article.getAttribute('role')) ||
      'unknown';
    const textLength = (await article.textContent())?.length || 0;

    console.log(`\nArticle ${i + 1}:`);
    console.log(`  Role: ${role}`);
    console.log(`  Text length: ${textLength} characters`);

    // Check for long-form content (likely research document)
    if (textLength > 5000) {
      console.log(`  *** This looks like a research document! ***`);

      // Extract structure
      const headings = await article.locator('h1, h2, h3, h4, h5, h6').all();
      console.log(`  Headings found: ${headings.length}`);

      for (const heading of headings.slice(0, 5)) {
        const text = await heading.textContent();
        const tag = await heading.evaluate(el => el.tagName);
        console.log(`    ${tag}: ${text}`);
      }

      // Look for sources/citations
      const links = await article.locator('a[href^="http"]').all();
      console.log(`  External links: ${links.length}`);

      if (links.length > 0) {
        console.log('  Sample sources:');
        for (const link of links.slice(0, 5)) {
          const href = await link.getAttribute('href');
          const text = await link.textContent();
          console.log(`    - ${text}: ${href}`);
        }
      }
    }

    // Look for export buttons within this article
    const exportButtons = await article
      .locator(
        'button:has-text("Export"), button:has-text("PDF"), button:has-text("DOCX"), button:has-text("Download")',
      )
      .all();
    if (exportButtons.length > 0) {
      console.log(`  *** Found ${exportButtons.length} export button(s) ***`);
      for (const btn of exportButtons) {
        const text = await btn.textContent();
        const classes = await btn.getAttribute('class');
        console.log(`    Button: "${text}"`);
        console.log(`    Classes: ${classes}`);
      }
    }
  }

  console.log('\n=== Extracting Full Page Structure ===\n');

  // Save a snapshot of the DOM for later analysis
  const mainContent = await page.locator('main').innerHTML();
  const outputPath = '/tmp/research-document-dom.html';
  fs.writeFileSync(outputPath, mainContent);
  console.log(`Saved DOM snapshot to: ${outputPath}`);

  console.log('\n=== Taking Screenshot ===\n');
  const screenshotPath = '/tmp/research-document-screenshot.png';
  await page.screenshot({ path: screenshotPath, fullPage: true });
  console.log(`Saved screenshot to: ${screenshotPath}`);

  console.log('\nInspection complete! Press Enter to close the browser...');

  // Keep browser open for manual inspection
  await new Promise<void>(resolve => {
    process.stdin.once('data', () => resolve());
  });

  await browser.close();

  // Clean up temp directory
  fs.rmSync(userDataDir, { recursive: true, force: true });
}

main().catch(console.error);
