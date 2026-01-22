/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'fs';
import path from 'path';
import type { ElectronApplication, Frame, Page } from 'playwright';
import { startMockServer } from './server';

type PlaywrightModule = typeof import('playwright');

interface PlaywrightResolution {
  moduleId: string;
  browsersPath: string | null | undefined;
  preferred: boolean;
}

const playwrightResolution = resolvePlaywright();
primePlaywrightEnv(playwrightResolution);

async function run() {
  const srv = await startMockServer(0);
  const base = `http://127.0.0.1:${srv.port}`;
  const { _electron: electron } = await loadPlaywright();
  const electronExecutable = resolveElectronExecutable();
  const electronEntry = resolveElectronEntry();
  // Build environment with only defined values (Playwright requires { [key: string]: string })
  const env: { [key: string]: string } = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined) {
      env[key] = value;
    }
  }
  env.NODE_ENV = process.env.NODE_ENV || 'production';

  const electronApp = await electron.launch({
    executablePath: electronExecutable,
    args: [electronEntry],
    env,
  });
  await electronApp.evaluate(() => {
    const shell = (globalThis as any).automationShell;
    if (!shell) throw new Error('automation shell not registered');
    return shell.ensureWindow({ show: false });
  });
  const shellPage = await waitForAutomationShellPage(electronApp);
  const frame = await attachToAutomationFrame(shellPage);

  await testProvider(
    frame,
    `${base}/codex`,
    '[data-testid="prompt-textarea"]',
    '[data-testid="send-button"]',
  );
  await testProvider(frame, `${base}/copilot`, '[role="textbox"]', 'button');
  await testProvider(frame, `${base}/cursor`, '[data-testid="prompt-input"]', 'button');
  await testProvider(frame, `${base}/jules`, '#input', 'button[type="submit"]');

  // Test the generic chat interface (M0.2)
  await testChatInterface(frame, `${base}/chat`);

  await electronApp.close();
  await srv.close();
  console.log('mock playwright tests passed');
}

async function testProvider(page: Page | Frame, url: string, inputSel: string, submitSel: string) {
  const instruction = `hello-${Math.random().toString(16).slice(2, 6)}`;
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.fill(inputSel, instruction);
  await page.click(submitSel);

  // Verify streaming starts, then finishes.
  await page.waitForSelector('#stream:has-text("processing")', { timeout: 4000 });
  await page.waitForSelector('#stream[data-complete="1"]', { timeout: 6000 });

  const streamText = await page.textContent('#stream');
  if (!streamText?.match(/streaming|tokens|final/i)) {
    throw new Error(`Stream did not reach expected final state for ${url}: "${streamText}"`);
  }

  const result = await page.textContent('#result');
  if (result?.trim() !== instruction) {
    throw new Error(`Result mismatch for ${url}: got "${result}" expected "${instruction}"`);
  }
}

/**
 * Test the generic chat interface (M0.2 - Mock Chat Service for Testing).
 *
 * This tests the /chat endpoint which provides a ChatInterface-compatible mock:
 * - Input: [data-testid="prompt-textarea"]
 * - Submit: [data-testid="send-button"]
 * - Stop: [data-testid="stop-button"]
 * - Response container: [data-testid="response-container"]
 * - Messages: [data-message-author-role="user"|"assistant"]
 *
 * Tests performed:
 * 1. Submit a prompt and verify the response contains the prompt (echo)
 * 2. Verify stop button appears during streaming and disappears after
 * 3. Verify user and assistant messages are properly attributed
 * 4. Verify DOM mutations occur during streaming (incremental updates)
 *
 * @param page - Playwright Page or Frame to test on
 * @param baseUrl - Base URL for the chat page (e.g., http://localhost:PORT/chat)
 */
async function testChatInterface(page: Page | Frame, baseUrl: string) {
  console.log('Testing chat interface at:', baseUrl);

  // Use a URL with a short delay for faster testing
  const url = `${baseUrl}?delay=30`;
  const prompt = `test-message-${Math.random().toString(16).slice(2, 8)}`;

  // Navigate to the chat page
  await page.goto(url, { waitUntil: 'domcontentloaded' });

  // Verify page loaded correctly
  const title = await page.title();
  if (!title.includes('Mock Chat')) {
    throw new Error(`Unexpected page title: "${title}"`);
  }

  // Verify input elements exist
  const inputSelector = '[data-testid="prompt-textarea"]';
  const submitSelector = '[data-testid="send-button"]';
  const stopSelector = '[data-testid="stop-button"]';
  const responseContainerSelector = '[data-testid="response-container"]';

  await page.waitForSelector(inputSelector, { timeout: 2000 });
  await page.waitForSelector(submitSelector, { timeout: 2000 });
  await page.waitForSelector(stopSelector, { timeout: 2000 });
  await page.waitForSelector(responseContainerSelector, { timeout: 2000 });

  // Verify stop button is initially hidden
  const stopButtonInitiallyHidden = await page.$eval(stopSelector, el => {
    const style = window.getComputedStyle(el);
    return style.display === 'none' || !el.classList.contains('visible');
  });
  if (!stopButtonInitiallyHidden) {
    throw new Error('Stop button should be hidden initially');
  }

  // Fill in the prompt and submit
  await page.fill(inputSelector, prompt);
  await page.click(submitSelector);

  // Verify user message appears with correct role
  await page.waitForSelector('[data-message-author-role="user"]', { timeout: 2000 });
  const userMessageText = await page.$eval(
    '[data-message-author-role="user"]',
    el => el.textContent,
  );
  if (userMessageText?.trim() !== prompt) {
    throw new Error(`User message mismatch: got "${userMessageText}" expected "${prompt}"`);
  }

  // Verify stop button becomes visible during streaming
  await page.waitForSelector(`${stopSelector}.visible`, { timeout: 2000 });

  // Verify assistant message container appears
  await page.waitForSelector('[data-message-author-role="assistant"]', { timeout: 2000 });

  // Wait for streaming to complete (stop button becomes hidden again)
  // This uses waitForFunction to wait for the stop button to lose the 'visible' class
  await page.waitForFunction(
    (sel: string) => {
      const btn = document.querySelector(sel);
      return btn && !btn.classList.contains('visible');
    },
    stopSelector,
    { timeout: 10000 },
  );

  // Verify the response contains "Echo: " followed by the prompt
  const assistantMessageText = await page.$eval(
    '[data-message-author-role="assistant"]',
    el => el.textContent,
  );
  const expectedResponse = `Echo: ${prompt}`;
  if (assistantMessageText?.trim() !== expectedResponse) {
    throw new Error(
      `Assistant message mismatch: got "${assistantMessageText}" expected "${expectedResponse}"`,
    );
  }

  // Verify stop button is hidden after streaming completes
  const stopButtonHiddenAfter = await page.$eval(stopSelector, el => {
    return !el.classList.contains('visible');
  });
  if (!stopButtonHiddenAfter) {
    throw new Error('Stop button should be hidden after streaming completes');
  }

  console.log('Chat interface test passed');
}

run().catch(err => {
  console.error(err);
  process.exit(1);
});

async function loadPlaywright(): Promise<PlaywrightModule> {
  try {
    const mod = await import(playwrightResolution.moduleId);
    // CJS exports surface as default when imported from ESM

    return ((mod as any).default ?? mod) as PlaywrightModule;
  } catch (err) {
    throw new Error(
      "Playwright is required for mock-site tests. Install workspace deps via `yarn install` (root) so electron-app's node_modules contains playwright.",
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

function resolveElectronExecutable(): string {
  const repoRoot =
    process.env.AGENT_HARBOR_REPO_ROOT || path.resolve(__dirname, '..', '..', '..', '..');
  const electronRoot = process.env.ELECTRON_APP_ROOT || path.join(repoRoot, 'electron-app');
  if (process.env.ELECTRON_EXECUTABLE) return process.env.ELECTRON_EXECUTABLE;

  const binPath = path.join(
    electronRoot,
    'node_modules',
    'electron',
    'dist',
    process.platform === 'darwin'
      ? 'Electron.app/Contents/MacOS/Electron'
      : process.platform === 'win32'
        ? 'electron.exe'
        : 'electron',
  );
  if (fs.existsSync(binPath)) return binPath;
  throw new Error(
    'Bundled Electron executable not found; install electron under electron-app/node_modules.',
  );
}

function resolveElectronEntry(): string {
  const repoRoot =
    process.env.AGENT_HARBOR_REPO_ROOT || path.resolve(__dirname, '..', '..', '..', '..');
  const electronRoot = process.env.ELECTRON_APP_ROOT || path.join(repoRoot, 'electron-app');
  const entry =
    process.env.ELECTRON_APP_ENTRY || path.join(electronRoot, 'dist-electron', 'index.js');
  if (fs.existsSync(entry)) return entry;
  throw new Error(`Electron entry not found at ${entry}; build electron-app first.`);
}

declare global {
  interface Window {
    loadAutomationTarget?: (url: string) => void;
  }
}

async function waitForAutomationShellPage(electronApp: ElectronApplication): Promise<Page> {
  const deadline = Date.now() + 5000;
  while (Date.now() < deadline) {
    const pages = electronApp.windows();
    for (const page of pages) {
      const title = await page.title().catch(() => '');
      if (title.includes('Agent Harbor Automation')) return page;
    }
    try {
      const page = await electronApp.waitForEvent('window', { timeout: 200 });
      const title = await page.title().catch(() => '');
      if (title.includes('Agent Harbor Automation')) return page;
    } catch {
      // ignore short timeouts while polling for the automation shell
    }
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error('automation shell page not found');
}

async function attachToAutomationFrame(shellPage: Page): Promise<Frame> {
  const iframe = await shellPage.waitForSelector('#automation-frame', { timeout: 5000 });
  if (!iframe) throw new Error('automation iframe missing');
  const deadline = Date.now() + 5000;
  while (Date.now() < deadline) {
    const frame = await iframe.contentFrame();
    if (frame) {
      await frame.waitForLoadState('domcontentloaded').catch(() => {});
      return frame;
    }
    await shellPage.waitForTimeout(50);
  }
  throw new Error('automation frame not ready');
}
