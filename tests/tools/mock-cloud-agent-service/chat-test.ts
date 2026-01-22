/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Standalone Playwright test for the mock chat interface (M0.2).
 *
 * This test verifies the /chat endpoint's ChatInterface-compatible mock:
 * - Input: [data-testid="prompt-textarea"]
 * - Submit: [data-testid="send-button"]
 * - Stop: [data-testid="stop-button"]
 * - Response container: [data-testid="response-container"]
 * - Messages: [data-message-author-role="user"|"assistant"]
 *
 * Run this test directly with:
 *   cd electron-app && yarn tsc -p ../tests/tools/mock-cloud-agent-service/tsconfig.json
 *   cd electron-app && node ../tests/tools/mock-cloud-agent-service/dist/chat-test.js
 *
 * Or through Xvfb for headless environments:
 *   just xvfb-run node tests/tools/mock-cloud-agent-service/dist/chat-test.js
 */

import fs from 'fs';
import path from 'path';
import type { Page } from 'playwright';
import { startMockServer } from './server.js';

type PlaywrightModule = typeof import('playwright');

interface PlaywrightResolution {
  moduleId: string;
  browsersPath: string | null | undefined;
  preferred: boolean;
}

const playwrightResolution = resolvePlaywright();
primePlaywrightEnv(playwrightResolution);

async function run() {
  console.log('Starting mock chat interface tests...');

  // Start the mock server
  const srv = await startMockServer(0);
  const base = `http://127.0.0.1:${srv.port}`;
  console.log(`Mock server started at ${base}`);

  // Load Playwright and launch browser
  const { chromium } = await loadPlaywright();
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();

  try {
    // Run all chat tests
    await testChatPageLoads(page, base);
    await testChatSubmitAndEcho(page, base);
    await testStopButtonVisibility(page, base);
    await testStreamingSimulation(page, base);
    await testErrorSimulation(page, base);

    console.log('\n✅ All chat interface tests passed!\n');
  } finally {
    await browser.close();
    await srv.close();
  }
}

/**
 * Test 1: Verify chat page loads without errors.
 */
async function testChatPageLoads(page: Page, base: string) {
  console.log('\nTest 1: Chat page loads correctly...');

  await page.goto(`${base}/chat`, { waitUntil: 'domcontentloaded' });

  // Verify title
  const title = await page.title();
  if (!title.includes('Mock Chat')) {
    throw new Error(`Unexpected page title: "${title}"`);
  }

  // Verify all required elements exist
  const elements = [
    { selector: '[data-testid="prompt-textarea"]', name: 'prompt textarea' },
    { selector: '[data-testid="send-button"]', name: 'send button' },
    { selector: '[data-testid="stop-button"]', name: 'stop button' },
    { selector: '[data-testid="response-container"]', name: 'response container' },
  ];

  for (const { selector, name } of elements) {
    const element = await page.$(selector);
    if (!element) {
      throw new Error(`Missing required element: ${name} (${selector})`);
    }
  }

  console.log('  ✓ Page loads with all required elements');
}

/**
 * Test 2: Submit a prompt and verify the response echoes it.
 */
async function testChatSubmitAndEcho(page: Page, base: string) {
  console.log('\nTest 2: Submit prompt and verify echo response...');

  // Use short delay for faster testing
  await page.goto(`${base}/chat?delay=20`, { waitUntil: 'domcontentloaded' });

  const prompt = `test-echo-${Date.now()}`;

  // Fill and submit
  await page.fill('[data-testid="prompt-textarea"]', prompt);
  await page.click('[data-testid="send-button"]');

  // Wait for user message to appear
  await page.waitForSelector('[data-message-author-role="user"]', { timeout: 2000 });

  // Verify user message content
  const userMessage = await page.$eval('[data-message-author-role="user"]', el => el.textContent);
  if (userMessage?.trim() !== prompt) {
    throw new Error(`User message mismatch: got "${userMessage}" expected "${prompt}"`);
  }
  console.log('  ✓ User message displayed correctly');

  // Wait for assistant message to complete (stop button hidden)
  await page.waitForFunction(
    () => {
      const btn = document.querySelector('[data-testid="stop-button"]');
      return btn && !btn.classList.contains('visible');
    },
    { timeout: 10000 },
  );

  // Verify assistant message contains echo
  const assistantMessage = await page.$eval(
    '[data-message-author-role="assistant"]',
    el => el.textContent,
  );
  const expectedResponse = `Echo: ${prompt}`;
  if (assistantMessage?.trim() !== expectedResponse) {
    throw new Error(
      `Assistant message mismatch: got "${assistantMessage}" expected "${expectedResponse}"`,
    );
  }
  console.log('  ✓ Assistant response echoes the prompt correctly');
}

/**
 * Test 3: Verify stop button appears during streaming and disappears after.
 */
async function testStopButtonVisibility(page: Page, base: string) {
  console.log('\nTest 3: Stop button visibility during streaming...');

  // Use longer delay to observe streaming state
  await page.goto(`${base}/chat?delay=100`, { waitUntil: 'domcontentloaded' });

  // Verify stop button is initially hidden
  const initiallyHidden = await page.$eval('[data-testid="stop-button"]', el => {
    return !el.classList.contains('visible');
  });
  if (!initiallyHidden) {
    throw new Error('Stop button should be hidden initially');
  }
  console.log('  ✓ Stop button hidden initially');

  // Submit prompt
  await page.fill('[data-testid="prompt-textarea"]', 'test streaming');
  await page.click('[data-testid="send-button"]');

  // Wait for stop button to become visible
  await page.waitForSelector('[data-testid="stop-button"].visible', { timeout: 2000 });
  console.log('  ✓ Stop button visible during streaming');

  // Wait for streaming to complete
  await page.waitForFunction(
    () => {
      const btn = document.querySelector('[data-testid="stop-button"]');
      return btn && !btn.classList.contains('visible');
    },
    { timeout: 15000 },
  );
  console.log('  ✓ Stop button hidden after streaming completes');
}

/**
 * Test 4: Verify streaming produces incremental DOM updates.
 */
async function testStreamingSimulation(page: Page, base: string) {
  console.log('\nTest 4: Streaming produces incremental updates...');

  // Use moderate delay to observe incremental updates
  await page.goto(`${base}/chat?delay=50`, { waitUntil: 'domcontentloaded' });

  // Submit a multi-word prompt
  const prompt = 'hello world from test';
  await page.fill('[data-testid="prompt-textarea"]', prompt);
  await page.click('[data-testid="send-button"]');

  // Wait for assistant message to appear
  await page.waitForSelector('[data-message-author-role="assistant"]', { timeout: 2000 });

  // Collect text content snapshots during streaming
  const snapshots: string[] = [];
  const startTime = Date.now();
  const maxTime = 5000; // 5 second max observation time

  while (Date.now() - startTime < maxTime) {
    const text = await page.$eval(
      '[data-message-author-role="assistant"]',
      el => el.textContent || '',
    );
    if (snapshots.length === 0 || snapshots[snapshots.length - 1] !== text) {
      snapshots.push(text);
    }

    // Check if streaming is complete
    const isComplete = await page.$eval('[data-testid="stop-button"]', el => {
      return !el.classList.contains('visible');
    });
    if (isComplete) {
      break;
    }

    await new Promise(resolve => setTimeout(resolve, 30));
  }

  // Verify we captured multiple incremental states
  if (snapshots.length < 3) {
    throw new Error(
      `Expected multiple incremental updates, got ${snapshots.length}: ${JSON.stringify(snapshots)}`,
    );
  }
  console.log(`  ✓ Captured ${snapshots.length} incremental text updates`);

  // Verify final text
  const finalText = snapshots[snapshots.length - 1];
  if (!finalText.includes('Echo:') || !finalText.includes(prompt)) {
    throw new Error(`Final text should contain echo of prompt: "${finalText}"`);
  }
  console.log('  ✓ Final text contains echoed prompt');
}

/**
 * Test 5: Verify error simulation with ?fail=true parameter.
 */
async function testErrorSimulation(page: Page, base: string) {
  console.log('\nTest 5: Error simulation with fail parameter...');

  await page.goto(`${base}/chat?fail=true&delay=20`, { waitUntil: 'domcontentloaded' });

  // Submit prompt
  await page.fill('[data-testid="prompt-textarea"]', 'test error');
  await page.click('[data-testid="send-button"]');

  // Wait for assistant message
  await page.waitForSelector('[data-message-author-role="assistant"]', { timeout: 2000 });

  // Wait for streaming to complete
  await page.waitForFunction(
    () => {
      const btn = document.querySelector('[data-testid="stop-button"]');
      return btn && !btn.classList.contains('visible');
    },
    { timeout: 5000 },
  );

  // Verify error message
  const assistantMessage = await page.$eval(
    '[data-message-author-role="assistant"]',
    el => el.textContent,
  );
  if (!assistantMessage?.includes('Error:') || !assistantMessage?.includes('Simulated failure')) {
    throw new Error(`Expected error message, got: "${assistantMessage}"`);
  }

  // Verify error styling (message should have error class)
  const hasErrorClass = await page.$eval('[data-message-author-role="assistant"]', el => {
    return el.classList.contains('error');
  });
  if (!hasErrorClass) {
    throw new Error('Error message should have error class');
  }
  console.log('  ✓ Error simulation works correctly');
}

// ============================================================================
// Playwright Resolution Utilities (adapted from playwright-mock.ts)
// ============================================================================

async function loadPlaywright(): Promise<PlaywrightModule> {
  try {
    const mod = await import(playwrightResolution.moduleId);
    return ((mod as any).default ?? mod) as PlaywrightModule;
  } catch (err) {
    throw new Error(
      "Playwright is required for chat tests. Install workspace deps via `yarn install` so electron-app's node_modules contains playwright.",
      { cause: err as Error },
    );
  }
}

function resolvePlaywright(): PlaywrightResolution {
  const repoRoot =
    process.env.AGENT_HARBOR_REPO_ROOT || path.resolve(__dirname, '..', '..', '..', '..');
  const electronRoot = process.env.ELECTRON_APP_ROOT || path.join(repoRoot, 'electron-app');

  const candidates: Array<{ moduleId: string; preferred: boolean }> = [];
  const envModule = process.env.PLAYWRIGHT_BUNDLED_MODULE;
  if (envModule) candidates.push({ moduleId: envModule, preferred: true });

  candidates.push({
    moduleId: path.join(electronRoot, 'node_modules', 'playwright'),
    preferred: true,
  });
  findUnpluggedPlaywright(electronRoot).forEach(moduleId =>
    candidates.push({ moduleId, preferred: true }),
  );

  candidates.push({ moduleId: path.join(repoRoot, 'node_modules', 'playwright'), preferred: true });
  findUnpluggedPlaywright(repoRoot).forEach(moduleId =>
    candidates.push({ moduleId, preferred: true }),
  );

  for (const candidate of candidates) {
    if (fs.existsSync(path.join(candidate.moduleId, 'package.json'))) {
      return {
        moduleId: path.join(candidate.moduleId, 'index.js'),
        browsersPath: resolveBrowsersPath(candidate.moduleId),
        preferred: candidate.preferred,
      };
    }
  }

  return {
    moduleId: 'playwright',
    browsersPath: null,
    preferred: false,
  };
}

function resolveBrowsersPath(playwrightRoot: string): string | null {
  const hints = [
    process.env.PLAYWRIGHT_BUNDLED_BROWSERS,
    path.join(playwrightRoot, '.local-browsers'),
    path.join(playwrightRoot, 'browsers'),
  ];
  for (const candidate of hints) {
    if (candidate && fs.existsSync(candidate)) return candidate;
  }
  return null;
}

function findUnpluggedPlaywright(root: string): string[] {
  const unplugged = path.join(root, '.yarn', 'unplugged');
  if (!fs.existsSync(unplugged)) return [];
  return fs
    .readdirSync(unplugged)
    .filter(entry => entry.startsWith('playwright'))
    .map(entry => path.join(unplugged, entry, 'node_modules', 'playwright'));
}

function primePlaywrightEnv(resolution: PlaywrightResolution): void {
  if (resolution.browsersPath) {
    process.env.PLAYWRIGHT_BROWSERS_PATH = resolution.browsersPath;
  }
  process.env.PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD ??= '1';
}

// Run the tests
run().catch(err => {
  console.error('\n❌ Test failed:', err);
  process.exit(1);
});
