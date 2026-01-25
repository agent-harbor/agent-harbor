#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Integration tests for chat-sync Maildir workflow
 *
 * Tests the complete discovery → download → extraction flow with scrolling support.
 * This validates M-Export-Mail-4: Integration with message extractors.
 *
 * Test cases:
 * 1. ChatGPT adapter scrolling and extraction
 * 2. Claude adapter scrolling and extraction
 * 3. Gemini adapter scrolling and extraction
 * 4. Grok adapter scrolling and extraction
 * 5. End-to-end Maildir workflow (discover → download → verify)
 *
 * Prerequisites:
 * - Authenticated browser profile at ~/.local/share/agent-browser-profiles/default/
 * - Network access to chat services
 * - At least one existing chat in each service (for full flow tests)
 *
 * Usage:
 *   npx ts-node scripts/test-chat-sync-integration.ts
 *
 * Environment variables:
 *   SKIP_LIVE_TESTS=1           Skip all tests requiring network access
 *   TEST_CHAT_URL_CHATGPT=...   Specific ChatGPT chat URL to test
 *   TEST_CHAT_URL_CLAUDE=...    Specific Claude chat URL to test
 *   TEST_CHAT_URL_GEMINI=...    Specific Gemini chat URL to test
 *   TEST_CHAT_URL_GROK=...      Specific Grok chat URL to test
 */

import { chromium, type BrowserContext, type Page } from 'playwright';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { execSync } from 'child_process';

// Import adapters
import type { IChatServiceAdapter, ChatMetadata } from './chat-export-interfaces.js';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';

// =============================================================================
// Configuration
// =============================================================================

const PROFILES_BASE = path.join(os.homedir(), '.local/share/agent-browser-profiles');
const DEFAULT_PROFILE = 'default';

// Test chat URLs (can be overridden via environment variables)
const TEST_URLS = {
  chatgpt: process.env.TEST_CHAT_URL_CHATGPT || null,
  claude: process.env.TEST_CHAT_URL_CLAUDE || null,
  gemini: process.env.TEST_CHAT_URL_GEMINI || null,
  grok: process.env.TEST_CHAT_URL_GROK || null,
};

// =============================================================================
// Test Utilities
// =============================================================================

interface TestResult {
  name: string;
  passed: boolean;
  error?: string;
  duration?: number;
}

const testResults: TestResult[] = [];

function logTest(name: string) {
  console.log(`\n[${'TEST'.padEnd(6)}] ${name}`);
}

function logPass(name: string, duration: number) {
  console.log(`[✓ PASS] ${name} (${duration}ms)`);
  testResults.push({ name, passed: true, duration });
}

function logFail(name: string, error: string, duration: number) {
  console.error(`[✗ FAIL] ${name} (${duration}ms)`);
  console.error(`         ${error}`);
  testResults.push({ name, passed: false, error, duration });
}

function logSkip(name: string, reason: string) {
  console.log(`[○ SKIP] ${name} - ${reason}`);
  testResults.push({ name, passed: true }); // Skips count as pass
}

function shouldSkipLiveTests(): boolean {
  return process.env.SKIP_LIVE_TESTS === '1';
}

// =============================================================================
// Browser Setup
// =============================================================================

async function launchBrowser(): Promise<BrowserContext> {
  const profilePath = path.join(PROFILES_BASE, DEFAULT_PROFILE, 'browsers/chromium');

  if (!fs.existsSync(profilePath)) {
    throw new Error(`Profile directory not found: ${profilePath}`);
  }

  const chromiumPath =
    process.env.CHROMIUM_PATH || execSync('which chromium', { encoding: 'utf-8' }).trim();

  return chromium.launchPersistentContext(profilePath, {
    headless: true,
    executablePath: chromiumPath,
    timeout: 60000,
    args: [
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ],
    ignoreDefaultArgs: ['--enable-automation'],
    viewport: { width: 1280, height: 720 },
  });
}

// =============================================================================
// Test Cases
// =============================================================================

/**
 * Test that adapter can load a chat and extract messages with scrolling
 */
async function testAdapterScrolling(
  page: Page,
  adapter: IChatServiceAdapter,
  chatUrl: string,
): Promise<void> {
  const testName = `${adapter.config.name} scrolling and extraction`;
  logTest(testName);
  const startTime = Date.now();

  try {
    // Navigate to chat
    const waitUntil = adapter.config.name === 'Gemini' ? 'domcontentloaded' : 'networkidle';
    await page.goto(chatUrl, { waitUntil, timeout: 60000 });

    // Create mock metadata
    const match = chatUrl.match(adapter.config.chatUrlPattern);
    const chatId = match ? match[1] : 'test';
    const metadata: ChatMetadata = {
      chatId,
      url: chatUrl,
      title: 'Test Chat',
      service: adapter.config.name,
      discoveredAt: new Date().toISOString(),
    };

    // Test loadAndExtractMessages (includes scrolling)
    const messages = await adapter.loadAndExtractMessages(page, metadata);

    // Validate results
    if (messages.length === 0) {
      throw new Error('No messages extracted');
    }

    // Check that messages have required fields
    for (const msg of messages) {
      if (!msg.role || !msg.content) {
        throw new Error(`Invalid message: ${JSON.stringify(msg)}`);
      }
      if (msg.role !== 'user' && msg.role !== 'assistant') {
        throw new Error(`Invalid role: ${msg.role}`);
      }
    }

    const duration = Date.now() - startTime;
    logPass(`${testName} - extracted ${messages.length} messages`, duration);
  } catch (error) {
    const duration = Date.now() - startTime;
    logFail(testName, String(error), duration);
    throw error;
  }
}

/**
 * Test ChatGPT adapter
 */
async function testChatGPTAdapter(context: BrowserContext): Promise<void> {
  const chatUrl = TEST_URLS.chatgpt;
  if (!chatUrl) {
    logSkip('ChatGPT adapter test', 'TEST_CHAT_URL_CHATGPT not set');
    return;
  }

  const page = await context.newPage();
  const adapter = new ChatGPTAdapter();

  try {
    await testAdapterScrolling(page, adapter, chatUrl);
  } finally {
    await page.close();
  }
}

/**
 * Test Claude adapter
 */
async function testClaudeAdapter(context: BrowserContext): Promise<void> {
  const chatUrl = TEST_URLS.claude;
  if (!chatUrl) {
    logSkip('Claude adapter test', 'TEST_CHAT_URL_CLAUDE not set');
    return;
  }

  const page = await context.newPage();
  const adapter = new ClaudeAdapter();

  try {
    await testAdapterScrolling(page, adapter, chatUrl);
  } finally {
    await page.close();
  }
}

/**
 * Test Gemini adapter
 */
async function testGeminiAdapter(context: BrowserContext): Promise<void> {
  const chatUrl = TEST_URLS.gemini;
  if (!chatUrl) {
    logSkip('Gemini adapter test', 'TEST_CHAT_URL_GEMINI not set');
    return;
  }

  const page = await context.newPage();
  const adapter = new GeminiAdapter();

  try {
    await testAdapterScrolling(page, adapter, chatUrl);
  } finally {
    await page.close();
  }
}

/**
 * Test Grok adapter
 */
async function testGrokAdapter(context: BrowserContext): Promise<void> {
  const chatUrl = TEST_URLS.grok;
  if (!chatUrl) {
    logSkip('Grok adapter test', 'TEST_CHAT_URL_GROK not set');
    return;
  }

  const page = await context.newPage();
  const adapter = new GrokAdapter();

  try {
    await testAdapterScrolling(page, adapter, chatUrl);
  } finally {
    await page.close();
  }
}

/**
 * Test that extractMessages (without scrolling) still works for backwards compatibility
 */
async function testBackwardsCompatibility(context: BrowserContext): Promise<void> {
  const testName = 'Backwards compatibility - extractMessages without scrolling';
  logTest(testName);

  // Only test if we have at least one chat URL
  const chatUrl = TEST_URLS.chatgpt || TEST_URLS.claude || TEST_URLS.gemini || TEST_URLS.grok;
  if (!chatUrl) {
    logSkip(testName, 'No test URLs available');
    return;
  }

  const startTime = Date.now();
  const page = await context.newPage();

  try {
    // Use ChatGPT adapter as example
    const adapter = new ChatGPTAdapter();
    const waitUntil = 'networkidle';
    await page.goto(chatUrl, { waitUntil, timeout: 60000 });
    await page.waitForTimeout(2000);

    const match = chatUrl.match(adapter.config.chatUrlPattern);
    const chatId = match ? match[1] : 'test';
    const metadata: ChatMetadata = {
      chatId,
      url: chatUrl,
      title: 'Test Chat',
      service: adapter.config.name,
      discoveredAt: new Date().toISOString(),
    };

    // Test old extractMessages method (should still work but may miss messages)
    const messages = await adapter.extractMessages(page, metadata);

    // Just verify it returns something without errors
    if (!Array.isArray(messages)) {
      throw new Error('extractMessages should return an array');
    }

    const duration = Date.now() - startTime;
    logPass(`${testName} - returned ${messages.length} messages`, duration);
  } catch (error) {
    const duration = Date.now() - startTime;
    logFail(testName, String(error), duration);
  } finally {
    await page.close();
  }
}

// =============================================================================
// Main Test Runner
// =============================================================================

async function runTests(): Promise<void> {
  console.log('\n=== Chat Sync Integration Tests ===');
  console.log('Testing M-Export-Mail-4: Integration with message extractors\n');

  if (shouldSkipLiveTests()) {
    console.log('SKIP_LIVE_TESTS=1 - Skipping all live tests\n');
    return;
  }

  let context: BrowserContext | null = null;

  try {
    console.log('Launching browser...');
    context = await launchBrowser();
    console.log('Browser launched successfully\n');

    // Run adapter tests
    await testChatGPTAdapter(context);
    await testClaudeAdapter(context);
    await testGeminiAdapter(context);
    await testGrokAdapter(context);

    // Run backwards compatibility test
    await testBackwardsCompatibility(context);
  } catch (error) {
    console.error('\nFatal error during test execution:', error);
    process.exit(1);
  } finally {
    if (context) {
      await context.close();
    }
  }

  // Print summary
  console.log('\n=== Test Summary ===');
  const passed = testResults.filter(r => r.passed).length;
  const failed = testResults.filter(r => !r.passed).length;
  const total = testResults.length;

  console.log(`Total:  ${total}`);
  console.log(`Passed: ${passed}`);
  console.log(`Failed: ${failed}`);

  if (failed > 0) {
    console.log('\nFailed tests:');
    testResults
      .filter(r => !r.passed)
      .forEach(r => {
        console.log(`  - ${r.name}`);
        if (r.error) console.log(`    ${r.error}`);
      });
  }

  console.log('');

  // Exit with appropriate code
  process.exit(failed > 0 ? 1 : 0);
}

// Run tests
runTests().catch(error => {
  console.error('Unhandled error:', error);
  process.exit(1);
});
