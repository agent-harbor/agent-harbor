#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test Script for Deep Research Document Extraction
 *
 * This script tests the extraction of deep research documents from ChatGPT.
 * It navigates to a chat with a research document and extracts it.
 *
 * Usage:
 *   npx ts-node scripts/test-deep-research.ts [--profile <name>] <chat-url>
 *
 * Options:
 *   --profile <name>   Use specific browser profile (default: from AGENT_BROWSER_PROFILE or "default")
 *
 * Examples:
 *   npx ts-node scripts/test-deep-research.ts https://chatgpt.com/c/6980d6f1-6254-832a-a076-820b442389a4
 *   npx ts-node scripts/test-deep-research.ts --profile zahary https://chatgpt.com/c/abc123
 */

import { chromium } from 'playwright';
import * as path from 'path';
import * as fs from 'fs';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ResearchExtractor } from './research-extractor.js';
import {
  getProfilePath,
  parseProfileFromArgs,
  removeProfileFromArgs,
} from './agent-browser-profiles.js';

const DEFAULT_CHAT_URL = 'https://chatgpt.com/c/6980d6f1-6254-832a-a076-820b442389a4';

async function main() {
  // Parse profile from args
  const profileName = parseProfileFromArgs();
  const remainingArgs = removeProfileFromArgs(process.argv.slice(2));
  const chatUrl = remainingArgs[0] || DEFAULT_CHAT_URL;

  console.log('='.repeat(80));
  console.log('Deep Research Document Extraction Test');
  console.log('='.repeat(80));
  console.log(`\nChat URL: ${chatUrl}\n`);

  // Extract chat ID from URL
  const chatIdMatch = chatUrl.match(/\/c\/([a-zA-Z0-9-]+)/);
  if (!chatIdMatch) {
    console.error('Error: Invalid chat URL format');
    process.exit(1);
  }
  const chatId = chatIdMatch[1];

  console.log(`Chat ID: ${chatId}\n`);

  // Get chromium path from environment (set by Nix flake)
  const chromiumPath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (!chromiumPath) {
    console.error('Error: PLAYWRIGHT_CHROMIUM_EXECUTABLE not set');
    console.error('Make sure you are running in the Nix dev shell');
    process.exit(1);
  }

  // Use Agent Browser Profiles convention (shares auth with Playwright MCP and other scripts)
  const profilePath = getProfilePath(profileName);

  console.log(`Using profile: ${profileName}`);
  console.log(`Profile path: ${profilePath}\n`);

  if (!fs.existsSync(profilePath)) {
    console.warn(`⚠️  Profile directory does not exist yet: ${profilePath}`);
    console.warn(`   Creating directory...`);
    fs.mkdirSync(profilePath, { recursive: true });
  }

  // Launch browser
  console.log('Launching browser...');
  const context = await chromium.launchPersistentContext(profilePath, {
    headless: false, // Visible for debugging
    executablePath: chromiumPath,
    args: ['--disable-blink-features=AutomationControlled'],
  });

  const page = context.pages()[0] || (await context.newPage());

  try {
    // Navigate to chat
    console.log('Navigating to chat...');
    await page.goto(chatUrl, { waitUntil: 'networkidle', timeout: 60000 });
    await page.waitForTimeout(3000);

    // Create adapter
    const adapter = new ChatGPTAdapter();

    // Find message elements
    console.log('\nSearching for message elements...');
    const messageElements = await page.locator('[data-message-author-role="assistant"]').all();
    console.log(`Found ${messageElements.length} assistant message(s)`);

    // Try to extract research documents from each message
    let researchCount = 0;
    const baseDir = path.join(process.cwd(), 'test-exports');

    for (let i = 0; i < messageElements.length; i++) {
      const messageElement = messageElements[i];
      const textContent = (await messageElement.textContent()) || '';
      const textLength = textContent.length;

      console.log(`\nMessage ${i + 1}: ${textLength} characters`);

      // Check if this might be a research document
      if (textLength < 5000) {
        console.log('  → Too short to be research document, skipping');
        continue;
      }

      console.log('  → Checking for research document...');

      // Try to extract research document
      const research = await adapter.extractResearchDocument(page, messageElement, chatId);

      if (research) {
        researchCount++;
        console.log(`  ✓ Extracted research document: "${research.title}"`);
        console.log(`    - Sections: ${research.sections?.length || 0}`);
        console.log(`    - Sources: ${research.sources?.length || 0}`);
        console.log(`    - Word count: ${research.wordCount || 0}`);
        console.log(`    - Format: ${research.format || 'markdown'}`);

        // Save the research document
        console.log('  → Saving research document...');
        const index = await ResearchExtractor.getNextIndex(chatId, 'chatgpt', baseDir);
        const filepath = await ResearchExtractor.saveResearchDocument(
          research,
          chatId,
          'chatgpt',
          baseDir,
          index,
        );

        console.log(`  ✓ Saved to: ${filepath}`);

        // Create reference
        const reference = ResearchExtractor.toReference(research, chatId, 'chatgpt', index);
        console.log(`  ✓ Reference created: ${JSON.stringify(reference, null, 2)}`);
      } else {
        console.log('  → Not a research document');
      }
    }

    console.log('\n' + '='.repeat(80));
    console.log(`Test Complete`);
    console.log('='.repeat(80));
    console.log(`\nExtracted ${researchCount} research document(s)`);

    if (researchCount > 0) {
      console.log(`\nResearch documents saved to: ${baseDir}/chatgpt/cur/research/${chatId}/`);
    }

    console.log('\nPress Enter to close the browser...');
    await new Promise<void>(resolve => {
      process.stdin.once('data', () => resolve());
    });
  } catch (error) {
    console.error('\nError during extraction:', error);
    throw error;
  } finally {
    await context.close();
    console.log('\nBrowser closed.');
  }
}

main().catch(error => {
  console.error('Fatal error:', error);
  process.exit(1);
});
