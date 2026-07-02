/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for AutomationRpcServer types and protocol handling.
 *
 * These tests cover:
 * - JSON-RPC 2.0 message format validation
 * - RPC error handling patterns
 * - Type definitions and interfaces
 * - Protocol compliance
 *
 * Electron-dependent server behavior is exercised through bundled test-time mocks
 * for Electron and Playwright.
 */

import { test, expect } from '@playwright/test';
import { build } from 'esbuild';
import { mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import { pathToFileURL } from 'url';

// ============================================================================
// JSON-RPC 2.0 Error Codes (mirrored from automation-rpc.ts for testing)
// ============================================================================

const JsonRpcErrorCode = {
  ParseError: -32700,
  InvalidRequest: -32600,
  MethodNotFound: -32601,
  InvalidParams: -32602,
  InternalError: -32603,
  SessionNotFound: -32000,
  SessionError: -32001,
  InvalidProvider: -32002,
  AuthenticationFailed: -32003,
  ResearchTimeout: -32004,
  StreamingError: -32005,
} as const;

type JsonRpcErrorCodeValue = (typeof JsonRpcErrorCode)[keyof typeof JsonRpcErrorCode];

// ============================================================================
// Provider URLs (mirrored from automation-rpc.ts for testing)
// ============================================================================

type ProviderType = 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'copilot' | 'cursor' | 'jules';

const PROVIDER_URLS: Record<ProviderType, string> = {
  chatgpt: 'https://chat.openai.com',
  claude: 'https://claude.ai',
  gemini: 'https://gemini.google.com',
  grok: 'https://x.com/i/grok',
  copilot: 'https://copilot.microsoft.com',
  cursor: 'https://cursor.com',
  jules: 'https://jules.ai',
};

// ============================================================================
// JSON-RPC 2.0 Types
// ============================================================================

interface JsonRpcRequest {
  jsonrpc: '2.0';
  method: string;
  params?: unknown;
  id?: string | number | null;
}

interface JsonRpcSuccessResponse {
  jsonrpc: '2.0';
  result: unknown;
  id: string | number | null;
}

interface JsonRpcError {
  code: JsonRpcErrorCodeValue | number;
  message: string;
  data?: unknown;
}

interface JsonRpcErrorResponse {
  jsonrpc: '2.0';
  error: JsonRpcError;
  id: string | number | null;
}

// ============================================================================
// Request Type Definitions
// ============================================================================

interface StartSessionRequest {
  provider: ProviderType;
  profilePath: string;
  options?: {
    headless?: boolean;
    startUrl?: string;
    timeout?: number;
    width?: number;
    height?: number;
  };
}

type SessionState = 'starting' | 'ready' | 'busy' | 'error' | 'closed';

interface SessionStatus {
  sessionId: string;
  state: SessionState;
  currentUrl?: string;
  error?: string;
  provider: ProviderType;
  visible: boolean;
}

type MockPaintFrame =
  | Buffer
  | {
      png: Buffer;
      bitmap?: Buffer;
      width?: number;
      height?: number;
      empty?: boolean;
    };

/**
 * Request parameters for submitting a research brief.
 */
interface SubmitResearchBriefRequest {
  provider: ProviderType;
  profilePath: string;
  researchBrief: string;
  options?: {
    timeout?: number;
    stream?: boolean;
    model?: string;
    width?: number;
    height?: number;
  };
}

/**
 * Response from submitResearchBrief.
 */
interface SubmitResearchBriefResponse {
  sessionId: string;
  content: string;
  model?: string;
  durationMs?: number;
}

// ============================================================================
// Behavioral AutomationRpcServer Test Harness
// ============================================================================

interface AutomationRpcTestState {
  fromPathCalls: string[];
  sessions: Array<Record<string, unknown>>;
  browserWindows: Array<{
    options: {
      show?: boolean;
      width?: number;
      height?: number;
      useContentSize?: boolean;
      paintWhenInitiallyHidden?: boolean;
      webPreferences?: {
        session?: Record<string, unknown>;
        offscreen?: boolean;
      };
    };
    loadedUrls: string[];
    contentSizeCalls: Array<{ width: number; height: number }>;
    stopCount: number;
    closed: boolean;
  }>;
  capturePageCalls: number;
  paintInvalidations: number;
  paintFrameQueue: MockPaintFrame[];
  executeJavaScriptCalls: string[];
  textProbeResults: boolean[];
  launchPersistentContextCalls: unknown[][];
}

declare global {
  // Test-time shared state used by the bundled Electron/Playwright mocks.
  // eslint-disable-next-line no-var
  var __automationRpcTestState: AutomationRpcTestState | undefined;
}

interface AutomationRpcModule {
  AutomationRpcServer: new () => Record<string, unknown>;
  JsonRpcErrorCode: typeof JsonRpcErrorCode;
}

function createAutomationRpcTestState(): AutomationRpcTestState {
  return {
    fromPathCalls: [],
    sessions: [],
    browserWindows: [],
    capturePageCalls: 0,
    paintInvalidations: 0,
    paintFrameQueue: [],
    executeJavaScriptCalls: [],
    textProbeResults: [],
    launchPersistentContextCalls: [],
  };
}

function paintFrame(png: Buffer, pixels: Array<[number, number, number, number]>): MockPaintFrame {
  return {
    png,
    bitmap: Buffer.from(pixels.flat()),
    width: pixels.length,
    height: 1,
  };
}

function solidPaintFrame(png: Buffer): MockPaintFrame {
  return paintFrame(png, [
    [32, 32, 32, 255],
    [32, 32, 32, 255],
  ]);
}

function alphaOnlyPaintFrame(png: Buffer): MockPaintFrame {
  return paintFrame(png, [
    [32, 32, 32, 0],
    [32, 32, 32, 255],
  ]);
}

function variedPaintFrame(png: Buffer): MockPaintFrame {
  return paintFrame(png, [
    [32, 32, 32, 255],
    [224, 224, 224, 255],
  ]);
}

async function withAutomationRpcModule<T>(
  run: (module: AutomationRpcModule, state: AutomationRpcTestState) => Promise<T>,
): Promise<T> {
  const tempDir = await mkdtemp(join(tmpdir(), 'automation-rpc-test-'));
  const previousProfilesDir = process.env.AGENT_BROWSER_PROFILES_DIR;
  process.env.AGENT_BROWSER_PROFILES_DIR = join(tempDir, 'agent-browser-profiles');
  const electronMockPath = join(tempDir, 'electron-mock.mjs');
  const playwrightMockPath = join(tempDir, 'playwright-mock.mjs');
  const adaptersMockPath = join(tempDir, 'adapters-mock.mjs');
  const bundlePath = join(tempDir, 'automation-rpc.bundle.mjs');

  await writeFile(
    electronMockPath,
    `
const state = () => {
  if (!globalThis.__automationRpcTestState) {
    throw new Error('automation RPC test state is not installed');
  }
  return globalThis.__automationRpcTestState;
};

export const app = {
  getPath: name => '/tmp/automation-rpc-test-user-data',
  quit: () => undefined,
};

export const session = {
  fromPath: path => {
    const profileSession = {
      path,
      cookies: { get: async () => [] },
      setPermissionRequestHandler: () => undefined,
      webRequest: {
        onBeforeRequest: () => undefined,
        onCompleted: () => undefined,
        onErrorOccurred: () => undefined,
      },
    };
    state().fromPathCalls.push(path);
    state().sessions.push(profileSession);
    return profileSession;
  },
};

export class BrowserWindow {
  constructor(options) {
    this.options = options;
    this.loadedUrls = [];
    this.contentSizeCalls = [];
    this.painting = false;
    this.paintListeners = [];
    this.closed = false;
    this.visible = options.show === true;
    this.webContents = {
      on: (event, listener) => {
        if (event === 'paint') {
          this.paintListeners.push(listener);
        }
      },
      once: (event, listener) => {
        if (event === 'paint') {
          const onceListener = (...args) => {
            this.paintListeners = this.paintListeners.filter(candidate => candidate !== onceListener);
            listener(...args);
          };
          this.paintListeners.push(onceListener);
        }
      },
      removeListener: (event, listener) => {
        if (event === 'paint') {
          this.paintListeners = this.paintListeners.filter(candidate => candidate !== listener);
        }
      },
      setWindowOpenHandler: () => undefined,
      executeJavaScript: async script => {
        const source = String(script);
        state().executeJavaScriptCalls.push(source);
        if (source.includes('pageText.includes')) {
          return state().textProbeResults.shift() ?? false;
        }
        return undefined;
      },
      getURL: () => this.loadedUrls.at(-1) || 'about:blank',
      stop: () => {
        this.stopCount += 1;
      },
      sendInputEvent: () => undefined,
      insertText: async () => undefined,
      isOffscreen: () => this.options.webPreferences?.offscreen === true,
      isPainting: () => this.painting,
      startPainting: () => {
        this.painting = true;
      },
      invalidate: () => {
        state().paintInvalidations += 1;
        const listeners = [...this.paintListeners];
        const queuedFrame = state().paintFrameQueue.shift() ?? Buffer.from('offscreen-paint-frame');
        const frame = Buffer.isBuffer(queuedFrame) ? { png: queuedFrame } : queuedFrame;
        const png = frame.png;
        const bitmap = frame.bitmap ?? png;
        const width = frame.width ?? this.options.width ?? 800;
        const height = frame.height ?? this.options.height ?? 600;
        const image = {
          toPNG: () => png,
          isEmpty: () => frame.empty ?? png.length === 0,
          getSize: () => ({ width, height }),
          getBitmap: () => bitmap,
        };
        for (const listener of listeners) {
          listener({}, { x: 0, y: 0, width: this.options.width, height: this.options.height }, image);
        }
      },
      capturePage: async () => {
        state().capturePageCalls += 1;
        return { toPNG: () => Buffer.from('native-capture-must-not-be-used') };
      },
    };
    this.stopCount = 0;
    state().browserWindows.push(this);
  }

  async loadURL(url) {
    this.loadedUrls.push(url);
    if (String(url).includes('never-settles')) {
      return new Promise(() => undefined);
    }
  }

  isDestroyed() {
    return this.closed;
  }

  isVisible() {
    return this.visible;
  }

  close() {
    this.closed = true;
  }

  show() {
    this.visible = true;
  }

  hide() {
    this.visible = false;
  }

  focus() {}

  getBounds() {
    return { width: this.options.width || 1280, height: this.options.height || 900 };
  }

  setSize(width, height) {
    this.options.width = width;
    this.options.height = height;
  }

  setContentSize(width, height) {
    this.contentSizeCalls.push({ width, height });
    this.options.width = width;
    this.options.height = height;
  }

  setBounds(bounds) {
    this.options.width = bounds.width;
    this.options.height = bounds.height;
  }
}
`,
  );

  await writeFile(
    playwrightMockPath,
    `
export const chromium = {
  connectOverCDP: async () => ({
    isConnected: () => true,
    contexts: () => [],
  }),
  launchPersistentContext: async (...args) => {
    globalThis.__automationRpcTestState.launchPersistentContextCalls.push(args);
    throw new Error('standalone Chromium must not be launched');
  },
};
`,
  );

  await writeFile(
    adaptersMockPath,
    `
class MockAdapter {
  async verifyLogin() {
    return { status: 'authenticated', username: 'test-user' };
  }

  async selectModel() {}

  async *submitPrompt() {
    yield { event: 'started', model: 'mock-model' };
    yield { event: 'text_delta', content: 'mock content' };
    yield { event: 'completed', durationMs: 7 };
  }

  async *startDeepResearch(frame, prompt, options) {
    yield* this.submitPrompt(frame, prompt, options);
  }
}

export class ChatServiceAdapter {}
export const ChatGptAdapter = MockAdapter;
export const ClaudeAdapter = MockAdapter;
export const GeminiAdapter = MockAdapter;
export const GrokAdapter = MockAdapter;
export const chatStreamEventToJson = event => event;
`,
  );

  await build({
    entryPoints: [join(process.cwd(), 'src/main/automation-rpc.ts')],
    outfile: bundlePath,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    logLevel: 'silent',
    plugins: [
      {
        name: 'automation-rpc-test-mocks',
        setup(buildApi) {
          buildApi.onResolve({ filter: /^electron$/ }, () => ({ path: electronMockPath }));
          buildApi.onResolve({ filter: /^playwright$/ }, () => ({ path: playwrightMockPath }));
          buildApi.onResolve({ filter: /^\.\/browser-automation\/adapters$/ }, () => ({
            path: adaptersMockPath,
          }));
        },
      },
    ],
  });

  const state = createAutomationRpcTestState();
  globalThis.__automationRpcTestState = state;

  try {
    const module = (await import(
      `${pathToFileURL(bundlePath).href}?t=${Date.now()}-${Math.random()}`
    )) as AutomationRpcModule;
    return await run(module, state);
  } finally {
    delete globalThis.__automationRpcTestState;
    if (previousProfilesDir === undefined) {
      delete process.env.AGENT_BROWSER_PROFILES_DIR;
    } else {
      process.env.AGENT_BROWSER_PROFILES_DIR = previousProfilesDir;
    }
    await rm(tempDir, { recursive: true, force: true });
  }
}

function testProfilePath(name: string): string {
  const base = process.env.AGENT_BROWSER_PROFILES_DIR;
  if (!base) throw new Error('AGENT_BROWSER_PROFILES_DIR is not set for automation RPC test');
  return join(base, name);
}

async function captureStdout(run: () => Promise<void>): Promise<unknown[]> {
  const originalWrite = process.stdout.write;
  const chunks: string[] = [];
  process.stdout.write = ((chunk: string | Uint8Array, ...args: unknown[]) => {
    chunks.push(Buffer.isBuffer(chunk) ? chunk.toString('utf8') : String(chunk));
    const callback = args.find((arg): arg is () => void => typeof arg === 'function');
    callback?.();
    return true;
  }) as typeof process.stdout.write;

  try {
    await run();
  } finally {
    process.stdout.write = originalWrite;
  }

  return chunks
    .join('')
    .split(/\n/)
    .filter(line => line.trim() !== '')
    .map(line => JSON.parse(line) as unknown);
}

async function invokeRpc(
  server: Record<string, unknown>,
  method: string,
  params: unknown,
  id: number,
): Promise<Array<Record<string, unknown>>> {
  const request = JSON.stringify({ jsonrpc: '2.0', method, params, id });
  const messages = await captureStdout(async () => {
    await (server as { handleLine(line: string): Promise<void> }).handleLine(request);
  });
  return messages as Array<Record<string, unknown>>;
}

async function shutdownServer(server: Record<string, unknown>): Promise<void> {
  await captureStdout(async () => {
    await (server as { shutdown(): Promise<void> }).shutdown();
  });
}

function rpcResponse(
  messages: Array<Record<string, unknown>>,
  id: number,
): Record<string, unknown> {
  const response = messages.find(message => message.id === id);
  expect(response).toBeTruthy();
  return response!;
}

test.describe('modern browser automation path', () => {
  test('submitResearchBrief rejects options.browserExecutable with the modern-path error', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }) => {
      const server = new AutomationRpcServer();

      const messages = await invokeRpc(
        server,
        'submitResearchBrief',
        {
          provider: 'claude',
          profilePath: '/tmp/test-profile',
          researchBrief: 'Test brief',
          options: {
            browserExecutable: '/usr/bin/chromium',
          },
        },
        101,
      );

      const response = rpcResponse(messages, 101);
      expect(response.error).toMatchObject({
        code: JsonRpcErrorCode.InvalidParams,
        message:
          'options.browserExecutable is no longer supported; browser automation uses the Electron app browser',
      });
    });
  });

  test('submitResearchBrief opens the shared Electron session.fromPath browser path', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('ah-profile');
      (
        server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
      ).attachPlaywrightToBrowserInstance = async () => ({
        waitForLoadState: async () => undefined,
        url: () => 'https://claude.ai/chat',
        $: async () => null,
        waitForNavigation: async () => undefined,
        mainFrame: () => ({ url: () => 'https://claude.ai/chat' }),
        // The submit path presents the page as an ordinary browser (stealth init
        // script) and reloads once so it is in place before page scripts run.
        addInitScript: async () => undefined,
        reload: async () => undefined,
        evaluate: async () => undefined,
      });

      const realSetTimeout = globalThis.setTimeout;
      globalThis.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) =>
        realSetTimeout(handler, timeout === 3000 ? 0 : timeout, ...args)) as typeof setTimeout;

      try {
        const messages = await invokeRpc(
          server,
          'submitResearchBrief',
          {
            provider: 'claude',
            profilePath,
            researchBrief: 'Test brief',
            options: {
              timeout: 300,
              stream: false,
            },
          },
          102,
        );

        const response = rpcResponse(messages, 102);
        expect(response.result).toMatchObject({
          content: 'mock content',
          model: 'mock-model',
          durationMs: 7,
        });
      } finally {
        globalThis.setTimeout = realSetTimeout;
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([join(profilePath, 'browsers', 'chromium')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('startSession opens the shared Electron session.fromPath browser path', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('start-profile');

      try {
        const messages = await invokeRpc(
          server,
          'startSession',
          {
            provider: 'chatgpt',
            profilePath,
            options: {
              startUrl: 'https://example.test/start',
              headless: true,
              timeout: 300000,
            },
          },
          103,
        );

        const response = rpcResponse(messages, 103);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([join(profilePath, 'browsers', 'chromium')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('sessionOpen creates a headless offscreen window with the requested viewport', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('viewport-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
              width: 1440,
              height: 960,
            },
          },
          104,
        );

        const response = rpcResponse(messages, 104);
        expect(response.result).toEqual(expect.any(String));
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(1);
      const [window] = state.browserWindows;
      expect(window.options.show).toBe(false);
      expect(window.options.width).toBe(1440);
      expect(window.options.height).toBe(960);
      expect(window.options.useContentSize).toBe(true);
      expect(window.options.paintWhenInitiallyHidden).toBe(true);
      expect(window.options.webPreferences?.offscreen).toBe(true);
      expect(window.contentSizeCalls).toEqual([{ width: 1440, height: 960 }]);
    });
  });

  test('sessionOpen rejects zero viewport dimensions', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('zero-viewport-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              width: 0,
              height: 900,
            },
          },
          105,
        );

        const response = rpcResponse(messages, 105);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
        });
        expect((response.error as { message: string }).message).toContain(
          'options.width must be a finite number between 1 and 8192',
        );
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('sessionOpen stops hung initial navigation on timeout', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('hung-open-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'https://never-settles.test/open',
              headless: true,
              timeout: 1,
            },
          },
          106,
        );

        const response = rpcResponse(messages, 106);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.SessionError,
          message: 'sessionOpen navigation timed out',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].loadedUrls).toEqual(['https://never-settles.test/open']);
      expect(state.browserWindows[0].stopCount).toBe(1);
      expect(state.browserWindows[0].closed).toBe(true);
    });
  });

  test('sessionEvalScript returns timeout when browser.goto hangs', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('hung-eval-profile');

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
            },
          },
          107,
        );
        const openResponse = rpcResponse(openMessages, 107);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'hung-eval-profile', root: profilePath },
            script:
              'await browser.goto("https://never-settles.test/eval", { timeout: 1 }); return "unreachable";',
            options: { timeoutMs: 1000 },
          },
          108,
        );

        const evalResponse = rpcResponse(evalMessages, 108);
        expect(evalResponse.result).toMatchObject({
          result: null,
          error: {
            code: 'TIMEOUT',
            message: 'navigation timed out',
          },
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].loadedUrls).toEqual([
        'about:blank',
        'https://never-settles.test/eval',
      ]);
      expect(state.browserWindows[0].stopCount).toBe(1);
    });
  });

  test('sessionEvalScript captures offscreen screenshots from paint frames', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('screenshot-profile');
      const screenshotBytes = Buffer.from('offscreen-paint-frame');
      state.paintFrameQueue.push(Buffer.alloc(0), screenshotBytes);
      (
        server as {
          attachPlaywrightToBrowserInstance: () => Promise<unknown>;
        }
      ).attachPlaywrightToBrowserInstance = async () => {
        throw new Error('normal offscreen screenshots must not attach Playwright');
      };

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
            },
          },
          109,
        );
        const openResponse = rpcResponse(openMessages, 109);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'screenshot-profile', root: profilePath },
            script: 'const shot = await browser.screenshot("shot.png"); return shot.path;',
            options: { timeoutMs: 1000 },
          },
          110,
        );

        const evalResponse = rpcResponse(evalMessages, 110);
        expect(evalResponse.result).toMatchObject({
          result: 'shot.png',
          artifacts: [
            {
              path: 'shot.png',
              mime: 'image/png',
              bytes: screenshotBytes.length,
              body_base64: screenshotBytes.toString('base64'),
            },
          ],
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.paintInvalidations).toBe(2);
      expect(state.capturePageCalls).toBe(0);
    });
  });

  test('sessionEvalScript text waits poll renderer between checks', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('text-wait-profile');
      state.textProbeResults.push(false, true);

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
            },
          },
          113,
        );
        const openResponse = rpcResponse(openMessages, 113);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'text-wait-profile', root: profilePath },
            script:
              'await browser.waitForText("Session Timeline", { timeout: 500 }); return "visible";',
            options: { timeoutMs: 1000 },
          },
          114,
        );

        const evalResponse = rpcResponse(evalMessages, 114);
        expect(evalResponse.result).toMatchObject({
          result: 'visible',
        });
      } finally {
        await shutdownServer(server);
      }

      const textProbes = state.executeJavaScriptCalls.filter(source =>
        source.includes('pageText.includes'),
      );
      expect(textProbes).toHaveLength(2);
      expect(textProbes[0]).toContain('Session Timeline');
    });
  });

  test('sessionEvalScript skips unusable offscreen paint frames', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('screenshot-profile-solid-frame');
      const solidBytes = Buffer.from('solid-frame');
      const screenshotBytes = Buffer.from('varied-frame');
      state.paintFrameQueue.push(
        { png: Buffer.alloc(0), bitmap: Buffer.alloc(0), empty: true },
        { png: solidBytes, bitmap: Buffer.alloc(0), empty: false },
        solidPaintFrame(solidBytes),
        alphaOnlyPaintFrame(solidBytes),
        variedPaintFrame(screenshotBytes),
      );

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
            },
          },
          111,
        );
        const openResponse = rpcResponse(openMessages, 111);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'screenshot-profile-solid-frame', root: profilePath },
            script: 'const shot = await browser.screenshot("shot.png"); return shot.path;',
            options: { timeoutMs: 1000 },
          },
          112,
        );

        const evalResponse = rpcResponse(evalMessages, 112);
        expect(evalResponse.result).toMatchObject({
          result: 'shot.png',
          artifacts: [
            {
              path: 'shot.png',
              mime: 'image/png',
              bytes: screenshotBytes.length,
              body_base64: screenshotBytes.toString('base64'),
            },
          ],
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.paintInvalidations).toBe(5);
      expect(state.capturePageCalls).toBe(0);
    });
  });

  test('sessionEvalScript memory cap applies to script growth, not host baseline RSS', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('memory-baseline-profile');
      const originalMemoryUsage = process.memoryUsage;

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300000,
            },
          },
          111,
        );
        const openResponse = rpcResponse(openMessages, 111);
        expect(openResponse.result).toEqual(expect.any(String));

        const fakeMemoryUsage = (() => ({
          rss: 512 * 1024 * 1024,
          heapTotal: 16 * 1024 * 1024,
          heapUsed: 8 * 1024 * 1024,
          external: 0,
          arrayBuffers: 0,
        })) as typeof process.memoryUsage;
        fakeMemoryUsage.rss = () => 512 * 1024 * 1024;
        process.memoryUsage = fakeMemoryUsage;

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'memory-baseline-profile', root: profilePath },
            script: 'return "ok";',
            options: { timeoutMs: 1000, memoryCapBytes: 1 },
          },
          112,
        );

        const evalResponse = rpcResponse(evalMessages, 112);
        expect(evalResponse.result).toMatchObject({
          result: 'ok',
        });
      } finally {
        process.memoryUsage = originalMemoryUsage;
        await shutdownServer(server);
      }
    });
  });

  test('startSession rejects profile paths outside the Agent Browser Profiles root', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const outsideProfile = join(testProfilePath('..'), 'stolen-browser-profile');

      try {
        const messages = await invokeRpc(
          server,
          'startSession',
          {
            provider: 'chatgpt',
            profilePath: outsideProfile,
            options: {
              startUrl: 'https://example.test/start',
              headless: true,
              timeout: 300000,
            },
          },
          107,
        );

        const response = rpcResponse(messages, 107);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
        });
        expect((response.error as { message: string }).message).toContain(
          'profilePath must resolve to one profile inside AGENT_BROWSER_PROFILES_DIR',
        );
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
      expect(state.browserWindows).toHaveLength(0);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });
});

// ============================================================================
// Request Validation Helper
// ============================================================================

/**
 * Validate that parsed JSON is a valid JSON-RPC 2.0 request.
 */
function isValidRequest(parsed: unknown): parsed is JsonRpcRequest {
  if (typeof parsed !== 'object' || parsed === null) {
    return false;
  }

  const obj = parsed as Record<string, unknown>;

  // Must have jsonrpc: "2.0"
  if (obj.jsonrpc !== '2.0') {
    return false;
  }

  // Must have method as string
  if (typeof obj.method !== 'string') {
    return false;
  }

  // params, if present, must be object or array
  if (obj.params !== undefined) {
    if (typeof obj.params !== 'object') {
      return false;
    }
  }

  // id, if present, must be string, number, or null
  if (obj.id !== undefined && obj.id !== null) {
    if (typeof obj.id !== 'string' && typeof obj.id !== 'number') {
      return false;
    }
  }

  return true;
}

/**
 * Parse a JSON-RPC request from a string.
 */
function parseRequest(line: string): JsonRpcRequest | null {
  try {
    const parsed: unknown = JSON.parse(line.trim());
    if (isValidRequest(parsed)) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

// ============================================================================
// JSON-RPC 2.0 Message Parsing Tests
// ============================================================================

test.describe('JSON-RPC 2.0 Message Parsing', () => {
  test('should parse valid request with all fields', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      params: {},
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.jsonrpc).toBe('2.0');
    expect(parsed?.method).toBe('ping');
    expect(parsed?.id).toBe(1);
  });

  test('should parse request with string id', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: 'request-123',
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBe('request-123');
  });

  test('should parse request with null id (notification)', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: null,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBeNull();
  });

  test('should parse request without id (notification)', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBeUndefined();
  });

  test('should parse request with complex params object', () => {
    const params = {
      provider: 'chatgpt',
      profilePath: '/tmp/test-profile',
      options: {
        headless: false,
        timeout: 60000,
      },
    };
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'startSession',
      params,
      id: 42,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.params).toEqual(params);
  });

  test('should parse request with array params', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'someMethod',
      params: ['arg1', 'arg2', 123],
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.params).toEqual(['arg1', 'arg2', 123]);
  });

  test('should reject invalid JSON', () => {
    const invalidJson = '{ invalid json }';

    const parsed = parseRequest(invalidJson);

    expect(parsed).toBeNull();
  });

  test('should reject request without jsonrpc version', () => {
    const request = JSON.stringify({
      method: 'ping',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with wrong jsonrpc version', () => {
    const request = JSON.stringify({
      jsonrpc: '1.0',
      method: 'ping',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request without method', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with non-string method', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 123,
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with non-object params', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      params: 'not-an-object',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with invalid id type', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: true, // boolean is not valid
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should handle empty line gracefully', () => {
    const parsed = parseRequest('');

    expect(parsed).toBeNull();
  });

  test('should handle whitespace-only line gracefully', () => {
    const parsed = parseRequest('   \t  \n  ');

    expect(parsed).toBeNull();
  });
});

// ============================================================================
// JsonRpcErrorCode Tests
// ============================================================================

test.describe('JsonRpcErrorCode values', () => {
  test('should have standard JSON-RPC 2.0 error codes', () => {
    expect(JsonRpcErrorCode.ParseError).toBe(-32700);
    expect(JsonRpcErrorCode.InvalidRequest).toBe(-32600);
    expect(JsonRpcErrorCode.MethodNotFound).toBe(-32601);
    expect(JsonRpcErrorCode.InvalidParams).toBe(-32602);
    expect(JsonRpcErrorCode.InternalError).toBe(-32603);
  });

  test('should have implementation-defined server error codes', () => {
    // Server errors are in range -32000 to -32099
    expect(JsonRpcErrorCode.SessionNotFound).toBe(-32000);
    expect(JsonRpcErrorCode.SessionError).toBe(-32001);
    expect(JsonRpcErrorCode.InvalidProvider).toBe(-32002);
    expect(JsonRpcErrorCode.AuthenticationFailed).toBe(-32003);
    expect(JsonRpcErrorCode.ResearchTimeout).toBe(-32004);
    expect(JsonRpcErrorCode.StreamingError).toBe(-32005);
  });
});

// ============================================================================
// Provider Configuration Tests
// ============================================================================

test.describe('Provider configuration', () => {
  test('should have URLs for all supported providers', () => {
    const expectedProviders: ProviderType[] = [
      'chatgpt',
      'claude',
      'gemini',
      'grok',
      'copilot',
      'cursor',
      'jules',
    ];

    for (const provider of expectedProviders) {
      expect(PROVIDER_URLS[provider]).toBeDefined();
      expect(typeof PROVIDER_URLS[provider]).toBe('string');
      expect(PROVIDER_URLS[provider]).toMatch(/^https:\/\//);
    }
  });

  test('should have correct URLs for providers', () => {
    expect(PROVIDER_URLS.chatgpt).toBe('https://chat.openai.com');
    expect(PROVIDER_URLS.claude).toBe('https://claude.ai');
    expect(PROVIDER_URLS.gemini).toBe('https://gemini.google.com');
    expect(PROVIDER_URLS.grok).toBe('https://x.com/i/grok');
    expect(PROVIDER_URLS.copilot).toBe('https://copilot.microsoft.com');
    expect(PROVIDER_URLS.cursor).toBe('https://cursor.com');
    expect(PROVIDER_URLS.jules).toBe('https://jules.ai');
  });
});

// ============================================================================
// StartSessionRequest Validation Tests
// ============================================================================

test.describe('StartSessionRequest validation', () => {
  test('should have required fields', () => {
    const validRequest: StartSessionRequest = {
      provider: 'chatgpt',
      profilePath: '/tmp/test-profile',
    };

    expect(validRequest.provider).toBe('chatgpt');
    expect(validRequest.profilePath).toBe('/tmp/test-profile');
  });

  test('should accept optional options', () => {
    const requestWithOptions: StartSessionRequest = {
      provider: 'claude',
      profilePath: '/tmp/claude-profile',
      options: {
        headless: false,
        startUrl: 'https://claude.ai/new',
        timeout: 120000,
        width: 1920,
        height: 1080,
      },
    };

    expect(requestWithOptions.options?.headless).toBe(false);
    expect(requestWithOptions.options?.startUrl).toBe('https://claude.ai/new');
    expect(requestWithOptions.options?.timeout).toBe(120000);
    expect(requestWithOptions.options?.width).toBe(1920);
    expect(requestWithOptions.options?.height).toBe(1080);
  });

  test('should allow partial options', () => {
    const requestWithPartialOptions: StartSessionRequest = {
      provider: 'gemini',
      profilePath: '/tmp/gemini-profile',
      options: {
        timeout: 60000,
      },
    };

    expect(requestWithPartialOptions.options?.timeout).toBe(60000);
    expect(requestWithPartialOptions.options?.headless).toBeUndefined();
  });
});

// ============================================================================
// JSON-RPC Request Building Helpers
// ============================================================================

/**
 * Helper to build a valid JSON-RPC 2.0 request string.
 */
function buildRequest(method: string, params?: unknown, id: string | number | null = 1): string {
  const request: JsonRpcRequest = {
    jsonrpc: '2.0',
    method,
    id,
  };

  if (params !== undefined) {
    request.params = params;
  }

  return JSON.stringify(request);
}

test.describe('Request building helper', () => {
  test('should build minimal request', () => {
    const request = buildRequest('ping');
    const parsed = JSON.parse(request);

    expect(parsed.jsonrpc).toBe('2.0');
    expect(parsed.method).toBe('ping');
    expect(parsed.id).toBe(1);
    expect(parsed.params).toBeUndefined();
  });

  test('should build request with params', () => {
    const request = buildRequest('startSession', { provider: 'chatgpt', profilePath: '/tmp/test' });
    const parsed = JSON.parse(request);

    expect(parsed.params).toEqual({ provider: 'chatgpt', profilePath: '/tmp/test' });
  });

  test('should build notification (null id)', () => {
    const request = buildRequest('ping', undefined, null);
    const parsed = JSON.parse(request);

    expect(parsed.id).toBeNull();
  });
});

// ============================================================================
// Session Lifecycle Type Tests
// ============================================================================

test.describe('Session lifecycle types', () => {
  test('SessionState should have all expected values', () => {
    const states: SessionState[] = ['starting', 'ready', 'busy', 'error', 'closed'];
    expect(states).toHaveLength(5);

    for (const state of states) {
      expect(typeof state).toBe('string');
    }
  });

  test('SessionStatus should have required fields', () => {
    const status: SessionStatus = {
      sessionId: 'test-123',
      state: 'ready',
      provider: 'chatgpt',
      visible: false,
    };

    expect(status.sessionId).toBe('test-123');
    expect(status.state).toBe('ready');
    expect(status.provider).toBe('chatgpt');
    expect(status.visible).toBe(false);
  });

  test('SessionStatus should allow optional fields', () => {
    const statusWithOptional: SessionStatus = {
      sessionId: 'test-456',
      state: 'error',
      provider: 'claude',
      visible: true,
      currentUrl: 'https://claude.ai/chat/123',
      error: 'Connection timeout',
    };

    expect(statusWithOptional.currentUrl).toBe('https://claude.ai/chat/123');
    expect(statusWithOptional.error).toBe('Connection timeout');
  });
});

// ============================================================================
// RPC Method Names Tests
// ============================================================================

test.describe('RPC method names', () => {
  test('should define expected method names', () => {
    // These are the methods documented in the spec
    const expectedMethods = [
      'ping',
      'startSession',
      'getSessionStatus',
      'sendInput',
      'closeSession',
      'showSession',
      'hideSession',
      'listSessions',
      'shutdown',
      'submitResearchBrief',
    ];

    // Verify they are all strings
    for (const method of expectedMethods) {
      expect(typeof method).toBe('string');
      expect(method.length).toBeGreaterThan(0);
    }
  });
});

// ============================================================================
// Input Event Type Tests
// ============================================================================

test.describe('Input event types', () => {
  test('should accept keyboard event structure', () => {
    const keyboardEvent = {
      type: 'keydown' as const,
      key: 'Enter',
      ctrlKey: true,
      shiftKey: false,
      altKey: false,
      metaKey: false,
    };

    expect(keyboardEvent.type).toBe('keydown');
    expect(keyboardEvent.key).toBe('Enter');
    expect(keyboardEvent.ctrlKey).toBe(true);
  });

  test('should accept mouse event structure', () => {
    const mouseEvent = {
      type: 'click' as const,
      x: 100,
      y: 200,
      button: 0,
      clickCount: 1,
    };

    expect(mouseEvent.type).toBe('click');
    expect(mouseEvent.x).toBe(100);
    expect(mouseEvent.y).toBe(200);
  });

  test('should accept text input event structure', () => {
    const textEvent = {
      type: 'text' as const,
      text: 'Hello, world!',
    };

    expect(textEvent.type).toBe('text');
    expect(textEvent.text).toBe('Hello, world!');
  });
});

// ============================================================================
// NDJSON Format Tests
// ============================================================================

test.describe('NDJSON format', () => {
  test('should produce single-line JSON', () => {
    const response: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: 'pong',
      id: 1,
    };

    const json = JSON.stringify(response);

    // Should be a single line (no newlines within)
    expect(json.includes('\n')).toBe(false);
    expect(json.includes('\r')).toBe(false);
  });

  test('should parse multiple newline-delimited requests', () => {
    const requests = [
      '{"jsonrpc":"2.0","method":"ping","id":1}',
      '{"jsonrpc":"2.0","method":"listSessions","id":2}',
      '{"jsonrpc":"2.0","method":"shutdown","id":3}',
    ];

    for (const request of requests) {
      const parsed = parseRequest(request);
      expect(parsed).not.toBeNull();
      expect(parsed?.jsonrpc).toBe('2.0');
    }
  });
});

// ============================================================================
// Error Response Format Tests
// ============================================================================

test.describe('Error response format', () => {
  test('should have correct structure for error', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.MethodNotFound,
        message: 'Method not found: unknownMethod',
      },
      id: 1,
    };

    expect(errorResponse.jsonrpc).toBe('2.0');
    expect(errorResponse.error.code).toBe(-32601);
    expect(errorResponse.error.message).toContain('Method not found');
    expect(errorResponse.id).toBe(1);
  });

  test('should support error data field', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.InvalidParams,
        message: 'Invalid parameters',
        data: {
          field: 'provider',
          received: 'invalid-provider',
          expected: 'chatgpt | claude | gemini | grok',
        },
      },
      id: 1,
    };

    expect(errorResponse.error.data).toBeDefined();
    expect((errorResponse.error.data as { field: string }).field).toBe('provider');
  });
});

// ============================================================================
// Success Response Format Tests
// ============================================================================

test.describe('Success response format', () => {
  test('should have correct structure for ping result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: 'pong',
      id: 1,
    };

    expect(successResponse.jsonrpc).toBe('2.0');
    expect(successResponse.result).toBe('pong');
    expect(successResponse.id).toBe(1);
  });

  test('should have correct structure for startSession result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: {
        sessionId: 'abc123-def456-ghi789',
      },
      id: 1,
    };

    expect(successResponse.result).toHaveProperty('sessionId');
    expect(typeof (successResponse.result as { sessionId: string }).sessionId).toBe('string');
  });

  test('should have correct structure for getSessionStatus result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: {
        sessionId: 'abc123',
        state: 'ready',
        currentUrl: 'https://chat.openai.com',
        provider: 'chatgpt',
        visible: false,
      } satisfies SessionStatus,
      id: 1,
    };

    expect(successResponse.result).toHaveProperty('sessionId');
    expect(successResponse.result).toHaveProperty('state');
    expect(successResponse.result).toHaveProperty('provider');
    expect(successResponse.result).toHaveProperty('visible');
  });

  test('should have correct structure for listSessions result', () => {
    const sessions: SessionStatus[] = [
      {
        sessionId: 'session-1',
        state: 'ready',
        provider: 'chatgpt',
        visible: false,
      },
      {
        sessionId: 'session-2',
        state: 'busy',
        provider: 'claude',
        visible: true,
      },
    ];

    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: sessions,
      id: 1,
    };

    expect(Array.isArray(successResponse.result)).toBe(true);
    expect((successResponse.result as SessionStatus[]).length).toBe(2);
  });
});

// ============================================================================
// Notification Format Tests
// ============================================================================

test.describe('Notification format', () => {
  test('should have correct structure for ready notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'ready',
      params: { pid: 12345 },
    };

    expect(notification.jsonrpc).toBe('2.0');
    expect(notification.method).toBe('ready');
    expect(notification.params?.pid).toBe(12345);
    // Notifications don't have id field
    expect('id' in notification).toBe(false);
  });

  test('should have correct structure for sessionReady notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionReady',
      params: {
        sessionId: 'abc123',
        provider: 'chatgpt',
      },
    };

    expect(notification.method).toBe('sessionReady');
    expect(notification.params?.sessionId).toBe('abc123');
    expect(notification.params?.provider).toBe('chatgpt');
  });

  test('should have correct structure for sessionClosed notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionClosed',
      params: { sessionId: 'abc123' },
    };

    expect(notification.method).toBe('sessionClosed');
    expect(notification.params?.sessionId).toBe('abc123');
  });

  test('should have correct structure for sessionTimeout notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionTimeout',
      params: { sessionId: 'abc123' },
    };

    expect(notification.method).toBe('sessionTimeout');
    expect(notification.params?.sessionId).toBe('abc123');
  });

  test('should have correct structure for shutdown notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'shutdown',
      params: {},
    };

    expect(notification.method).toBe('shutdown');
    expect(notification.params).toEqual({});
  });
});

// ============================================================================
// Parameter Validation Pattern Tests
// ============================================================================

test.describe('Parameter validation patterns', () => {
  test('should validate sessionId is a string', () => {
    function validateSessionIdParam(params: unknown): { sessionId: string } | null {
      if (typeof params !== 'object' || params === null) {
        return null;
      }

      const obj = params as Record<string, unknown>;

      if (typeof obj.sessionId !== 'string') {
        return null;
      }

      return { sessionId: obj.sessionId };
    }

    // Valid cases
    expect(validateSessionIdParam({ sessionId: 'abc123' })).toEqual({ sessionId: 'abc123' });
    expect(validateSessionIdParam({ sessionId: '' })).toEqual({ sessionId: '' });

    // Invalid cases
    expect(validateSessionIdParam(null)).toBeNull();
    expect(validateSessionIdParam(undefined)).toBeNull();
    expect(validateSessionIdParam('string')).toBeNull();
    expect(validateSessionIdParam({ sessionId: 123 })).toBeNull();
    expect(validateSessionIdParam({ sessionId: null })).toBeNull();
    expect(validateSessionIdParam({})).toBeNull();
  });

  test('should validate StartSessionRequest params', () => {
    function validateStartSessionRequest(params: unknown): StartSessionRequest | null {
      if (typeof params !== 'object' || params === null) {
        return null;
      }

      const obj = params as Record<string, unknown>;

      if (typeof obj.provider !== 'string') {
        return null;
      }

      if (typeof obj.profilePath !== 'string') {
        return null;
      }

      // Validate provider is a known type
      const validProviders = ['chatgpt', 'claude', 'gemini', 'grok', 'copilot', 'cursor', 'jules'];
      if (!validProviders.includes(obj.provider)) {
        return null;
      }

      return {
        provider: obj.provider as ProviderType,
        profilePath: obj.profilePath,
        options: obj.options as StartSessionRequest['options'],
      };
    }

    // Valid cases
    const validRequest = validateStartSessionRequest({
      provider: 'chatgpt',
      profilePath: '/tmp/profile',
    });
    expect(validRequest).not.toBeNull();
    expect(validRequest?.provider).toBe('chatgpt');

    const validWithOptions = validateStartSessionRequest({
      provider: 'claude',
      profilePath: '/tmp/claude',
      options: { headless: false },
    });
    expect(validWithOptions).not.toBeNull();
    expect(validWithOptions?.options?.headless).toBe(false);

    // Invalid cases
    expect(validateStartSessionRequest(null)).toBeNull();
    expect(validateStartSessionRequest({ provider: 'chatgpt' })).toBeNull(); // missing profilePath
    expect(validateStartSessionRequest({ profilePath: '/tmp/test' })).toBeNull(); // missing provider
    expect(
      validateStartSessionRequest({
        provider: 'invalid-provider',
        profilePath: '/tmp/test',
      }),
    ).toBeNull();
    expect(
      validateStartSessionRequest({
        provider: 123,
        profilePath: '/tmp/test',
      }),
    ).toBeNull();
  });
});

// ============================================================================
// UUID Format Tests
// ============================================================================

test.describe('UUID format', () => {
  test('should recognize valid UUID format', () => {
    const uuidRegex = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

    // Valid UUIDs
    expect('550e8400-e29b-41d4-a716-446655440000').toMatch(uuidRegex);
    expect('123e4567-e89b-12d3-a456-426614174000').toMatch(uuidRegex);
    expect('f47ac10b-58cc-4372-a567-0e02b2c3d479').toMatch(uuidRegex);

    // Invalid formats
    expect('not-a-uuid').not.toMatch(uuidRegex);
    expect('550e8400-e29b-41d4-a716').not.toMatch(uuidRegex);
    expect('550e8400e29b41d4a716446655440000').not.toMatch(uuidRegex);
  });
});

// ============================================================================
// SubmitResearchBrief Request Validation Tests
// ============================================================================

test.describe('SubmitResearchBriefRequest validation', () => {
  test('should have required fields', () => {
    const validRequest: SubmitResearchBriefRequest = {
      provider: 'chatgpt',
      profilePath: '/tmp/test-profile',
      researchBrief: 'What is the capital of France?',
    };

    expect(validRequest.provider).toBe('chatgpt');
    expect(validRequest.profilePath).toBe('/tmp/test-profile');
    expect(validRequest.researchBrief).toBe('What is the capital of France?');
  });

  test('should accept all valid providers', () => {
    const providers: ProviderType[] = ['chatgpt', 'claude', 'gemini', 'grok'];

    for (const provider of providers) {
      const request: SubmitResearchBriefRequest = {
        provider,
        profilePath: '/tmp/profile',
        researchBrief: 'Test question',
      };
      expect(request.provider).toBe(provider);
    }
  });

  test('should accept optional options', () => {
    const requestWithOptions: SubmitResearchBriefRequest = {
      provider: 'claude',
      profilePath: '/tmp/claude-profile',
      researchBrief: 'Explain quantum computing',
      options: {
        timeout: 600,
        stream: true,
        model: 'sonnet',
        width: 1920,
        height: 1080,
      },
    };

    expect(requestWithOptions.options?.timeout).toBe(600);
    expect(requestWithOptions.options?.stream).toBe(true);
    expect(requestWithOptions.options?.model).toBe('sonnet');
    expect(requestWithOptions.options?.width).toBe(1920);
    expect(requestWithOptions.options?.height).toBe(1080);
  });

  test('should allow partial options', () => {
    const requestWithPartialOptions: SubmitResearchBriefRequest = {
      provider: 'gemini',
      profilePath: '/tmp/gemini-profile',
      researchBrief: 'Summarize recent news',
      options: {
        timeout: 120,
      },
    };

    expect(requestWithPartialOptions.options?.timeout).toBe(120);
    expect(requestWithPartialOptions.options?.stream).toBeUndefined();
    expect(requestWithPartialOptions.options?.model).toBeUndefined();
  });

  test('should allow streaming to be disabled', () => {
    const requestNoStream: SubmitResearchBriefRequest = {
      provider: 'grok',
      profilePath: '/tmp/grok-profile',
      researchBrief: 'Analyze this data',
      options: {
        stream: false,
      },
    };

    expect(requestNoStream.options?.stream).toBe(false);
  });
});

test.describe('SubmitResearchBriefRequest parameter validation', () => {
  /**
   * Validate SubmitResearchBriefRequest parameters.
   */
  function validateSubmitResearchBriefRequest(params: unknown): SubmitResearchBriefRequest | null {
    if (typeof params !== 'object' || params === null) {
      return null;
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.provider !== 'string') {
      return null;
    }

    if (typeof obj.profilePath !== 'string') {
      return null;
    }

    if (typeof obj.researchBrief !== 'string') {
      return null;
    }

    if (obj.researchBrief.trim() === '') {
      return null;
    }

    // Validate provider is a known type that supports research brief
    const validProviders = ['chatgpt', 'claude', 'gemini', 'grok'];
    if (!validProviders.includes(obj.provider)) {
      return null;
    }

    // Validate options if present
    if (obj.options !== undefined) {
      if (typeof obj.options !== 'object' || obj.options === null) {
        return null;
      }

      const options = obj.options as Record<string, unknown>;

      if (options.timeout !== undefined && typeof options.timeout !== 'number') {
        return null;
      }

      if (options.timeout !== undefined && options.timeout <= 0) {
        return null;
      }

      if (options.stream !== undefined && typeof options.stream !== 'boolean') {
        return null;
      }

      if (options.model !== undefined && typeof options.model !== 'string') {
        return null;
      }

      if (options.width !== undefined && typeof options.width !== 'number') {
        return null;
      }

      if (options.height !== undefined && typeof options.height !== 'number') {
        return null;
      }
    }

    return {
      provider: obj.provider as ProviderType,
      profilePath: obj.profilePath,
      researchBrief: obj.researchBrief,
      options: obj.options as SubmitResearchBriefRequest['options'],
    };
  }

  test('should validate valid request', () => {
    const result = validateSubmitResearchBriefRequest({
      provider: 'chatgpt',
      profilePath: '/tmp/profile',
      researchBrief: 'What is AI?',
    });

    expect(result).not.toBeNull();
    expect(result?.provider).toBe('chatgpt');
    expect(result?.researchBrief).toBe('What is AI?');
  });

  test('should reject null params', () => {
    expect(validateSubmitResearchBriefRequest(null)).toBeNull();
  });

  test('should reject missing provider', () => {
    expect(
      validateSubmitResearchBriefRequest({
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
      }),
    ).toBeNull();
  });

  test('should reject missing profilePath', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        researchBrief: 'Test',
      }),
    ).toBeNull();
  });

  test('should reject missing researchBrief', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
      }),
    ).toBeNull();
  });

  test('should reject empty researchBrief', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: '',
      }),
    ).toBeNull();

    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: '   ',
      }),
    ).toBeNull();
  });

  test('should reject invalid provider', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'invalid-provider',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
      }),
    ).toBeNull();
  });

  test('should reject unsupported providers for research brief', () => {
    // copilot, cursor, and jules don't have adapters implemented
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'copilot',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
      }),
    ).toBeNull();
  });

  test('should reject invalid timeout', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
        options: { timeout: 'invalid' },
      }),
    ).toBeNull();

    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
        options: { timeout: -1 },
      }),
    ).toBeNull();

    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
        options: { timeout: 0 },
      }),
    ).toBeNull();
  });

  test('should reject invalid stream option', () => {
    expect(
      validateSubmitResearchBriefRequest({
        provider: 'chatgpt',
        profilePath: '/tmp/profile',
        researchBrief: 'Test',
        options: { stream: 'yes' },
      }),
    ).toBeNull();
  });

  test('should accept valid options', () => {
    const result = validateSubmitResearchBriefRequest({
      provider: 'claude',
      profilePath: '/tmp/profile',
      researchBrief: 'Complex research question',
      options: {
        timeout: 600,
        stream: false,
        model: 'opus',
        width: 1920,
        height: 1080,
      },
    });

    expect(result).not.toBeNull();
    expect(result?.options?.timeout).toBe(600);
    expect(result?.options?.stream).toBe(false);
    expect(result?.options?.model).toBe('opus');
  });
});

// ============================================================================
// SubmitResearchBrief Response Format Tests
// ============================================================================

test.describe('SubmitResearchBriefResponse format', () => {
  test('should have correct structure for success response', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: {
        sessionId: 'abc123-def456-ghi789',
        content: 'The capital of France is Paris.',
        model: 'gpt-4',
        durationMs: 2500,
      } satisfies SubmitResearchBriefResponse,
      id: 1,
    };

    expect(successResponse.result).toHaveProperty('sessionId');
    expect(successResponse.result).toHaveProperty('content');
    const result = successResponse.result as SubmitResearchBriefResponse;
    expect(result.content).toBe('The capital of France is Paris.');
    expect(result.model).toBe('gpt-4');
    expect(result.durationMs).toBe(2500);
  });

  test('should allow optional fields to be undefined', () => {
    const response: SubmitResearchBriefResponse = {
      sessionId: 'abc123',
      content: 'Response content',
    };

    expect(response.model).toBeUndefined();
    expect(response.durationMs).toBeUndefined();
  });
});

// ============================================================================
// Research Brief Notification Format Tests
// ============================================================================

test.describe('Research brief notification format', () => {
  test('should have correct structure for researchBriefStarting notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefStarting',
      params: {
        sessionId: 'abc123',
        provider: 'chatgpt',
      },
    };

    expect(notification.method).toBe('researchBriefStarting');
    expect(notification.params.sessionId).toBe('abc123');
    expect(notification.params.provider).toBe('chatgpt');
  });

  test('should have correct structure for researchBriefAuthenticated notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefAuthenticated',
      params: {
        sessionId: 'abc123',
        provider: 'claude',
        username: 'user@example.com',
      },
    };

    expect(notification.method).toBe('researchBriefAuthenticated');
    expect(notification.params.username).toBe('user@example.com');
  });

  test('should have correct structure for researchBriefEvent notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefEvent',
      params: {
        sessionId: 'abc123',
        event: {
          event: 'text_delta',
          content: 'The answer is...',
        },
      },
    };

    expect(notification.method).toBe('researchBriefEvent');
    expect(notification.params.event.event).toBe('text_delta');
    expect(notification.params.event.content).toBe('The answer is...');
  });

  test('should have correct structure for researchBriefCompleted notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefCompleted',
      params: {
        sessionId: 'abc123',
        durationMs: 5000,
      },
    };

    expect(notification.method).toBe('researchBriefCompleted');
    expect(notification.params.durationMs).toBe(5000);
  });

  test('should have correct structure for researchBriefError notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefError',
      params: {
        sessionId: 'abc123',
        error: 'Connection timeout',
        code: JsonRpcErrorCode.SessionError,
      },
    };

    expect(notification.method).toBe('researchBriefError');
    expect(notification.params.error).toBe('Connection timeout');
    expect(notification.params.code).toBe(-32001);
  });

  test('should have correct structure for researchBriefTimeout notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'researchBriefTimeout',
      params: {
        sessionId: 'abc123',
      },
    };

    expect(notification.method).toBe('researchBriefTimeout');
    expect(notification.params.sessionId).toBe('abc123');
  });
});

// ============================================================================
// Research Brief Error Response Tests
// ============================================================================

test.describe('Research brief error responses', () => {
  test('should have correct structure for authentication failure', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.AuthenticationFailed,
        message: 'Not authenticated with claude. Please login first.',
        data: {
          provider: 'claude',
          loginStatus: { status: 'not_authenticated' },
        },
      },
      id: 1,
    };

    expect(errorResponse.error.code).toBe(-32003);
    expect(errorResponse.error.message).toContain('Not authenticated');
    expect((errorResponse.error.data as { provider: string }).provider).toBe('claude');
  });

  test('should have correct structure for research timeout', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.ResearchTimeout,
        message: 'Research brief timed out',
      },
      id: 1,
    };

    expect(errorResponse.error.code).toBe(-32004);
    expect(errorResponse.error.message).toContain('timed out');
  });

  test('should have correct structure for streaming error', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.StreamingError,
        message: 'Streaming failed: Connection reset',
        data: {
          errorCode: 'connection_reset',
          recoverable: true,
        },
      },
      id: 1,
    };

    expect(errorResponse.error.code).toBe(-32005);
    expect((errorResponse.error.data as { recoverable: boolean }).recoverable).toBe(true);
  });

  test('should have correct structure for invalid provider error', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.InvalidProvider,
        message: 'Adapter not available for provider: copilot',
      },
      id: 1,
    };

    expect(errorResponse.error.code).toBe(-32002);
    expect(errorResponse.error.message).toContain('Adapter not available');
  });
});
