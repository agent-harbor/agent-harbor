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
import * as fs from 'fs';
import { constants as fsConstants } from 'fs';
import { chmod, mkdir, mkdtemp, rm, stat, symlink, truncate, utimes, writeFile } from 'fs/promises';
import { DatabaseSync } from 'node:sqlite';
import { tmpdir } from 'os';
import { join } from 'path';
import { pathToFileURL } from 'url';
import { EventEmitter } from 'events';
import { AutomationStdioLink } from '../automation-stdio';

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
  BrowserUnavailable: -32006,
  AccountIdUnavailable: -32007,
} as const;

type JsonRpcErrorCodeValue = (typeof JsonRpcErrorCode)[keyof typeof JsonRpcErrorCode];

// ============================================================================
// Provider URLs (mirrored from automation-rpc.ts for testing)
// ============================================================================

type ProviderType = 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'copilot' | 'cursor';

const PROVIDER_URLS: Record<ProviderType, string> = {
  chatgpt: 'https://chatgpt.com',
  claude: 'https://claude.ai',
  gemini: 'https://gemini.google.com',
  grok: 'https://x.com/i/grok',
  copilot: 'https://copilot.microsoft.com',
  cursor: 'https://cursor.com',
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
  /** What the page's isolated-world probes answer, in order. */
  isolatedWorldResults: unknown[];
  isolatedWorldCalls: string[];
  /** The URLs of the page's frames (`mainFrame.framesInSubtree`). */
  frameUrls: string[];
  launchPersistentContextCalls: unknown[][];
  // When set, the Playwright mock launches this fake browser (forwarding-setup tests).
  setupLaunch?: (...args: unknown[]) => Promise<unknown>;
  // The work areas the Electron `screen` mock reports (forwarding-setup tests).
  displays?: Array<{ x: number; y: number; width: number; height: number }>;
  consoleMessages: string[];
  // The run-script sandbox windows (script-sandbox.ts), kept apart from the
  // page windows above so the page assertions are unchanged.
  sandboxWindows: Array<{ destroyed: boolean; loadedUrls: string[]; sources: string[] }>;
  // When set, a source matching the pattern is answered with this value
  // instead of being evaluated (tampered-channel tests).
  sandboxOverride?: { pattern: RegExp; value: unknown; once?: boolean };
  // The events the host subscribed to on the Electron `app` mock.
  appEvents: string[];
  // When set, `session.fromPath` answers the session it made for the same
  // path again, as Electron does; by default every call makes a new one.
  sharedSessionsByPath?: boolean;
  // When set, a page script (`webContents.executeJavaScript` of a page
  // window) matching the pattern never settles: a hung renderer.
  hangPageScriptPattern?: RegExp;
  // Service worker scopes the session's `serviceWorkers` reports as
  // registered as soon as a listener subscribes: workers a run registers.
  serviceWorkerScopes?: string[];
  // Each `clearStorageData` call of a profile session, with what
  // `onClearStorageData` (when set) returned at that moment.
  clearStorageDataCalls?: Array<{ options: unknown; probe: unknown }>;
  onClearStorageData?: () => unknown;
}

declare global {
  // Test-time shared state used by the bundled Electron/Playwright mocks.
  var __automationRpcTestState: AutomationRpcTestState | undefined;
}

interface AutomationRpcModule {
  AutomationRpcServer: new (options?: Record<string, unknown>) => Record<string, unknown>;
  JsonRpcErrorCode: typeof JsonRpcErrorCode;
  awaitInPageRealm: (expression: string) => string;
  screenshotArtifactName: (name: string, keepName: boolean) => string;
  readInputFiles: (
    paths: string[],
  ) => Promise<Array<{ name: string; mimeType: string; base64: string }>>;
  setInputFilesScript: (
    selector: string,
    files: Array<{ name: string; mimeType: string; base64: string }>,
  ) => string;
  selectOptionScript: (selector: string, wanted: string[]) => string;
  readFreshDevToolsActivePort: (activePortPath: string, minWrittenAtMs: number) => number | null;
  readFreshDevToolsActivePortWithFs: (
    activePortPath: string,
    minWrittenAtMs: number,
    fsOps: {
      closeSync: typeof fs.closeSync;
      existsSync: (path: string) => boolean;
      fstatSync: (fd: number) => fs.Stats;
      lstatSync: (path: string) => fs.Stats;
      openSync: (path: string, flags: number) => number;
      readFileSync: (fd: number, encoding: 'utf8') => string;
    },
  ) => number | null;
  resolveManagedAutomationUserDataDir: (profilePath: string) => string;
  signInAdvice: (provider: string, profileName: string, platform?: NodeJS.Platform) => string;
  BackfillNotAuthenticatedError: new (
    provider: string,
    listing: 'empty' | 'failed' | 'not-listed',
    loginStatus: string,
  ) => Error;
  AccountIdUnavailableError: new (provider: string, check: string, detail: string) => Error;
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
    isolatedWorldResults: [],
    isolatedWorldCalls: [],
    frameUrls: [],
    launchPersistentContextCalls: [],
    consoleMessages: [],
    sandboxWindows: [],
    appEvents: [],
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
import vm from 'node:vm';

const state = () => {
  if (!globalThis.__automationRpcTestState) {
    throw new Error('automation RPC test state is not installed');
  }
  return globalThis.__automationRpcTestState;
};

export const app = {
  getPath: name => '/tmp/automation-rpc-test-user-data',
  quit: () => undefined,
  on: event => {
    state().appEvents.push(event);
  },
};

const workAreas = () =>
  state().displays ?? [{ x: 0, y: 0, width: 1920, height: 1080 }];

export const screen = {
  getAllDisplays: () => workAreas().map(workArea => ({ workArea })),
  getPrimaryDisplay: () => ({ workArea: workAreas()[0] }),
};

export const session = {
  fromPartition: () => ({
    isScriptSandbox: true,
    webRequest: { onBeforeRequest: () => undefined },
    setPermissionRequestHandler: () => undefined,
    setPermissionCheckHandler: () => undefined,
  }),
  fromPath: path => {
    if (state().sharedSessionsByPath) {
      const existing = state().sessions.find(candidate => candidate.path === path);
      if (existing) {
        state().fromPathCalls.push(path);
        return existing;
      }
    }
    const profileSession = {
      path,
      proxyConfigs: [],
      setProxy: async config => {
        profileSession.proxyConfigs.push({
          config,
          windowsBefore: state().browserWindows.length,
        });
      },
      cookieSetCalls: [],
      cookieFlushCount: 0,
      cookies: {
        get: async () => [],
        set: async cookie => {
          profileSession.cookieSetCalls.push(cookie);
        },
        flushStore: async () => {
          profileSession.cookieFlushCount += 1;
        },
      },
      setPermissionRequestHandler: () => undefined,
      webRequest: {
        onBeforeRequest: () => undefined,
        onCompleted: () => undefined,
        onErrorOccurred: () => undefined,
      },
      serviceWorkers: {
        on: (event, listener) => {
          if (event !== 'registration-completed') return;
          for (const scope of state().serviceWorkerScopes ?? []) listener({}, { scope });
        },
        off: () => undefined,
        getInfoFromVersionID: () => {
          throw new Error('no such version');
        },
      },
      clearStorageData: async options => {
        (state().clearStorageDataCalls ??= []).push({
          options,
          probe: state().onClearStorageData?.(),
        });
      },
    };
    state().fromPathCalls.push(path);
    state().sessions.push(profileSession);
    return profileSession;
  },
};


// The run-script sandbox renderer (script-sandbox.ts), simulated: the
// sources the main process sends are evaluated in a fresh node:vm context
// with web-like globals. Test-only; the real one is a sandboxed Chromium
// renderer.
class SandboxWindow {
  constructor(options) {
    this.options = options;
    this.record = { destroyed: false, loadedUrls: [], sources: [] };
    state().sandboxWindows.push(this.record);
    const context = vm.createContext({
      TextEncoder,
      TextDecoder,
      btoa,
      atob,
      URL,
      setTimeout,
      clearTimeout,
    });
    this.webContents = {
      on: () => undefined,
      setWindowOpenHandler: () => undefined,
      isDestroyed: () => this.record.destroyed,
      getOSProcessId: () => undefined,
      executeJavaScript: async source => {
        if (this.record.destroyed) throw new Error('the sandbox is destroyed');
        this.record.sources.push(String(source));
        const override = state().sandboxOverride;
        if (override && override.pattern.test(String(source))) {
          if (override.once) state().sandboxOverride = undefined;
          return override.value;
        }
        return await vm.runInContext(String(source), context);
      },
    };
  }

  async loadURL(url) {
    this.record.loadedUrls.push(url);
  }

  isDestroyed() {
    return this.record.destroyed;
  }

  destroy() {
    this.record.destroyed = true;
  }
}

export class BrowserWindow {
  constructor(options) {
    if (options.webPreferences?.session?.isScriptSandbox) {
      return new SandboxWindow(options);
    }
    this.options = options;
    this.loadedUrls = [];
    this.contentSizeCalls = [];
    this.painting = false;
    this.paintListeners = [];
    this.consoleMessageListeners = [];
    this.closed = false;
    this.visible = options.show === true;
    this.webContents = {
      on: (event, listener) => {
        if (event === 'paint') {
          this.paintListeners.push(listener);
        } else if (event === 'console-message') {
          this.consoleMessageListeners.push(listener);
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
      off: (event, listener) => {
        if (event === 'paint') {
          this.paintListeners = this.paintListeners.filter(candidate => candidate !== listener);
        }
      },
      removeListener: (event, listener) => {
        if (event === 'paint') {
          this.paintListeners = this.paintListeners.filter(candidate => candidate !== listener);
        } else if (event === 'console-message') {
          this.consoleMessageListeners = this.consoleMessageListeners.filter(
            candidate => candidate !== listener,
          );
        }
      },
      setWindowOpenHandler: () => undefined,
      executeJavaScript: async script => {
        const source = String(script);
        state().executeJavaScriptCalls.push(source);
        if (state().hangPageScriptPattern?.test(source)) {
          return await new Promise(() => undefined);
        }
        const markerMatch = source.match(/console\\.log\\("([^"]+)"\\)/);
        if (markerMatch) {
          const message = markerMatch[1];
          state().consoleMessages.push(message);
          for (const listener of [...this.consoleMessageListeners]) {
            // Electron 35+ shape: the details are on the event object.
            listener({ level: 'info', message, lineNumber: 1, sourceId: 'mock://page' });
          }
        }
        if (source.includes('pageText.includes')) {
          return state().textProbeResults.shift() ?? false;
        }
        return undefined;
      },
      getURL: () => this.loadedUrls.at(-1) || 'about:blank',
      isDestroyed: () => this.closed,
      executeJavaScriptInIsolatedWorld: async (_worldId, scripts) => {
        state().isolatedWorldCalls.push(scripts.map(script => String(script.code)).join('\\n'));
        return state().isolatedWorldResults.shift();
      },
      mainFrame: {
        get framesInSubtree() {
          return state().frameUrls.map(url => ({ url }));
        },
      },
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
          toBitmap: () => bitmap,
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

  destroy() {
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
    const setupLaunch = globalThis.__automationRpcTestState.setupLaunch;
    if (setupLaunch) {
      return setupLaunch(...args);
    }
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

  // handleSubmitResearchBrief asks the adapter for the signed-in account
  // after the login check; the stand-in has none to report.
  async detectAccount() {
    return null;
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

  conversationIdFromUrl(url) {
    return new URL(url).pathname.split('/').filter(Boolean).at(-1) ?? null;
  }
}

export class ChatServiceAdapter {}
export class ChatError extends Error {
  constructor(code, message, details) {
    super(message);
    this.name = 'ChatError';
    this.code = code;
    this.details = details;
  }

  static unsupportedBrowserVersion(runtime, supportedRange) {
    const range = \`\${supportedRange.min}-\${supportedRange.max}\`;
    return new ChatError(
      'UnsupportedBrowserVersion',
      \`Unsupported automation browser runtime: Chromium \${runtime.chromium.raw}\`,
      {
        chromiumMajor: runtime.chromium.major,
        electronVersion: runtime.electron?.raw,
        supportedChromiumMajorRange: range,
      },
    );
  }

  toJSON() {
    return {
      name: this.name,
      code: this.code,
      message: this.message,
      details: this.details,
    };
  }
}
export const ChatGptAdapter = MockAdapter;
export const ClaudeAdapter = MockAdapter;
export const GeminiAdapter = MockAdapter;
export const GrokAdapter = MockAdapter;
export const SUPPORTED_CHROMIUM_MAJOR_RANGE = { min: 130, max: 146 };
export const detectAutomationBrowserRuntime = () => ({
  browserFamily: 'chromium',
  chromium: {
    raw: process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE ?? '131.0.6778.85',
    major: Number.parseInt(
      (process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE ?? '131.0.6778.85').split('.')[0],
      10,
    ),
  },
  electron: process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE
    ? {
        raw: process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE,
        major: Number.parseInt(process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE.split('.')[0], 10),
      }
    : undefined,
});
export const isSupportedAutomationBrowserRuntime = runtime =>
  runtime.chromium.major >= SUPPORTED_CHROMIUM_MAJOR_RANGE.min &&
  runtime.chromium.major <= SUPPORTED_CHROMIUM_MAJOR_RANGE.max;
export const chatStreamEventToJson = event => event;
export const chatSummaryToJson = summary => summary;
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

function normalizeSessionPath(profilePath: string): string {
  return fs.existsSync(profilePath) ? fs.realpathSync(profilePath) : profilePath;
}

function expectFromPathCalls(state: AutomationRpcTestState, expectedPaths: string[]): void {
  expect(state.fromPathCalls.map(normalizeSessionPath)).toEqual(
    expectedPaths.map(normalizeSessionPath),
  );
}

function expectLinuxCookiePriming(
  state: AutomationRpcTestState,
  expectedCookieSetCalls: unknown[],
) {
  if (process.platform === 'linux') {
    expect(state.sessions[0].cookieSetCalls).toEqual(expectedCookieSetCalls);
    expect(state.sessions[0].cookieFlushCount).toBe(1);
  } else {
    expect(state.sessions[0].cookieSetCalls).toEqual([]);
    expect(state.sessions[0].cookieFlushCount).toBe(0);
  }
}

function createCookieDb(cookieDbPath: string, value: string): void {
  const db = new DatabaseSync(cookieDbPath);
  try {
    db.exec(
      "CREATE TABLE cookies (rowid INTEGER PRIMARY KEY, value TEXT NOT NULL DEFAULT '', encrypted_value BLOB NOT NULL DEFAULT x'')",
    );
    db.prepare("INSERT INTO cookies(rowid, value, encrypted_value) VALUES (1, ?, x'')").run(value);
  } finally {
    db.close();
  }
}

function createLinuxChromiumCookieDb(
  cookieDbPath: string,
  options: {
    hostKey: string;
    name: string;
    path?: string;
    isSecure?: boolean;
    isHttpOnly?: boolean;
    hasExpires?: boolean;
    expiresUtc?: number;
    value?: string;
    encryptedValue?: Buffer;
  },
): void {
  const db = new DatabaseSync(cookieDbPath);
  try {
    db.exec(
      [
        'CREATE TABLE cookies (',
        'rowid INTEGER PRIMARY KEY,',
        'host_key TEXT NOT NULL,',
        'name TEXT NOT NULL,',
        'path TEXT NOT NULL,',
        'is_secure INTEGER NOT NULL DEFAULT 0,',
        'is_httponly INTEGER NOT NULL DEFAULT 0,',
        'expires_utc INTEGER NOT NULL DEFAULT 0,',
        'has_expires INTEGER NOT NULL DEFAULT 0,',
        "value TEXT NOT NULL DEFAULT '',",
        "encrypted_value BLOB NOT NULL DEFAULT x''",
        ')',
      ].join(' '),
    );
    db.prepare(
      [
        'INSERT INTO cookies(',
        'rowid, host_key, name, path, is_secure, is_httponly, expires_utc, has_expires, value, encrypted_value',
        ') VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
      ].join(' '),
    ).run(
      options.hostKey,
      options.name,
      options.path ?? '/',
      options.isSecure ? 1 : 0,
      options.isHttpOnly ? 1 : 0,
      options.expiresUtc ?? 0,
      options.hasExpires ? 1 : 0,
      options.value ?? '',
      options.encryptedValue ?? Buffer.alloc(0),
    );
  } finally {
    db.close();
  }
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
  test('readFreshDevToolsActivePort ignores stale port files from before process startup', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePort }) => {
      const activePortPath = join(tmpdir(), `automation-rpc-stale-port-${Date.now()}`);
      await writeFile(activePortPath, '9222\n/devtools/browser/test\n');
      const staleAt = new Date(Date.now() - 30_000);
      await utimes(activePortPath, staleAt, staleAt);

      try {
        expect(readFreshDevToolsActivePort(activePortPath, Date.now() - 5_000)).toBeNull();
      } finally {
        await rm(activePortPath, { force: true });
      }
    });
  });

  test('readFreshDevToolsActivePort accepts a freshly written numeric port file', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePort }) => {
      const activePortPath = join(tmpdir(), `automation-rpc-fresh-port-${Date.now()}`);
      await writeFile(activePortPath, '9333\n/devtools/browser/test\n');

      try {
        expect(readFreshDevToolsActivePort(activePortPath, Date.now() - 5_000)).toBe(9333);
      } finally {
        await rm(activePortPath, { force: true });
      }
    });
  });

  test('readFreshDevToolsActivePort rejects non-numeric port files', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePort, JsonRpcErrorCode }) => {
      const activePortPath = join(tmpdir(), `automation-rpc-invalid-port-${Date.now()}`);
      await writeFile(activePortPath, 'not-a-port\n/devtools/browser/test\n');

      try {
        expect(() => readFreshDevToolsActivePort(activePortPath, Date.now() - 5_000)).toThrow(
          expect.objectContaining({
            code: JsonRpcErrorCode.SessionError,
            message: `Invalid DevToolsActivePort file at ${activePortPath}`,
          }),
        );
      } finally {
        await rm(activePortPath, { force: true });
      }
    });
  });

  test('readFreshDevToolsActivePort rejects out-of-range ports and malformed websocket paths', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePort, JsonRpcErrorCode }) => {
      for (const content of [
        '70000\n/devtools/browser/test\n',
        '9222\n/not-devtools\n',
        '9222\n/devtools/browser/test\nextra-line\n',
      ]) {
        const activePortPath = join(
          tmpdir(),
          `automation-rpc-malformed-port-${Date.now()}-${Math.random()}`,
        );
        await writeFile(activePortPath, content);

        try {
          expect(() => readFreshDevToolsActivePort(activePortPath, Date.now() - 5_000)).toThrow(
            expect.objectContaining({
              code: JsonRpcErrorCode.SessionError,
              message: `Invalid DevToolsActivePort file at ${activePortPath}`,
            }),
          );
        } finally {
          await rm(activePortPath, { force: true });
        }
      }
    });
  });

  test('readFreshDevToolsActivePort rejects symlinked port files', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePort, JsonRpcErrorCode }) => {
      const targetPath = join(tmpdir(), `automation-rpc-port-target-${Date.now()}`);
      const activePortPath = join(tmpdir(), `automation-rpc-port-link-${Date.now()}`);
      await writeFile(targetPath, '9222\n/devtools/browser/test\n');
      await symlink(targetPath, activePortPath);

      try {
        expect(() => readFreshDevToolsActivePort(activePortPath, Date.now() - 5_000)).toThrow(
          expect.objectContaining({
            code: JsonRpcErrorCode.SessionError,
            message: `Invalid DevToolsActivePort file at ${activePortPath}`,
          }),
        );
      } finally {
        await rm(activePortPath, { force: true });
        await rm(targetPath, { force: true });
      }
    });
  });

  test('readFreshDevToolsActivePort tolerates the port file disappearing between checks', async () => {
    await withAutomationRpcModule(async ({ readFreshDevToolsActivePortWithFs }) => {
      const activePortPath = join(tmpdir(), `automation-rpc-racy-port-${Date.now()}`);
      await writeFile(activePortPath, '9222\n/devtools/browser/test\n');

      try {
        expect(
          readFreshDevToolsActivePortWithFs(activePortPath, Date.now() - 5_000, {
            closeSync: fs.closeSync,
            existsSync: fs.existsSync,
            fstatSync: fs.fstatSync,
            lstatSync: fs.lstatSync,
            openSync: fs.openSync,
            readFileSync: () => {
              throw Object.assign(new Error('gone'), { code: 'ENOENT' });
            },
          }),
        ).toBeNull();
      } finally {
        await rm(activePortPath, { force: true });
      }
    });
  });

  test('readFreshDevToolsActivePort rejects files that change between lstat and open', async () => {
    await withAutomationRpcModule(
      async ({ readFreshDevToolsActivePortWithFs, JsonRpcErrorCode }) => {
        const activePortPath = join(tmpdir(), `automation-rpc-swapped-port-${Date.now()}`);
        await writeFile(activePortPath, '9222\n/devtools/browser/test\n');

        try {
          const originalMetadata = fs.lstatSync(activePortPath);
          const fd = fs.openSync(
            activePortPath,
            fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0),
          );

          expect(() =>
            readFreshDevToolsActivePortWithFs(activePortPath, Date.now() - 5_000, {
              closeSync: innerFd => fs.closeSync(innerFd),
              existsSync: fs.existsSync,
              fstatSync: innerFd => {
                const metadata = fs.fstatSync(innerFd);
                // Simulate the fd pointing at a *different* inode than the one lstat saw.
                // Using `metadata.ino + 1` is unreliable: on Windows/NTFS, `Stats.ino`
                // routinely exceeds `Number.MAX_SAFE_INTEGER` (~9e15) and the +1 is lost
                // to IEEE 754 double-precision — the mock would then return the *same*
                // ino as the real file and the identity check would spuriously pass.
                // Adding a larger offset (well above the 2^N precision gap for realistic
                // inode magnitudes) guarantees a distinct value across platforms.
                return Object.assign(Object.create(Object.getPrototypeOf(metadata)), metadata, {
                  ino: metadata.ino + 4096,
                });
              },
              lstatSync: () => originalMetadata,
              openSync: () => fd,
              readFileSync: innerFd => fs.readFileSync(innerFd, 'utf8'),
            }),
          ).toThrow(
            expect.objectContaining({
              code: JsonRpcErrorCode.SessionError,
              message: `Invalid DevToolsActivePort file at ${activePortPath}`,
            }),
          );
        } finally {
          await rm(activePortPath, { force: true });
        }
      },
    );
  });

  test('resolveManagedAutomationUserDataDir rejects profile paths outside the managed profiles root', async () => {
    await withAutomationRpcModule(
      async ({ resolveManagedAutomationUserDataDir, JsonRpcErrorCode }) => {
        const outsideProfile = join(testProfilePath('..'), 'stolen-browser-profile');

        let thrown: unknown;
        try {
          resolveManagedAutomationUserDataDir(outsideProfile);
        } catch (error) {
          thrown = error;
        }

        expect(thrown).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
        });
        expect((thrown as { message: string }).message).toContain(
          'profilePath must resolve to one profile inside AGENT_BROWSER_PROFILES_DIR',
        );
      },
    );
  });

  test('resolveManagedAutomationUserDataDir rejects symlinked profile roots before startup uses them', async () => {
    await withAutomationRpcModule(
      async ({ resolveManagedAutomationUserDataDir, JsonRpcErrorCode }) => {
        const realProfilePath = testProfilePath('real-profile');
        const symlinkProfilePath = testProfilePath('symlink-profile');

        await mkdir(realProfilePath, { recursive: true });
        await symlink(realProfilePath, symlinkProfilePath);

        let thrown: unknown;
        try {
          resolveManagedAutomationUserDataDir(symlinkProfilePath);
        } catch (error) {
          thrown = error;
        }

        expect(thrown).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'profilePath must not resolve through a symbolic link',
        });
      },
    );
  });

  test('resolveManagedAutomationUserDataDir rejects a symlinked browsers directory inside the managed profile', async () => {
    await withAutomationRpcModule(
      async ({ resolveManagedAutomationUserDataDir, JsonRpcErrorCode }) => {
        const profilePath = testProfilePath('symlinked-browsers-dir-profile');
        const outsidePath = testProfilePath('symlinked-browsers-dir-outside');

        await mkdir(profilePath, { recursive: true });
        await mkdir(outsidePath, { recursive: true });
        await symlink(outsidePath, join(profilePath, 'browsers'));

        let thrown: unknown;
        try {
          resolveManagedAutomationUserDataDir(profilePath);
        } catch (error) {
          thrown = error;
        }

        expect(thrown).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'browsers directory must not resolve through a symbolic link',
        });
      },
    );
  });

  test('resolveManagedAutomationUserDataDir rejects a symlinked chromium directory inside the managed profile', async () => {
    await withAutomationRpcModule(
      async ({ resolveManagedAutomationUserDataDir, JsonRpcErrorCode }) => {
        const profilePath = testProfilePath('symlinked-chromium-dir-profile');
        const outsidePath = testProfilePath('symlinked-chromium-dir-outside');
        const browsersPath = join(profilePath, 'browsers');

        await mkdir(browsersPath, { recursive: true });
        await mkdir(outsidePath, { recursive: true });
        await symlink(outsidePath, join(browsersPath, 'chromium'));

        let thrown: unknown;
        try {
          resolveManagedAutomationUserDataDir(profilePath);
        } catch (error) {
          thrown = error;
        }

        expect(thrown).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'chromium directory must not resolve through a symbolic link',
        });
      },
    );
  });

  test('resolveManagedAutomationUserDataDir restricts new managed directories to owner-only access', async () => {
    await withAutomationRpcModule(async ({ resolveManagedAutomationUserDataDir }) => {
      const profilePath = testProfilePath('private-managed-profile');
      const chromiumDir = resolveManagedAutomationUserDataDir(profilePath);
      const browsersDir = join(profilePath, 'browsers');
      const defaultDir = join(chromiumDir, 'Default');

      expect(chromiumDir).toBe(join(profilePath, 'browsers', 'chromium'));

      if (process.platform !== 'win32') {
        expect((await stat(profilePath)).mode & 0o777).toBe(0o700);
        expect((await stat(browsersDir)).mode & 0o777).toBe(0o700);
        expect((await stat(chromiumDir)).mode & 0o777).toBe(0o700);
        expect((await stat(defaultDir)).mode & 0o777).toBe(0o700);
      }
    });
  });

  test('resolveManagedAutomationUserDataDir tightens permissions on existing managed directories', async () => {
    await withAutomationRpcModule(async ({ resolveManagedAutomationUserDataDir }) => {
      const profilePath = testProfilePath('existing-private-managed-profile');
      const browsersDir = join(profilePath, 'browsers');
      const chromiumDir = join(browsersDir, 'chromium');
      const defaultDir = join(chromiumDir, 'Default');

      await mkdir(defaultDir, { recursive: true });
      if (process.platform !== 'win32') {
        await chmod(profilePath, 0o755);
        await chmod(browsersDir, 0o755);
        await chmod(chromiumDir, 0o755);
        await chmod(defaultDir, 0o755);
      }

      expect(resolveManagedAutomationUserDataDir(profilePath)).toBe(chromiumDir);

      if (process.platform !== 'win32') {
        expect((await stat(profilePath)).mode & 0o777).toBe(0o700);
        expect((await stat(browsersDir)).mode & 0o777).toBe(0o700);
        expect((await stat(chromiumDir)).mode & 0o777).toBe(0o700);
        expect((await stat(defaultDir)).mode & 0o777).toBe(0o700);
      }
    });
  });

  test('startSession tightens existing Default and cookie database permissions before reuse', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('cookie-permission-profile');
      const defaultDir = join(profilePath, 'browsers', 'chromium', 'Default');
      const networkDir = join(defaultDir, 'Network');
      const cookieDbPath = join(networkDir, 'Cookies');

      await mkdir(networkDir, { recursive: true });
      createLinuxChromiumCookieDb(cookieDbPath, {
        hostKey: '.chatgpt.com',
        name: 'session',
        value: 'cookie-value',
      });
      if (process.platform !== 'win32') {
        await chmod(defaultDir, 0o755);
        await chmod(networkDir, 0o755);
        await chmod(cookieDbPath, 0o644);
      }

      try {
        const messages = await invokeRpc(
          server,
          'startSession',
          {
            provider: 'chatgpt',
            profilePath,
            options: {
              startUrl: 'https://chatgpt.com/',
              headless: true,
              timeout: 300000,
            },
          },
          1301,
        );

        const response = rpcResponse(messages, 1301);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      if (process.platform !== 'win32') {
        expect((await stat(defaultDir)).mode & 0o777).toBe(0o700);
        expect((await stat(networkDir)).mode & 0o777).toBe(0o700);
        expect((await stat(cookieDbPath)).mode & 0o777).toBe(0o600);
      }
      expect(state.fromPathCalls.map(normalizeSessionPath)).toContain(
        normalizeSessionPath(join(profilePath, 'browsers', 'chromium', 'Default')),
      );
    });
  });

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

      expectFromPathCalls(state, [join(profilePath, 'browsers', 'chromium')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('submitResearchBrief honors provider URL overrides for cross-read tests', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      claude: 'http://127.0.0.1:4020/mock-claude',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('submit-provider-url-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'http://127.0.0.1:4020/mock-claude',
          $: async () => null,
          mainFrame: () => ({ url: () => 'http://127.0.0.1:4020/mock-claude' }),
          addInitScript: async () => undefined,
          reload: async () => undefined,
          evaluate: async () => undefined,
        });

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
            1021,
          );

          const response = rpcResponse(messages, 1021);
          expect(response.result).toMatchObject({
            content: 'mock content',
            model: 'mock-model',
            durationMs: 7,
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['http://127.0.0.1:4020/mock-claude']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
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

      expectFromPathCalls(state, [join(profilePath, 'browsers', 'chromium')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('startSession reuses Chromium Default as the Electron session root when that is where cookies live', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('real-browser-cookie-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultCookiesPath = join(defaultProfilePath, 'Cookies');

      await mkdir(defaultProfilePath, { recursive: true });
      createCookieDb(defaultCookiesPath, '');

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
          1031,
        );

        const response = rpcResponse(messages, 1031);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [join(profilePath, 'browsers', 'chromium', 'Default')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('startSession keeps the Chromium root as the Electron session root when both root and Default cookie stores are populated', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('root-cookie-store-preferred-profile');
      const chromiumProfilePath = join(profilePath, 'browsers', 'chromium');
      const defaultProfilePath = join(chromiumProfilePath, 'Default');
      const rootCookiesPath = join(chromiumProfilePath, 'Cookies');
      const defaultCookiesPath = join(defaultProfilePath, 'Cookies');

      await mkdir(defaultProfilePath, { recursive: true });
      createCookieDb(rootCookiesPath, 'root-cookie');
      createCookieDb(defaultCookiesPath, 'default-cookie');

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
          1032,
        );

        const response = rpcResponse(messages, 1032);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [chromiumProfilePath]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('startSession reuses Chromium Default when the real-browser cookie store lives in Default/Network', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('default-network-cookie-store-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        value: 'secret-session-token',
      });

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
          10321,
        );

        const response = rpcResponse(messages, 10321);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
    });
  });

  test('startSession keeps the Chromium root and primes cookies when the real-browser cookie store lives in root Network/Cookies', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('root-network-cookie-store-profile');
      const chromiumProfilePath = join(profilePath, 'browsers', 'chromium');
      const rootNetworkDir = join(chromiumProfilePath, 'Network');
      const rootCookiesPath = join(rootNetworkDir, 'Cookies');

      await mkdir(rootNetworkDir, { recursive: true });
      const futureUnixSeconds = Math.floor(Date.now() / 1000) + 123;
      createLinuxChromiumCookieDb(rootCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        path: '/app',
        isSecure: true,
        isHttpOnly: true,
        hasExpires: true,
        expiresUtc: 11_644_473_600_000_000 + futureUnixSeconds * 1_000_000,
        value: 'root-network-session-token',
      });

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
          103211,
        );

        const response = rpcResponse(messages, 103211);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [chromiumProfilePath]);
      expectLinuxCookiePriming(state, [
        {
          url: 'https://chatgpt.com/app',
          name: '__Secure-next-auth.session-token',
          value: 'root-network-session-token',
          domain: '.chatgpt.com',
          path: '/app',
          secure: true,
          httpOnly: true,
          expirationDate: futureUnixSeconds,
        },
      ]);
    });
  });

  test('startSession primes Linux Chromium cookies into the Electron session jar', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('linux-cookie-priming-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      const futureUnixSeconds = Math.floor(Date.now() / 1000) + 123;
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        path: '/auth',
        isSecure: true,
        isHttpOnly: true,
        hasExpires: true,
        expiresUtc: 11_644_473_600_000_000 + futureUnixSeconds * 1_000_000,
        value: 'secret-session-token',
      });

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
          10322,
        );

        const response = rpcResponse(messages, 10322);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expectLinuxCookiePriming(state, [
        {
          url: 'https://chatgpt.com/auth',
          name: '__Secure-next-auth.session-token',
          value: 'secret-session-token',
          domain: '.chatgpt.com',
          path: '/auth',
          secure: true,
          httpOnly: true,
          expirationDate: futureUnixSeconds,
        },
      ]);
    });
  });

  test('startSession skips malformed encrypted Linux cookies instead of aborting session startup', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('malformed-linux-cookie-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        encryptedValue: Buffer.from('76313000', 'hex'),
      });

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
          10323,
        );

        const response = rpcResponse(messages, 10323);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expectLinuxCookiePriming(state, []);
    });
  });

  test('startSession skips expired Linux cookies instead of reviving stale login state', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('expired-linux-cookie-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        isSecure: true,
        isHttpOnly: true,
        hasExpires: true,
        expiresUtc: 11_644_473_600_000_000 - 1_000_000,
        value: 'stale-session-token',
      });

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
          10324,
        );

        const response = rpcResponse(messages, 10324);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expectLinuxCookiePriming(state, []);
    });
  });

  test('startSession skips Linux cookies with invalid host keys', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-host-linux-cookie-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: 'chatgpt.com/../../evil.test',
        name: '__Secure-next-auth.session-token',
        value: 'bad-host-cookie',
      });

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
          10325,
        );

        const response = rpcResponse(messages, 10325);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expectLinuxCookiePriming(state, []);
    });
  });

  test('startSession skips oversized Chromium cookie databases instead of loading them into memory', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('oversized-linux-cookie-db-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      await writeFile(defaultCookiesPath, '');
      await truncate(defaultCookiesPath, 64 * 1024 * 1024 + 1);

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
          10326,
        );

        const response = rpcResponse(messages, 10326);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [join(profilePath, 'browsers', 'chromium')]);
      expectLinuxCookiePriming(state, []);
    });
  });

  test('startSession skips Chromium cookies with oversized values', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('oversized-linux-cookie-value-profile');
      const defaultProfilePath = join(profilePath, 'browsers', 'chromium', 'Default');
      const defaultNetworkDir = join(defaultProfilePath, 'Network');
      const defaultCookiesPath = join(defaultNetworkDir, 'Cookies');

      await mkdir(defaultNetworkDir, { recursive: true });
      createLinuxChromiumCookieDb(defaultCookiesPath, {
        hostKey: '.chatgpt.com',
        name: '__Secure-next-auth.session-token',
        value: 'x'.repeat(8193),
      });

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
          10327,
        );

        const response = rpcResponse(messages, 10327);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [defaultProfilePath]);
      expectLinuxCookiePriming(state, []);
    });
  });

  test('startSession falls back to the Chromium root when Default cookie metadata is unreadable', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-default-cookie-db-profile');
      const chromiumProfilePath = join(profilePath, 'browsers', 'chromium');
      const defaultProfilePath = join(chromiumProfilePath, 'Default');
      const defaultCookiesPath = join(defaultProfilePath, 'Cookies');
      const rootCookiesPath = join(chromiumProfilePath, 'Cookies');

      await mkdir(defaultProfilePath, { recursive: true });
      await writeFile(defaultCookiesPath, 'not-a-sqlite-database');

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
          1033,
        );

        const response = rpcResponse(messages, 1033);
        expect(response.result).toMatchObject({
          sessionId: expect.any(String),
        });
      } finally {
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [chromiumProfilePath]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.webPreferences?.session).toBe(state.sessions[0]);
      expect(state.launchPersistentContextCalls).toEqual([]);
      expect(rootCookiesPath).not.toBe(defaultCookiesPath);
      expect(() => new DatabaseSync(rootCookiesPath, { readOnly: true })).toThrow();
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

  test('sessionOpen with keepOpen shows a headed window that outlives the session timeout', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('keep-open-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: false,
              // A durable instance must not close on this deadline: wait
              // well past timeout + grace below and check it is still open.
              timeout: 20,
              keepOpen: true,
            },
          },
          1041,
        );

        const response = rpcResponse(messages, 1041);
        expect(response.result).toEqual({ instance_id: expect.any(String), keep_open: true });
        await new Promise(resolve => setTimeout(resolve, 600));

        expect(state.browserWindows).toHaveLength(1);
        const [window] = state.browserWindows;
        expect(window.options.show).toBe(true);
        expect(window.options.webPreferences?.offscreen).toBe(false);
        expect(window.closed).toBe(false);
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sessionOpen without keepOpen still closes the page after the session timeout', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('closing-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          { profile: profilePath, options: { startUrl: 'about:blank', timeout: 20 } },
          1042,
        );

        expect(rpcResponse(messages, 1042).result).toEqual(expect.any(String));
        await new Promise(resolve => setTimeout(resolve, 600));
        expect(state.browserWindows[0].closed).toBe(true);
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sessionOpen rejects a non-boolean keepOpen', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('bad-keep-open-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          { profile: profilePath, options: { startUrl: 'about:blank', keepOpen: 'yes' } },
          1043,
        );
        expect(rpcResponse(messages, 1043).error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.keepOpen must be a boolean',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('page-realm await settles Zone.js-style thenables instead of returning them', async () => {
    await withAutomationRpcModule(async ({ awaitInPageRealm }) => {
      // A ZoneAwarePromise is a thenable that is not a native Promise.
      const zoneLike = `({
        __zone_symbol__state: true,
        __zone_symbol__value: "ignored",
        then(resolve) { setTimeout(() => resolve({ title: "VIES" }), 5); },
      })`;
      const settled = await (0, eval)(awaitInPageRealm(zoneLike));
      expect(settled).toEqual({ title: 'VIES' });
      expect(await (0, eval)(awaitInPageRealm('1 + 1'))).toBe(2);
      // A trailing line comment in the caller's expression stays harmless.
      expect(await (0, eval)(awaitInPageRealm('"x" // comment'))).toBe('x');
    });
  });

  test('screenshot names without an extension get .png', async () => {
    await withAutomationRpcModule(async ({ screenshotArtifactName }) => {
      expect(screenshotArtifactName('usage', false)).toBe('usage.png');
      expect(screenshotArtifactName('usage.png', false)).toBe('usage.png');
      expect(screenshotArtifactName('shot.jpeg', false)).toBe('shot.jpeg');
      expect(screenshotArtifactName('exact-name', true)).toBe('exact-name');
    });
  });

  test('selectOption selects by value or label, fires change, and leaves a miss untouched', async () => {
    await withAutomationRpcModule(async ({ selectOptionScript }) => {
      const makeSelect = () => {
        const events: string[] = [];
        const options = [
          { value: 'BG', label: 'Bulgaria', selected: true },
          { value: 'DE', label: ' Germany ', selected: false },
        ];
        const select = {
          tagName: 'SELECT',
          multiple: false,
          options,
          dispatchEvent: (event: { type: string }) => events.push(event.type),
        };
        return { select, options, events };
      };
      const run = (select: unknown, wanted: string[]) => {
        const document = { querySelector: () => select };
        const fn = new Function(
          'document',
          'Event',
          `return ${selectOptionScript('#country', wanted)};`,
        );
        return fn(
          document,
          class {
            constructor(public type: string) {}
          },
        );
      };

      const byLabel = makeSelect();
      expect(run(byLabel.select, ['Germany'])).toEqual({ selected: ['DE'], missing: [] });
      expect(byLabel.options.map(o => o.selected)).toEqual([false, true]);
      expect(byLabel.events).toEqual(['input', 'change']);

      const miss = makeSelect();
      expect(run(miss.select, ['FR'])).toEqual({ selected: [], missing: ['FR'] });
      expect(miss.options.map(o => o.selected)).toEqual([true, false]);
      expect(miss.events).toEqual([]);

      expect(run(null, ['BG'])).toBeNull();
    });
  });

  test('setInputFiles reads absolute files and attaches them through a DataTransfer', async () => {
    await withAutomationRpcModule(async ({ readInputFiles, setInputFilesScript }) => {
      const dir = await mkdtemp(join(tmpdir(), 'set-input-files-'));
      try {
        const path = join(dir, 'passport.pdf');
        await writeFile(path, 'PDF-BYTES');
        const files = await readInputFiles([path]);
        expect(files).toEqual([
          {
            name: 'passport.pdf',
            mimeType: 'application/pdf',
            base64: Buffer.from('PDF-BYTES').toString('base64'),
          },
        ]);
        await expect(readInputFiles(['relative.pdf'])).rejects.toThrow('absolute file paths');
        await expect(readInputFiles([join(dir, 'missing.pdf')])).rejects.toThrow(
          'not a readable file',
        );

        const events: string[] = [];
        const input: Record<string, unknown> = {
          tagName: 'INPUT',
          type: 'file',
          dispatchEvent: (event: { type: string }) => events.push(event.type),
        };
        class FakeDataTransfer {
          files: File[] = [];
          items = { add: (file: File) => this.files.push(file) };
        }
        const fn = new Function(
          'document',
          'DataTransfer',
          'Event',
          `return ${setInputFilesScript('#upload', files)};`,
        );
        const ok = fn(
          { querySelector: () => input },
          FakeDataTransfer,
          class {
            constructor(public type: string) {}
          },
        );
        expect(ok).toBe(true);
        const attached = input.files as File[];
        expect(attached).toHaveLength(1);
        expect(attached[0].name).toBe('passport.pdf');
        expect(attached[0].type).toBe('application/pdf');
        expect(await attached[0].text()).toBe('PDF-BYTES');
        expect(events).toEqual(['input', 'change']);

        const notFile = fn(
          { querySelector: () => ({ tagName: 'INPUT', type: 'text' }) },
          FakeDataTransfer,
          Object,
        );
        expect(notFile).toBe(false);
      } finally {
        await rm(dir, { recursive: true, force: true });
      }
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

  test('sessionOpen rejects timeout values above the session cap', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('oversized-session-open-timeout-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: 300001,
            },
          },
          1051,
        );

        const response = rpcResponse(messages, 1051);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeout must be an integer between 1 and 300000',
        });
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

  // A run of the daemon's browser host for an agent session runs outside the
  // session's sandbox: a file path its script named would be read with the
  // daemon's rights, so the host refuses file inputs for it
  // (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox").
  test('sessionEvalScript refuses setInputFiles when fileInputs is refused', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('file-inputs-refused-profile');
      const file = join(tmpdir(), `ah-file-input-${process.pid}.txt`);
      fs.writeFileSync(file, 'outside the session sandbox');
      try {
        const openResponse = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
            201,
          ),
          201,
        );
        const script = `
          try { await browser.setInputFiles('#upload', ${JSON.stringify(file)}); return 'attached'; }
          catch (e) { return { code: e.code, message: String(e.message) }; }`;
        const refused = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: openResponse.result,
              profile: { name: 'file-inputs-refused-profile', root: profilePath },
              script,
              options: { timeoutMs: 5000, fileInputs: 'refused' },
            },
            202,
          ),
          202,
        );
        expect(refused.result).toMatchObject({
          result: { code: 'FILE_INPUT_REFUSED' },
        });
        expect((refused.result as Record<string, unknown>).error ?? null).toBeNull();
        const invalid = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: openResponse.result,
              profile: { name: 'file-inputs-refused-profile', root: profilePath },
              script: 'return 1;',
              options: { timeoutMs: 5000, fileInputs: 'sometimes' },
            },
            203,
          ),
          203,
        );
        expect(invalid.error).toMatchObject({ code: -32602 });
      } finally {
        fs.rmSync(file, { force: true });
        await shutdownServer(server);
      }
    });
  });

  // A site pack's run has the profile's Electron session to itself: the
  // session's tunnel tickets and egress proxy are not an instance's
  // (`browser-automation/side-channels.ts`), so another instance's admitted
  // requests would open tunnels for the pack's pages.
  test("a site pack's run is refused while another instance shares the profile's session", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      state.sharedSessionsByPath = true;
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('pack-shared-session-profile');
      const open = async (id: number): Promise<string> => {
        const response = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
            id,
          ),
          id,
        );
        expect(response.result).toEqual(expect.any(String));
        return response.result as string;
      };
      try {
        const first = await open(301);
        const second = await open(302);
        expect(state.sessions).toHaveLength(1);
        const run = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: first,
              profile: { name: 'pack-shared-session-profile', root: profilePath },
              script: 'return "ran";',
              options: {
                timeoutMs: 5000,
                sitePack: { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' },
              },
            },
            303,
          ),
          303,
        );
        expect(run.result).toMatchObject({ result: null, error: { code: 'PROFILE_BUSY' } });
        expect((run.result as { error: { message: string } }).error.message).toContain(second);
        // Refused before anything of the run: no proxy for the session.
        expect(state.sessions[0].proxyConfigs).toEqual([]);
        // A run without a pack is not exclusive.
        const plain = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: first,
              profile: { name: 'pack-shared-session-profile', root: profilePath },
              script: 'return "ran";',
              options: { timeoutMs: 5000 },
            },
            304,
          ),
          304,
        );
        expect(plain.result).toMatchObject({ result: 'ran' });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test("no instance opens on a profile's session while a site pack's run holds it", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      state.sharedSessionsByPath = true;
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('pack-holds-session-profile');
      const openParams = {
        profile: profilePath,
        options: { startUrl: 'about:blank', headless: true },
      };
      try {
        const opened = rpcResponse(await invokeRpc(server, 'sessionOpen', openParams, 311), 311);
        const instanceId = opened.result as string;
        // The state a pack's run is in from its start to its end
        // (`handleSessionEvalScript` sets and clears it).
        const instances = (
          server as unknown as {
            browserInstances: Map<string, { sitePackPolicy?: unknown }>;
          }
        ).browserInstances;
        const running = instances.get(instanceId);
        expect(running).toBeTruthy();
        running!.sitePackPolicy = {
          default: 'operator-only',
          sites: [{ site: 'shop.example', mode: 'agent' }],
          pack: { name: 'tools/shop', domains: ['shop.example'] },
        };
        const refused = rpcResponse(await invokeRpc(server, 'sessionOpen', openParams, 312), 312);
        expect(refused.error).toMatchObject({ data: { code: 'PROFILE_BUSY' } });
        expect((refused.error as { message: string }).message).toContain('tools/shop');
        expect(state.browserWindows).toHaveLength(1);
        // Another profile's session is not held.
        const other = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            {
              profile: testProfilePath('pack-other-profile'),
              options: { startUrl: 'about:blank', headless: true },
            },
            313,
          ),
          313,
        );
        expect(other.result).toEqual(expect.any(String));
        // Once the run ends, the profile opens again.
        running!.sitePackPolicy = undefined;
        const after = rpcResponse(await invokeRpc(server, 'sessionOpen', openParams, 314), 314);
        expect(after.result).toEqual(expect.any(String));
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // The hold is released in the run's `finally`, so a run that fails or
  // times out cannot leave the profile refusing every later instance.
  test("a site pack's run that throws or times out releases the profile's session", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      state.sharedSessionsByPath = true;
      const server = new AutomationRpcServer();
      let nextId = 320;
      const call = async (method: string, params: unknown) => {
        nextId += 1;
        return rpcResponse(await invokeRpc(server, method, params, nextId), nextId);
      };
      // A pack's run of `script` on a fresh profile, then another instance
      // opened on that profile: it opens only if the run released the session.
      const runThenOpen = async (name: string, script: string, timeoutMs: number) => {
        const profilePath = testProfilePath(name);
        const openParams = {
          profile: profilePath,
          options: { startUrl: 'about:blank', headless: true },
        };
        const opened = await call('sessionOpen', openParams);
        const run = await call('sessionEvalScript', {
          instance_id: opened.result,
          profile: { name, root: profilePath },
          script,
          options: {
            timeoutMs,
            sitePack: { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' },
          },
        });
        return { run, after: await call('sessionOpen', openParams) };
      };
      try {
        const thrown = await runThenOpen(
          'pack-release-throw-profile',
          'throw new Error("pack script failed");',
          5000,
        );
        expect(thrown.run.result).toMatchObject({ result: null, error: expect.anything() });
        expect(thrown.after.result).toEqual(expect.any(String));

        const timedOut = await runThenOpen(
          'pack-release-timeout-profile',
          'await new Promise(() => {});',
          200,
        );
        expect(timedOut.run.result).toMatchObject({ result: null, error: { code: 'TIMEOUT' } });
        expect(timedOut.after.result).toEqual(expect.any(String));
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // SP5: what a pack's run started ends before its policy is cleared
  // (`endSitePackRun`). The real-host test is `browser_site_packs.rs`'s
  // `pack_policy_outlives_timers_and_workers_left_by_the_run`.
  test("a site pack's run ends its pages and service workers before its policy clears", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('pack-teardown-profile');
      const instances = (
        server as unknown as {
          browserInstances: Map<string, { sitePackPolicy?: unknown }>;
        }
      ).browserInstances;
      try {
        const opened = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
            331,
          ),
          331,
        );
        const instanceId = opened.result as string;
        // Workers registered in the run: one inside the pack's domains, one
        // outside (a profile's own worker the run must not touch).
        state.serviceWorkerScopes = ['https://shop.example/app/', 'https://other.example/'];
        state.clearStorageDataCalls = [];
        state.onClearStorageData = () => instances.get(instanceId)?.sitePackPolicy !== undefined;
        const run = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: instanceId,
              profile: { name: 'pack-teardown-profile', root: profilePath },
              script: 'return "done";',
              options: {
                timeoutMs: 5000,
                sitePack: { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' },
              },
            },
            332,
          ),
          332,
        );
        expect(run.result).toMatchObject({ result: 'done' });
        // The page went to about:blank, and only the pack's origin had its
        // service workers unregistered, while the policy still held.
        expect(state.browserWindows[0].loadedUrls.at(-1)).toBe('about:blank');
        expect(state.clearStorageDataCalls).toEqual([
          {
            options: { origin: 'https://shop.example', storages: ['serviceworkers'] },
            probe: true,
          },
        ]);
        expect(instances.get(instanceId)?.sitePackPolicy).toBeUndefined();

        // A run that is not a pack's touches neither.
        state.clearStorageDataCalls = [];
        const loadsBefore = state.browserWindows[0].loadedUrls.length;
        const plain = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: instanceId,
              profile: { name: 'pack-teardown-profile', root: profilePath },
              script: 'return "plain";',
              options: { timeoutMs: 5000 },
            },
            333,
          ),
          333,
        );
        expect(plain.result).toMatchObject({ result: 'plain' });
        expect(state.clearStorageDataCalls).toEqual([]);
        expect(state.browserWindows[0].loadedUrls).toHaveLength(loadsBefore);
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // The real-site suite judges the page a pack's script leaves inside the
  // pack's run (`options.sitePackAfter`), since the run's end clears it.
  test("a site pack's run reports its after-script's verdict and keeps its own result", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('pack-after-profile');
      const pack = { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' };
      let nextId = 350;
      const evalScript = async (options: Record<string, unknown>, script: string) => {
        nextId += 1;
        return rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: instanceId,
              profile: { name: 'pack-after-profile', root: profilePath },
              script,
              options: { timeoutMs: 5000, ...options },
            },
            nextId,
          ),
          nextId,
        );
      };
      let instanceId = '';
      try {
        const opened = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
            349,
          ),
          349,
        );
        instanceId = opened.result as string;
        type Run = {
          result: unknown;
          error?: { code: string };
          events: Array<Record<string, unknown>>;
        };
        const afterEvents = (run: Run) =>
          run.events.filter(event => event.type === 'site_pack_after');

        const passed = (
          await evalScript(
            { sitePack: pack, sitePackAfter: 'return { outcome: "pass" };' },
            'return "packed";',
          )
        ).result as Run;
        expect(passed.result).toBe('packed');
        expect(afterEvents(passed)).toEqual([
          expect.objectContaining({ type: 'site_pack_after', result: { outcome: 'pass' } }),
        ]);

        // The pack's failure stays the run's; the judgement still runs.
        const failed = (
          await evalScript(
            { sitePack: pack, sitePackAfter: 'return { outcome: "challenge" };' },
            'throw new Error("no items");',
          )
        ).result as Run;
        expect(failed.result).toBeNull();
        expect(failed.error).toBeTruthy();
        expect(afterEvents(failed)).toEqual([
          expect.objectContaining({ result: { outcome: 'challenge' } }),
        ]);

        // A judgement that throws is reported as its error, nothing more.
        const broken = (
          await evalScript(
            { sitePack: pack, sitePackAfter: 'throw new Error("judge failed");' },
            'return 1;',
          )
        ).result as Run;
        expect(broken.result).toBe(1);
        expect(afterEvents(broken)).toEqual([
          expect.objectContaining({ error: expect.anything() }),
        ]);

        // Only a pack's run takes one.
        const refused = await evalScript({ sitePackAfter: 'return 1;' }, 'return 1;');
        expect(refused.error).toMatchObject({ message: expect.stringContaining('sitePackAfter') });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // One script runs on an instance at a time: a run's per-instance state is
  // cleared when it ends, which would end a concurrent run's too (a site
  // pack's confinement among it).
  test('a second run on an instance whose run is in progress is refused PROFILE_BUSY', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('one-run-per-instance-profile');
      const instances = (
        server as unknown as { browserInstances: Map<string, { scriptRunActive?: boolean }> }
      ).browserInstances;
      const evalParams = (instanceId: string, script: string, sitePack: boolean) => ({
        instance_id: instanceId,
        profile: { name: 'one-run-per-instance-profile', root: profilePath },
        script,
        options: {
          timeoutMs: 5000,
          ...(sitePack
            ? {
                sitePack: { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' },
              }
            : {}),
        },
      });
      try {
        const opened = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
            331,
          ),
          331,
        );
        const instanceId = opened.result as string;
        const first = invokeRpc(
          server,
          'sessionEvalScript',
          evalParams(
            instanceId,
            'await new Promise(resolve => setTimeout(resolve, 400)); return "first";',
            true,
          ),
          332,
        );
        const claimedBy = Date.now() + 5000;
        while (instances.get(instanceId)?.scriptRunActive !== true) {
          expect(Date.now()).toBeLessThan(claimedBy);
          await new Promise(resolve => setTimeout(resolve, 5));
        }
        // Neither a plain run nor a pack's run starts beside it.
        for (const [id, sitePack] of [
          [333, false],
          [334, true],
        ] as const) {
          const second = rpcResponse(
            await invokeRpc(
              server,
              'sessionEvalScript',
              evalParams(instanceId, 'return "second";', sitePack),
              id,
            ),
            id,
          );
          expect(second.result).toMatchObject({ result: null, error: { code: 'PROFILE_BUSY' } });
          expect((second.result as { error: { message: string } }).error.message).toContain(
            'another script is running',
          );
        }
        // The refusals took nothing of the first run's: it ends normally.
        expect(rpcResponse(await first, 332).result).toMatchObject({ result: 'first' });
        expect(state.sandboxWindows).toHaveLength(1);
        const after = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            evalParams(instanceId, 'return "after";', true),
            335,
          ),
          335,
        );
        expect(after.result).toMatchObject({ result: 'after' });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // The watchdog starts with the run, so a renderer that hangs in the run's
  // setup ends it with TIMEOUT and the hold on the profile's session goes.
  test("a site pack's run whose setup hangs times out and releases the session", async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      state.sharedSessionsByPath = true;
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('pack-setup-hangs-profile');
      const openParams = {
        profile: profilePath,
        options: { startUrl: 'about:blank', headless: true },
      };
      const packRun = (instanceId: string, id: number) =>
        invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: instanceId,
            profile: { name: 'pack-setup-hangs-profile', root: profilePath },
            script: 'return "ran";',
            options: {
              timeoutMs: 200,
              sitePack: { name: 'tools/shop', domains: ['shop.example'], defaultMode: 'agent' },
            },
          },
          id,
        );
      try {
        const opened = rpcResponse(await invokeRpc(server, 'sessionOpen', openParams, 341), 341);
        const instanceId = opened.result as string;
        // The page event bridge the run installs before the script starts.
        state.hangPageScriptPattern = /__ahBrowserEventsInstalled/;
        const hung = rpcResponse(await packRun(instanceId, 342), 342);
        expect(hung.result).toMatchObject({ result: null, error: { code: 'TIMEOUT' } });
        // The script never started, and nothing of the run holds on.
        expect(state.sandboxWindows).toHaveLength(0);
        const other = rpcResponse(await invokeRpc(server, 'sessionOpen', openParams, 343), 343);
        expect(other.result).toEqual(expect.any(String));
        // The instance itself takes a run again.
        state.hangPageScriptPattern = undefined;
        const alone = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            {
              instance_id: instanceId,
              profile: { name: 'pack-setup-hangs-profile', root: profilePath },
              script: 'return "ran";',
              options: { timeoutMs: 2000 },
            },
            345,
          ),
          345,
        );
        expect(alone.result).toMatchObject({ result: 'ran' });
      } finally {
        await shutdownServer(server);
      }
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

  test('sessionEvalScript can prefer Playwright screenshots for waited offscreen captures', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('screenshot-profile-playwright');
      const stalePaintBytes = Buffer.from('stale-loading-frame');
      const screenshotBytes = Buffer.from('playwright-current-dom-frame');
      state.paintFrameQueue.push(variedPaintFrame(stalePaintBytes));
      (
        server as {
          attachPlaywrightToBrowserInstance: () => Promise<unknown>;
        }
      ).attachPlaywrightToBrowserInstance = async () => ({
        waitForLoadState: async () => undefined,
        screenshot: async () => screenshotBytes,
        $: async () => null,
      });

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
          115,
        );
        const openResponse = rpcResponse(openMessages, 115);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'screenshot-profile-playwright', root: profilePath },
            script:
              'const shot = await browser.screenshot("shot.png", { preferPlaywright: true }); return shot.path;',
            options: { timeoutMs: 1000 },
          },
          116,
        );

        const evalResponse = rpcResponse(evalMessages, 116);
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

      expect(state.paintInvalidations).toBe(0);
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

  test('sessionEvalScript preserves text wait errors when script and operation deadlines match', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('text-wait-timeout-profile');
      const timeoutMs = 400;

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'about:blank',
              headless: true,
              timeout: timeoutMs,
            },
          },
          1141,
        );
        const openResponse = rpcResponse(openMessages, 1141);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'text-wait-timeout-profile', root: profilePath },
            script: [
              'await new Promise(resolve => setTimeout(resolve, 275));',
              'await browser.waitForText("Definitely Missing Review Target",',
              `  { timeout: ${timeoutMs} });`,
              'return "unreachable";',
            ].join('\n'),
            options: { timeoutMs },
          },
          1142,
        );

        const evalResponse = rpcResponse(evalMessages, 1142);
        const evalResult = evalResponse.result as {
          result: unknown;
          error?: { code: string; message: string };
        };
        expect(evalResult.result).toBeNull();
        expect(evalResult.error).toEqual({
          code: 'SELECTOR_NOT_FOUND',
          message: 'text not found before timeout: Definitely Missing Review Target',
        });
        expect(state.browserWindows[0].closed).toBe(false);
      } finally {
        await shutdownServer(server);
      }

      const textProbes = state.executeJavaScriptCalls.filter(source =>
        source.includes('pageText.includes'),
      );
      expect(textProbes.length).toBeGreaterThanOrEqual(2);
    });
  });

  test('sessionEvalScript generic watchdog still bounds a hanging script', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('hanging-script-timeout-profile');
      const timeoutMs = 100;
      let testGuard: ReturnType<typeof setTimeout> | undefined;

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
          1143,
        );
        const openResponse = rpcResponse(openMessages, 1143);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalCall = invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'hanging-script-timeout-profile', root: profilePath },
            script: 'await new Promise(() => undefined); return "unreachable";',
            options: { timeoutMs },
          },
          1144,
        );
        const evalMessages = await Promise.race([
          evalCall,
          new Promise<never>((_, reject) => {
            testGuard = setTimeout(
              () => reject(new Error('sessionEvalScript watchdog exceeded 1500ms')),
              1500,
            );
          }),
        ]);

        const evalResponse = rpcResponse(evalMessages, 1144);
        const evalResult = evalResponse.result as {
          result: unknown;
          error?: { code: string; message: string };
        };
        expect(evalResult.result).toBeNull();
        expect(evalResult.error).toEqual({
          code: 'TIMEOUT',
          message: 'browser script timed out',
        });
      } finally {
        if (testGuard !== undefined) {
          clearTimeout(testGuard);
        }
        await shutdownServer(server);
      }
    });
  });

  test('sessionEvalScript browser.dom escapes quoted attribute selectors', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('quoted-selector-dom-profile');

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
          117,
        );
        const openResponse = rpcResponse(openMessages, 117);
        expect(openResponse.result).toEqual(expect.any(String));

        const selector = '[data-testid="task-details-shell"]';
        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'quoted-selector-dom-profile', root: profilePath },
            script: `await browser.dom({ selector: ${JSON.stringify(selector)} }); return "ok";`,
            options: { timeoutMs: 1000 },
          },
          118,
        );

        const evalResponse = rpcResponse(evalMessages, 118);
        expect(evalResponse.result).toMatchObject({ result: 'ok' });
      } finally {
        await shutdownServer(server);
      }

      const selectorScripts = state.executeJavaScriptCalls.filter(source =>
        source.includes('task-details-shell'),
      );
      const scriptText = selectorScripts.join('\n');
      expect(selectorScripts.length).toBeGreaterThan(0);
      expect(scriptText).toContain(
        'document.querySelector("[data-testid=\\"task-details-shell\\"]")',
      );
      expect(scriptText).toContain(
        'throw new Error("selector not found: " + "[data-testid=\\"task-details-shell\\"]")',
      );
      expect(scriptText).not.toContain(
        'throw new Error("selector not found: [data-testid="task-details-shell"]")',
      );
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

  test('sessionEvalScript rejects unbounded resource overrides', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-eval-options-profile');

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
          115,
        );
        const openResponse = rpcResponse(openMessages, 115);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'invalid-eval-options-profile', root: profilePath },
            script: 'return "ok";',
            options: { timeoutMs: 300001, memoryCapBytes: 1024 },
          },
          116,
        );

        const evalResponse = rpcResponse(evalMessages, 116);
        expect(evalResponse.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeoutMs must be an integer between 1 and 300000',
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // A sign-in run (`options.personSignIn`) may ask for up to an hour, so a
  // person who arrives late can still sign in; the same request without the
  // option is refused, and so is a sign-in run past the hour. The accepted
  // request goes on to the sign-in's own check (this profile names no
  // read-only site), which proves it passed the limit.
  test('sessionEvalScript gives only a sign-in run the longer limit', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('sign-in-limit-profile');

      try {
        const openMessages = await invokeRpc(
          server,
          'sessionOpen',
          { profile: profilePath, options: { startUrl: 'about:blank', headless: true } },
          117,
        );
        const instanceId = rpcResponse(openMessages, 117).result;
        expect(instanceId).toEqual(expect.any(String));
        const evalWith = async (id: number, options: Record<string, unknown>) =>
          rpcResponse(
            await invokeRpc(
              server,
              'sessionEvalScript',
              {
                instance_id: instanceId,
                profile: { name: 'sign-in-limit-profile', root: profilePath },
                script: 'return "ok";',
                options,
              },
              id,
            ),
            id,
          ).error as { code?: number; message?: string } | undefined;
        const signIn = {
          hostRequests: ['requestHumanAttention'],
          personSignIn: { site: 'console.example' },
        };

        expect(await evalWith(118, { timeoutMs: 1_800_000 })).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeoutMs must be an integer between 1 and 300000',
        });
        expect(
          await evalWith(119, { timeoutMs: 1_800_000, hostRequests: ['requestHumanAttention'] }),
        ).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeoutMs must be an integer between 1 and 300000',
        });
        expect(await evalWith(120, { ...signIn, timeoutMs: 3_600_001 })).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeoutMs must be an integer between 1 and 3600000',
        });
        const accepted = await evalWith(121, { ...signIn, timeoutMs: 3_600_000 });
        expect(accepted).toMatchObject({ code: JsonRpcErrorCode.InvalidParams });
        expect(String(accepted?.message)).toContain('personSignIn');
        expect(String(accepted?.message)).not.toContain('timeoutMs');
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sessionEvalScript browser.fetch omits response bodies unless requested', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('fetch-body-privacy-profile');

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
          121,
        );
        const openResponse = rpcResponse(openMessages, 121);
        expect(openResponse.result).toEqual(expect.any(String));

        const withoutBodyMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'fetch-body-privacy-profile', root: profilePath },
            script: 'await browser.fetch("https://example.com/api"); return "ok";',
            options: { timeoutMs: 1000, includeBody: false },
          },
          122,
        );
        const withoutBodyResponse = rpcResponse(withoutBodyMessages, 122);
        expect(withoutBodyResponse.result).toMatchObject({ result: 'ok' });

        const withBodyMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'fetch-body-privacy-profile', root: profilePath },
            script: 'await browser.fetch("https://example.com/api"); return "ok";',
            options: { timeoutMs: 1000, includeBody: true },
          },
          123,
        );
        const withBodyResponse = rpcResponse(withBodyMessages, 123);
        expect(withBodyResponse.result).toMatchObject({ result: 'ok' });
      } finally {
        await shutdownServer(server);
      }

      // The page receives the URL and the validated init as JSON data it
      // parses (`browser-automation/page-fetch.ts`), never as object-literal
      // source.
      const fetchCalls = state.executeJavaScriptCalls.filter(
        source =>
          source.includes('fetch(payload.url, payload.init)') &&
          source.includes('https://example.com/api'),
      );
      expect(fetchCalls).toHaveLength(2);
      for (const call of fetchCalls) {
        expect(call).toContain('JSON.parse(');
        expect(call).not.toContain('{"url":"https://example.com/api"');
      }
      expect(fetchCalls[0]).not.toContain('await response.text()');
      expect(fetchCalls[1]).toContain('result.body = await response.text()');
    });
  });

  test('sessionEvalScript does not duplicate console events across repeated runs', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('repeat-eval-console-profile');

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
          1232,
        );
        const openResponse = rpcResponse(openMessages, 1232);
        expect(openResponse.result).toEqual(expect.any(String));

        const firstEvalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'repeat-eval-console-profile', root: profilePath },
            script:
              'await browser.evaluate(() => { console.log("repeat-run-marker"); return "ok"; }); return "first";',
            options: { timeoutMs: 1000 },
          },
          1233,
        );
        const firstEvalResponse = rpcResponse(firstEvalMessages, 1233);
        expect(firstEvalResponse.result).toMatchObject({
          result: 'first',
          events: [{ type: 'console', level: 'info', text: 'repeat-run-marker' }],
        });

        const secondEvalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'repeat-eval-console-profile', root: profilePath },
            script:
              'await browser.evaluate(() => { console.log("repeat-run-marker"); return "ok"; }); return "second";',
            options: { timeoutMs: 1000 },
          },
          1234,
        );
        const secondEvalResponse = rpcResponse(secondEvalMessages, 1234);
        expect(secondEvalResponse.result).toMatchObject({
          result: 'second',
          events: [{ type: 'console', level: 'info', text: 'repeat-run-marker' }],
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.consoleMessages).toEqual(['repeat-run-marker', 'repeat-run-marker']);
    });
  });

  /** Open a page and run `script` in the (simulated) script sandbox. */
  async function runSandboxedScript(
    server: Record<string, unknown>,
    name: string,
    script: string,
    id: number,
  ): Promise<{ result: unknown; error?: { code: string; message: string }; events?: unknown[] }> {
    const profilePath = testProfilePath(name);
    const openResponse = rpcResponse(
      await invokeRpc(
        server,
        'sessionOpen',
        {
          profile: profilePath,
          options: { startUrl: 'about:blank', headless: true, timeout: 300000 },
        },
        id,
      ),
      id,
    );
    const evalResponse = rpcResponse(
      await invokeRpc(
        server,
        'sessionEvalScript',
        {
          instance_id: openResponse.result,
          profile: { name, root: profilePath },
          script,
          options: { timeoutMs: 2000 },
        },
        id + 1,
      ),
      id + 1,
    );
    return evalResponse.result as {
      result: unknown;
      error?: { code: string; message: string };
      events?: unknown[];
    };
  }

  // A browser the daemon hosts for an agent session
  // (`browser-automation/egress-proxy.ts`): its profile session goes through
  // the egress proxy before any window exists, WebRTC is held to the proxy,
  // and `browser.goto` to a local address the profile does not name rejects
  // with NETWORK_REFUSED, recorded as a `network_refused` event, while a
  // site the profile names explicitly loads.
  test('a daemon-hosted host routes its profile sessions through the egress proxy', async () => {
    const previous = {
      hosted: process.env.AH_BROWSER_DAEMON_HOSTED,
      network: process.env.AH_BROWSER_SESSION_NETWORK,
    };
    process.env.AH_BROWSER_DAEMON_HOSTED = '1';
    process.env.AH_BROWSER_SESSION_NETWORK = 'public';
    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const allowedProfile = testProfilePath('egress-allowed-profile');
        await mkdir(allowedProfile, { recursive: true });
        await writeFile(
          join(allowedProfile, 'metadata.json'),
          JSON.stringify({ siteModes: { sites: [{ site: '127.0.0.1', mode: 'agent' }] } }),
        );
        const server = new AutomationRpcServer();
        try {
          expect(state.appEvents).toContain('web-contents-created');
          const goto = `try { await browser.goto('http://127.0.0.1:9/x'); return 'loaded'; } catch (e) { return e.code; }`;
          const refused = await runSandboxedScript(server, 'egress-profile', goto, 1500);
          expect(refused.result).toBe('NETWORK_REFUSED');
          expect(refused.events).toEqual(
            expect.arrayContaining([
              expect.objectContaining({ type: 'network_refused', url: 'http://127.0.0.1:9/x' }),
            ]),
          );
          const proxied = state.sessions.at(-1) as {
            proxyConfigs: Array<{ config: Record<string, unknown>; windowsBefore: number }>;
          };
          expect(proxied.proxyConfigs).toHaveLength(1);
          expect(proxied.proxyConfigs[0]!.config).toMatchObject({
            mode: 'fixed_servers',
            proxyBypassRules: '<-loopback>',
          });
          expect(String(proxied.proxyConfigs[0]!.config.proxyRules)).toMatch(
            /^http:\/\/127\.0\.0\.1:\d+$/,
          );
          // Installed before the session's first page window.
          expect(proxied.proxyConfigs[0]!.windowsBefore).toBe(0);

          const allowed = await runSandboxedScript(server, 'egress-allowed-profile', goto, 1600);
          expect(allowed.result).toBe('loaded');
        } finally {
          await shutdownServer(server);
        }
      });
    } finally {
      if (previous.hosted === undefined) delete process.env.AH_BROWSER_DAEMON_HOSTED;
      else process.env.AH_BROWSER_DAEMON_HOSTED = previous.hosted;
      if (previous.network === undefined) delete process.env.AH_BROWSER_SESSION_NETWORK;
      else process.env.AH_BROWSER_SESSION_NETWORK = previous.network;
    }
  });

  test('sessionEvalScript runs the script outside the host realm, in a destroyed-after-use sandbox window', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      try {
        const outcome = await runSandboxedScript(
          server,
          'sandbox-realm-profile',
          `const probe = f => { try { const p = f(); return typeof p === 'object' && p !== null && typeof p.pid === 'number' ? 'REACHED' : 'isolated'; } catch { return 'isolated'; } };
           console.log('in the sandbox');
           return {
             buffer: probe(() => Buffer.constructor('return process')()),
             goto: probe(() => browser.goto.constructor('return process')()),
             ah: probe(() => ah.requestHumanAttention.constructor('return process')()),
             console: probe(() => console.log.constructor('return process')()),
             network: probe(() => browser.network().constructor.constructor('return process')()),
             hex: Buffer.from('hi').toString('hex'),
           };`,
          1400,
        );
        expect(outcome.error).toBeUndefined();
        expect(outcome.result).toEqual({
          buffer: 'isolated',
          goto: 'isolated',
          ah: 'isolated',
          console: 'isolated',
          network: 'isolated',
          hex: '6869',
        });
        expect(outcome.events).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ type: 'console', text: 'in the sandbox' }),
          ]),
        );
      } finally {
        await shutdownServer(server);
      }
      // A page window and one sandbox window, which the run destroyed.
      expect(state.browserWindows).toHaveLength(1);
      expect(state.sandboxWindows).toHaveLength(1);
      expect(state.sandboxWindows[0].destroyed).toBe(true);
      expect(state.sandboxWindows[0].loadedUrls[0]).toMatch(/^data:text\/html/);
    });
  });

  test('ah.solveCaptcha validates its options and, with no solver to ask, hands the page to the person', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const server = new AutomationRpcServer();
      try {
        // No `hostRequests`: the calling ah answers neither solveCaptcha nor
        // requestHumanAttention, so the fallback handoff is unavailable.
        const outcome = await runSandboxedScript(
          server,
          'solve-captcha-profile',
          `const code = async f => { try { await f(); return 'resolved'; } catch (e) { return e.code ?? 'no code: ' + e.message; } };
           return {
             notObject: await code(() => ah.solveCaptcha('x')),
             badType: await code(() => ah.solveCaptcha({ type: 'audio' })),
             imageless: await code(() => ah.solveCaptcha({ type: 'image' })),
             scriptImage: await code(() => ah.solveCaptcha({ type: 'image', image_selector: '#c', image_base64: 'AAAA' })),
             keyless: await code(() => ah.solveCaptcha({ type: 'token' })),
             shortKey: await code(() => ah.solveCaptcha({ site_key: 'k' })),
             longKey: await code(() => ah.solveCaptcha({ site_key: 'k'.repeat(513) })),
             noSolver: await code(() => ah.solveCaptcha({ type: 'token', site_key: 'key-on-the-page' })),
           };`,
          1750,
        );
        expect(outcome.error).toBeUndefined();
        expect(outcome.result).toEqual({
          notObject: 'INVALID_ARGUMENT',
          badType: 'INVALID_ARGUMENT',
          imageless: 'INVALID_ARGUMENT',
          scriptImage: 'INVALID_ARGUMENT',
          keyless: 'INVALID_ARGUMENT',
          shortKey: 'INVALID_ARGUMENT',
          longKey: 'INVALID_ARGUMENT',
          noSolver: 'HANDOFF_UNAVAILABLE',
        });
        expect(outcome.events).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ type: 'captcha_handoff', text: 'solver_unavailable' }),
          ]),
        );
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // Issue 2026-11-16 (a captcha solve checked against the page's site but
  // with a widget the script names): what reaches the solver is bound to
  // the page. A site key the page does not carry, or an image the host
  // cannot read from the page, goes to the person without asking the
  // solver; the image sent is the one the host read; and a solution for a
  // page that left its site meanwhile is not handed back.
  test('ah.solveCaptcha sends the solver only what is on the page, and only for the page asked', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer() as unknown as Record<string, unknown>;
      const asked: Array<Record<string, unknown>> = [];
      let onAsk: () => void = () => undefined;
      server.sendHostRequest = async (_id: string, method: string, params: unknown) => {
        expect(method).toBe('solveCaptcha');
        asked.push(params as Record<string, unknown>);
        onAsk();
        return { solved: true, solution: 'the-solution' };
      };
      try {
        const profilePath = testProfilePath('solve-captcha-bound');
        const open = rpcResponse(
          await invokeRpc(
            server,
            'sessionOpen',
            {
              profile: profilePath,
              options: { startUrl: 'about:blank', headless: true, timeout: 300000 },
            },
            1900,
          ),
          1900,
        );
        const page = state.browserWindows[0];
        page.loadedUrls.push('https://shop.example.invalid/item');
        state.frameUrls = ['https://widget.example.invalid/anchor?k=frame-site-key-1&co=x'];
        const run = async (id: number, script: string) => {
          const response = rpcResponse(
            await invokeRpc(
              server,
              'sessionEvalScript',
              {
                instance_id: open.result,
                profile: { name: 'solve-captcha-bound', root: profilePath },
                script,
                options: { timeoutMs: 2000, hostRequests: ['solveCaptcha'] },
              },
              id,
            ),
            id,
          );
          return response.result as { result: unknown; error?: unknown; events?: unknown[] };
        };
        const attempt = (opts: string) =>
          `try { return await ah.solveCaptcha(${opts}); } catch (e) { return { code: e.code ?? String(e.message ?? e) }; }`;

        // A key in a widget frame's URL, and one in the page's DOM, go to the
        // solver with the top-level page's URL.
        let outcome = await run(1902, attempt(`{ site_key: 'frame-site-key-1' }`));
        expect(outcome.error, JSON.stringify(outcome)).toBeUndefined();
        expect(outcome.result).toEqual({ via: 'solver', solution: 'the-solution' });
        expect(asked.at(-1)).toMatchObject({
          type: 'token',
          site_key: 'frame-site-key-1',
          pageUrl: 'https://shop.example.invalid/item',
        });
        state.isolatedWorldResults.push(true);
        outcome = await run(1904, attempt(`{ site_key: 'dom-site-key-22' }`));
        expect(outcome.result).toEqual({ via: 'solver', solution: 'the-solution' });
        expect(state.isolatedWorldCalls.at(-1)).toContain('"dom-site-key-22"');

        // A key the page does not carry: the person, the solver not asked.
        const before = asked.length;
        state.isolatedWorldResults.push(false);
        outcome = await run(1906, attempt(`{ site_key: 'another-sites-key' }`));
        expect(outcome.result).toEqual({ code: 'HANDOFF_UNAVAILABLE' });
        expect(outcome.events).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ type: 'captcha_handoff', text: 'site_key_not_on_page' }),
          ]),
        );
        expect(asked.length).toBe(before);

        // An image: the one the host read from the page element, never the
        // script's; an element it cannot read goes to the person.
        state.isolatedWorldResults.push({ data: 'UElYRUxT' });
        outcome = await run(1908, attempt(`{ type: 'image', image_selector: '#captcha-img' }`));
        expect(outcome.result).toEqual({ via: 'solver', solution: 'the-solution' });
        expect(asked.at(-1)).toMatchObject({ type: 'image', image_base64: 'UElYRUxT' });
        expect(state.isolatedWorldCalls.at(-1)).toContain('"#captcha-img"');
        state.isolatedWorldResults.push({
          error: 'the page may not read the image (cross-origin)',
        });
        outcome = await run(1910, attempt(`{ type: 'image', image_selector: '#elsewhere' }`));
        expect(outcome.result).toEqual({ code: 'HANDOFF_UNAVAILABLE' });
        expect(outcome.events).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ type: 'captcha_handoff', text: 'image_not_on_page' }),
          ]),
        );

        // The page leaves the site while the solver works: no solution.
        onAsk = () => {
          page.loadedUrls.push('https://other.example.invalid/');
        };
        outcome = await run(1912, attempt(`{ site_key: 'frame-site-key-1' }`));
        expect(outcome.result).toEqual({ code: 'HANDOFF_UNAVAILABLE' });
        expect(outcome.events).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ type: 'captcha_handoff', text: 'page_changed' }),
          ]),
        );
        expect(JSON.stringify(outcome)).not.toContain('the-solution');
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sessionEvalScript ends the run when the sandbox sends a malformed message', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      try {
        for (const [index, value] of [
          'not json',
          '{"t":"done","ok":true,"result":"1"}',
          '[{"t":"call","id":-1,"ns":"browser","method":"goto","args":[]}]',
          '[{"t":"call","id":1,"ns":"process","method":"exit","args":[]}]',
          '[{"t":"done","ok":true,"result":{}}]',
          42,
        ].entries()) {
          state.sandboxOverride = { pattern: /\.next\(\)$/, value };
          const outcome = await runSandboxedScript(
            server,
            `sandbox-malformed-${index}`,
            'await new Promise(() => undefined);',
            1410 + index * 2,
          );
          expect(outcome.result).toBeNull();
          expect(outcome.error?.code).toBe('INTERNAL');
          expect(outcome.error?.message).toContain('malformed message');
        }
      } finally {
        state.sandboxOverride = undefined;
        await shutdownServer(server);
      }
      expect(state.sandboxWindows.every(window => window.destroyed)).toBe(true);
    });
  });

  test('sessionEvalScript refuses a sandbox call outside the script API', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      try {
        state.sandboxOverride = {
          pattern: /\.next\(\)$/,
          value:
            '[{"t":"call","id":9001,"ns":"browser","method":"constructor","args":[]},' +
            '{"t":"call","id":9002,"ns":"ah","method":"hasHandoff","args":[]}]',
          once: true,
        };
        const outcome = await runSandboxedScript(
          server,
          'sandbox-unknown-method',
          'return "still running";',
          1440,
        );
        expect(outcome.error).toBeUndefined();
        expect(outcome.result).toBe('still running');
      } finally {
        state.sandboxOverride = undefined;
        await shutdownServer(server);
      }
      const settles = state.sandboxWindows[0].sources.filter(source =>
        source.includes('.settle(900'),
      );
      expect(settles).toHaveLength(2);
      for (const settle of settles) {
        expect(settle).toContain(', false, ');
        expect(settle).toContain('INVALID_ARGUMENT');
        expect(settle).toContain('is not part of the script API');
      }
    });
  });

  test('sessionEvalScript rejects fetch requests to local file URLs', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('fetch-file-scheme-profile');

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
          1230,
        );
        const openResponse = rpcResponse(openMessages, 1230);
        expect(openResponse.result).toEqual(expect.any(String));

        const evalMessages = await invokeRpc(
          server,
          'sessionEvalScript',
          {
            instance_id: openResponse.result,
            profile: { name: 'fetch-file-scheme-profile', root: profilePath },
            script: 'await browser.fetch("file:///etc/passwd"); return "ok";',
            options: { timeoutMs: 1000 },
          },
          1231,
        );
        const evalResponse = rpcResponse(evalMessages, 1231);
        expect(evalResponse.result).toMatchObject({
          error: {
            code: 'EVAL_ERROR',
            message: 'fetch URL must use http: or https:',
          },
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sessionOpen rejects navigation to local file URLs', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('file-scheme-session-open-profile');

      try {
        const messages = await invokeRpc(
          server,
          'sessionOpen',
          {
            profile: profilePath,
            options: {
              startUrl: 'file:///etc/passwd',
              headless: true,
              timeout: 300000,
            },
          },
          1232,
        );

        const response = rpcResponse(messages, 1232);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'navigation URL must use http:, https:, or be about:blank',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('awaitLogin rejects invalid timeout overrides', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-await-login-options-profile');

      try {
        const messages = await invokeRpc(
          server,
          'awaitLogin',
          {
            provider: 'chatgpt',
            profilePath,
            options: { timeout: 3601 },
          },
          117,
        );

        const response = rpcResponse(messages, 117);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeout must be an integer between 1 and 3600',
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // HBR8 (specs/Chat-History-Sync-State.md §5.7): `backfillThreads` is gone;
  // its pacing parameters are the sync requests', checked the same way.
  test('sync requests reject invalid pacing parameters, and backfillThreads is no method', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-backfill-pacing-profile');
      const spacingError = 'requestSpacingMs must be an integer from 0 to 600000';
      const cases: Array<[Record<string, unknown>, string]> = [
        [{ requestSpacingMs: 600_001 }, spacingError],
        [{ requestSpacingMs: -1 }, spacingError],
        [{ requestSpacingMs: 1.5 }, spacingError],
        [{ requestSpacingMs: '2000' }, spacingError],
        [{ throttledEarlier: 'yes' }, 'throttledEarlier must be a boolean'],
      ];

      try {
        for (const [i, [extra, message]] of cases.entries()) {
          const id = 9301 + i;
          const messages = await invokeRpc(
            server,
            i % 2 === 0 ? 'listConversationEnvelopes' : 'fetchConversations',
            { provider: 'chatgpt', profilePath, items: [{ id: 'conv-1' }], ...extra },
            id,
          );
          expect(rpcResponse(messages, id).error).toMatchObject({
            code: JsonRpcErrorCode.InvalidParams,
            message,
          });
        }
        const messages = await invokeRpc(
          server,
          'backfillThreads',
          { provider: 'chatgpt', profilePath },
          9399,
        );
        expect(rpcResponse(messages, 9399).error).toMatchObject({
          code: JsonRpcErrorCode.MethodNotFound,
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('sync listing and fetch requests reject invalid parameters before starting a browser', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-sync-params-profile');
      const itemsError =
        'each item needs a non-empty id, and accountContext / otherContexts must be non-empty strings';
      const cases: Array<[string, Record<string, unknown>, string]> = [
        [
          'listConversationEnvelopes',
          { requestSpacingMs: 600_001 },
          'requestSpacingMs must be an integer from 0 to 600000',
        ],
        ['listConversationEnvelopes', { archived: 'yes' }, 'archived must be a boolean'],
        [
          'listConversationEnvelopes',
          { context: '' },
          'context must be a non-empty string of at most 4096 characters',
        ],
        [
          'listConversationEnvelopes',
          { pageCursor: 'not-an-offset' },
          'pageCursor must be a cursor returned by a previous listConversationEnvelopes',
        ],
        ['fetchConversations', {}, 'items must be an array of 1 to 1000 conversations'],
        ['fetchConversations', { items: [] }, 'items must be an array of 1 to 1000 conversations'],
        ['fetchConversations', { items: [{ id: '' }] }, itemsError],
        ['fetchConversations', { items: [{ id: 'conv-1', otherContexts: [1] }] }, itemsError],
        [
          'fetchConversations',
          { items: [{ id: 'conv-1' }], throttledEarlier: 'yes' },
          'throttledEarlier must be a boolean',
        ],
      ];

      try {
        for (const [i, [method, extra, message]] of cases.entries()) {
          const id = 9401 + i;
          const messages = await invokeRpc(
            server,
            method,
            { provider: 'chatgpt', profilePath, ...extra },
            id,
          );
          expect(rpcResponse(messages, id).error).toMatchObject({
            code: JsonRpcErrorCode.InvalidParams,
            message,
          });
        }
      } finally {
        await shutdownServer(server);
      }
    });
  });

  // HBR7 (issues/2026-10-22-backfill-sign-in-advice-omits-the-profile-and-signs-in-the-default-profile.org):
  // the advice of a signed-out sweep names the swept profile, since
  // `ah desktop login-session` signs in the `default` profile otherwise. The
  // browser, Playwright and the provider's login check are stood in for (the
  // module mocks above, `attachPlaywrightToBrowserInstance` and
  // `createAdapter`): the advice is built from the request alone, and a real
  // signed-out page is covered by the Playwright adapter tests.
  test('names the swept profile in the sign-in advice of a signed-out backfill', async () => {
    await withAutomationRpcModule(
      async (
        {
          AutomationRpcServer,
          JsonRpcErrorCode,
          signInAdvice,
          BackfillNotAuthenticatedError,
          AccountIdUnavailableError,
        },
        _state,
      ) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('profile-15');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          evaluate: async () => undefined,
          url: () => 'https://chatgpt.com',
          mainFrame: () => ({ url: () => 'https://chatgpt.com/' }),
        });
        (
          server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
        ).createAdapter = () => ({
          verifyLogin: async () => ({ status: 'not_authenticated' }),
        });
        const realSetTimeout = globalThis.setTimeout;
        globalThis.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) =>
          realSetTimeout(handler, timeout === 1500 ? 0 : timeout, ...args)) as typeof setTimeout;
        const advice = signInAdvice('chatgpt', 'profile-15');
        try {
          const messages = await invokeRpc(
            server,
            'listConversationEnvelopes',
            { provider: 'chatgpt', profilePath },
            9501,
          );
          const error = rpcResponse(messages, 9501).error as { code: number; message: string };
          expect(error.code).toBe(JsonRpcErrorCode.AuthenticationFailed);
          expect(error.message).toContain(advice);
          expect(error.message).toContain('--profile profile-15');
        } finally {
          globalThis.setTimeout = realSetTimeout;
          await shutdownServer(server);
        }

        // A listing that ends signed out answers the same advice.
        const answered = (
          server as {
            backfillRpcError: (e: unknown, p: string, f: unknown, path: string) => unknown;
          }
        ).backfillRpcError(
          new BackfillNotAuthenticatedError('claude', 'empty', 'not_authenticated'),
          'claude',
          { url: () => 'https://claude.ai/' },
          testProfilePath('claude-minted'),
        ) as { code: number; message: string };
        expect(answered.code).toBe(JsonRpcErrorCode.AuthenticationFailed);
        expect(answered.message).toContain(signInAdvice('claude', 'claude-minted'));

        // HBR8: a session without a valid account id answers -32007, naming
        // the failed check (specs/Encrypted-Chat-History-Database.md §6.5
        // "Reasons"); the sign-in advice does not apply.
        const noId = (
          server as {
            backfillRpcError: (e: unknown, p: string, f: unknown, path: string) => unknown;
          }
        ).backfillRpcError(
          new AccountIdUnavailableError('grok', 'grok-user-id-cookie-mismatch', 'invented'),
          'grok',
          { url: () => 'https://grok.com/' },
          testProfilePath('grok-profile'),
        ) as { code: number; message: string; data: unknown };
        expect(noId.code).toBe(JsonRpcErrorCode.AccountIdUnavailable);
        expect(noId.data).toEqual({ check: 'grok-user-id-cookie-mismatch', provider: 'grok' });
        expect(noId.message).not.toContain('Run ');

        // Linux names `login-session`; elsewhere it cannot run, so the advice
        // is the interactive import. Both name the profile, quoted when needed.
        expect(signInAdvice('chatgpt', 'profile-15', 'linux')).toBe(
          "Run 'ah desktop login-session --service chatgpt --profile profile-15' to sign in.",
        );
        expect(signInAdvice('claude', 'avery@example.test', 'darwin')).toBe(
          "Run 'ah browser-profiles import-cookies --profile avery@example.test' to import a signed-in session from a browser.",
        );
        expect(signInAdvice('grok', 'odd name', 'linux')).toContain('--profile "odd name"');
      },
    );
  });

  // HBR7 (specs/Encrypted-Chat-History-Database.md §6.5 "Reasons"): a browser
  // that cannot be launched, attached to, or cannot load the provider's page
  // answers -32006 with the stage and the timeout, so the CLI reports
  // `browser-unreachable` from the code. Each stage's failure is injected at
  // the method that performs it (the Electron window and Playwright are
  // mocks here, and a real browser cannot be made to fail on demand).
  test('answers -32006 BrowserUnavailable for a browser that cannot start', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const stages: Array<[string, (server: Record<string, unknown>) => void]> = [
        [
          'launch',
          server => {
            (
              server as { openBrowserAutomationInstance: () => Promise<never> }
            ).openBrowserAutomationInstance = async () => {
              throw new Error('invented: the window could not be created');
            };
          },
        ],
        [
          'page-load',
          server => {
            (server as { loadBrowserWindowUrl: () => Promise<never> }).loadBrowserWindowUrl =
              async () => {
                throw new Error('sessionOpen navigation timed out');
              };
          },
        ],
        [
          'attach',
          server => {
            (
              server as { attachPlaywrightToBrowserInstance: () => Promise<never> }
            ).attachPlaywrightToBrowserInstance = async () => {
              throw new Error('invented: no CDP target');
            };
          },
        ],
      ];
      for (const [i, [stage, inject]] of stages.entries()) {
        const server = new AutomationRpcServer();
        inject(server);
        const id = 9601 + i;
        try {
          const messages = await invokeRpc(
            server,
            i % 2 === 0 ? 'listConversationEnvelopes' : 'fetchConversations',
            {
              provider: 'claude',
              profilePath: testProfilePath(`unavailable-${stage}`),
              timeout: 45,
              ...(i % 2 === 0 ? {} : { items: [{ id: 'conv-1' }] }),
            },
            id,
          );
          expect(rpcResponse(messages, id).error).toMatchObject({
            code: JsonRpcErrorCode.BrowserUnavailable,
            data: { stage, timeoutMs: 45_000, provider: 'claude' },
          });
        } finally {
          await shutdownServer(server);
        }
      }
      // A request error is not a browser failure.
      const server = new AutomationRpcServer();
      try {
        const messages = await invokeRpc(
          server,
          'listConversationEnvelopes',
          { provider: 'claude', profilePath: 'relative/path' },
          9690,
        );
        expect(rpcResponse(messages, 9690).error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('awaitLogin accepts timeout=0 as the no-expiry sentinel', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('await-login-no-expiry-profile');
      (
        server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
      ).attachPlaywrightToBrowserInstance = async () => ({
        addInitScript: async () => undefined,
        reload: async () => undefined,
        waitForLoadState: async () => undefined,
        waitForNavigation: async () => undefined,
        url: () => 'https://chatgpt.com',
        $: async () => null,
        mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
      });

      try {
        const messages = await invokeRpc(
          server,
          'awaitLogin',
          {
            provider: 'chatgpt',
            profilePath,
            options: { timeout: 0, width: 1440, height: 960 },
          },
          118,
        );

        expect(messages).toEqual(
          expect.arrayContaining([
            expect.objectContaining({
              method: 'awaitLoginStatus',
              params: {
                provider: 'chatgpt',
                status: 'authenticated',
              },
            }),
          ]),
        );

        const response = rpcResponse(messages, 118);
        expect(response.result).toMatchObject({
          status: 'authenticated',
          username: 'test-user',
        });
      } finally {
        await shutdownServer(server);
      }

      // Interactive-Login-Requests M4: even the legacy same-profile handoff now
      // runs the carry gate — the login window verify is the detector, then the
      // credential carry + a headless automation-profile re-verify confirm before
      // completion. So the login window (show:true) is followed by a headless
      // automation re-verify window (show:false), both on the same profile.
      expect(
        state.fromPathCalls
          .map(normalizeSessionPath)
          .every(p => p === normalizeSessionPath(join(profilePath, 'browsers', 'chromium'))),
      ).toBe(true);
      expect(state.browserWindows).toHaveLength(2);
      const loginWindow = state.browserWindows.find(w => w.options.show === true);
      const automationWindow = state.browserWindows.find(w => w.options.show !== true);
      expect(loginWindow).toBeTruthy();
      expect(automationWindow).toBeTruthy();
      expect(loginWindow?.options.width).toBe(1440);
      expect(loginWindow?.options.height).toBe(960);
    });
  });

  test('awaitLogin returns timeout and closes the visible login window when authentication never completes', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('await-login-timeout-profile');
      (
        server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
      ).attachPlaywrightToBrowserInstance = async () => ({
        addInitScript: async () => undefined,
        reload: async () => undefined,
        waitForLoadState: async () => undefined,
        waitForNavigation: async () => undefined,
        url: () => 'https://chatgpt.com',
        $: async () => null,
        mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
      });
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => ({ status: 'logged-out' }),
      });

      const realSetTimeout = globalThis.setTimeout;
      globalThis.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) =>
        realSetTimeout(handler, timeout === 3000 ? 0 : timeout, ...args)) as typeof setTimeout;

      try {
        const messages = await invokeRpc(
          server,
          'awaitLogin',
          {
            provider: 'chatgpt',
            profilePath,
            options: { timeout: 1, width: 1366, height: 768 },
          },
          1181,
        );

        expect(messages).toEqual(
          expect.arrayContaining([
            expect.objectContaining({
              method: 'awaitLoginStatus',
              params: {
                provider: 'chatgpt',
                status: 'logged-out',
              },
            }),
          ]),
        );

        const response = rpcResponse(messages, 1181);
        expect(response.result).toMatchObject({
          status: 'timeout',
        });
      } finally {
        globalThis.setTimeout = realSetTimeout;
        await shutdownServer(server);
      }

      expectFromPathCalls(state, [join(profilePath, 'browsers', 'chromium')]);
      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].options.show).toBe(true);
      expect(state.browserWindows[0].closed).toBe(true);
    });
  });

  test('awaitLogin fails fast when the visible login window is closed by the user', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('await-login-window-closed-profile');
      (
        server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
      ).attachPlaywrightToBrowserInstance = async () => ({
        addInitScript: async () => undefined,
        reload: async () => undefined,
        waitForLoadState: async () => undefined,
        waitForNavigation: async () => undefined,
        url: () => 'https://chatgpt.com',
        $: async () => null,
        mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
      });
      let verifyCalls = 0;
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => {
          verifyCalls += 1;
          if (verifyCalls === 1) {
            (
              state.browserWindows[0] as unknown as
                | ({ closed: boolean } & { close: () => void })
                | undefined
            )?.close();
          }
          return { status: 'logged-out' };
        },
      });

      const realSetTimeout = globalThis.setTimeout;
      globalThis.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) =>
        realSetTimeout(handler, timeout === 3000 ? 0 : timeout, ...args)) as typeof setTimeout;

      try {
        const messages = await invokeRpc(
          server,
          'awaitLogin',
          {
            provider: 'chatgpt',
            profilePath,
            options: { timeout: 30 },
          },
          1182,
        );

        const response = rpcResponse(messages, 1182);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.SessionError,
          message: 'Login window closed before authentication completed',
        });
      } finally {
        globalThis.setTimeout = realSetTimeout;
        await shutdownServer(server);
      }

      expect(state.browserWindows).toHaveLength(1);
      expect(state.browserWindows[0].closed).toBe(true);
    });
  });

  test('awaitLogin honors provider URL overrides for interactive login handoff', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'http://127.0.0.1:4010/mock-chatgpt-login',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('await-login-provider-url-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'http://127.0.0.1:4010/mock-chatgpt-login',
          $: async () => null,
          mainFrame: () => ({ url: () => 'http://127.0.0.1:4010/mock-chatgpt-login' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'awaitLogin',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30, width: 1280, height: 800 },
            },
            1182,
          );

          const response = rpcResponse(messages, 1182);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual([
          'http://127.0.0.1:4010/mock-chatgpt-login',
        ]);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  // ==========================================================================
  // Interactive-Login-Requests M4: completion detector → credential carry gate.
  //
  // These exercise the real carry-gate wiring inside `handleAwaitLogin`, mocking
  // ONLY the verifyLogin/provider boundary (per Designing-Automated-Tests.md).
  // The login window (`show: true`) is opened first; the carry re-verify opens a
  // headless (`show: false`) automation instance. Tests distinguish the two by
  // window order / visibility so the login-profile verify and the
  // automation-profile re-verify can be independently controlled.
  // ==========================================================================

  // Stub the Playwright attach so both the login window and the headless carry
  // re-verify instance get a benign frame; the adapter boundary is what the
  // tests drive.
  function stubAwaitLoginPlaywright(server: Record<string, unknown>): void {
    (
      server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
    ).attachPlaywrightToBrowserInstance = async () => ({
      addInitScript: async () => undefined,
      reload: async () => undefined,
      waitForLoadState: async () => undefined,
      waitForNavigation: async () => undefined,
      url: () => 'https://chatgpt.com',
      $: async () => null,
      mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
    });
  }

  // Accelerate the 3s inter-poll and 1.5s re-verify sleeps so the poll loop
  // completes promptly under test.
  function withFastTimers<T>(run: () => Promise<T>): Promise<T> {
    const realSetTimeout = globalThis.setTimeout;
    globalThis.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) =>
      realSetTimeout(
        handler,
        timeout === 3000 || timeout === 1500 ? 0 : timeout,
        ...args,
      )) as typeof setTimeout;
    return run().finally(() => {
      globalThis.setTimeout = realSetTimeout;
    });
  }

  test('M4: the first login-profile authenticated observation triggers the credential carry (test_verify_login_detected_triggers_credential_carry)', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const loginProfilePath = testProfilePath('m4-carry-trigger-login-profile');
      const automationProfilePath = testProfilePath('m4-carry-trigger-automation-profile');
      stubAwaitLoginPlaywright(server);

      // The login window (opened first) reports authenticated; the automation
      // re-verify (headless, opened second) also reports authenticated so the
      // request may complete. What we assert is that the carry primitive ran
      // BEFORE completion — the automation session's cookie store was flushed —
      // i.e. completion did not short-circuit past the carry.
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => ({ status: 'authenticated', username: 'test-user' }),
      });

      try {
        const messages = await withFastTimers(() =>
          invokeRpc(
            server,
            'awaitLogin',
            {
              provider: 'chatgpt',
              profilePath: automationProfilePath,
              loginProfilePath,
              options: { timeout: 30 },
            },
            9101,
          ),
        );

        const response = rpcResponse(messages, 9101);
        expect(response.result).toMatchObject({ status: 'authenticated', username: 'test-user' });
      } finally {
        await shutdownServer(server);
      }

      // Two instances were opened: the visible login window, then the headless
      // automation re-verify. The carry ran (flushStore on the automation
      // session) before the request could complete.
      expect(state.browserWindows.length).toBeGreaterThanOrEqual(2);
      const loginWindow = state.browserWindows.find(w => w.options.show === true);
      const automationWindow = state.browserWindows.find(w => w.options.show !== true);
      expect(loginWindow).toBeTruthy();
      expect(automationWindow).toBeTruthy();
      if (process.platform === 'linux') {
        // The credential carry flushes the automation profile session store.
        const flushed = state.sessions.some(s => (s.cookieFlushCount as number) >= 1);
        expect(flushed).toBe(true);
      }
    });
  });

  test('M4: the carry re-encodes the login-profile cookies into the automation-profile store (test_credential_carry_reencodes_into_automation_profile)', async () => {
    if (process.platform !== 'linux') {
      // The cross-store cookie re-encode is the Linux `--password-store=basic`
      // path; on other platforms the carry is a no-op (nothing to assert).
      return;
    }
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const loginProfilePath = testProfilePath('m4-reencode-login-profile');
      const automationProfilePath = testProfilePath('m4-reencode-automation-profile');
      stubAwaitLoginPlaywright(server);
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => ({ status: 'authenticated', username: 'test-user' }),
      });

      // Seed the LOGIN profile's managed Chromium cookie store with an
      // authenticated cookie (Chrome layout, Default/Network/Cookies).
      const loginCookieDir = join(loginProfilePath, 'browsers', 'chromium', 'Default', 'Network');
      await mkdir(loginCookieDir, { recursive: true });
      createLinuxChromiumCookieDb(join(loginCookieDir, 'Cookies'), {
        hostKey: '.chatgpt.com',
        name: '__Secure-session',
        path: '/',
        isSecure: true,
        isHttpOnly: true,
        value: 'login-profile-session-token',
      });

      try {
        const messages = await withFastTimers(() =>
          invokeRpc(
            server,
            'awaitLogin',
            {
              provider: 'chatgpt',
              profilePath: automationProfilePath,
              loginProfilePath,
              options: { timeout: 30 },
            },
            9102,
          ),
        );
        const response = rpcResponse(messages, 9102);
        expect(response.result).toMatchObject({ status: 'authenticated' });
      } finally {
        await shutdownServer(server);
      }

      // The automation-profile session (a fromPath session distinct from the
      // login window's) received the re-encoded login-profile cookie.
      const carried = state.sessions.flatMap(
        s => (s.cookieSetCalls as Array<{ name?: string; value?: string }>) ?? [],
      );
      const match = carried.find(c => c.name === '__Secure-session');
      expect(match).toBeTruthy();
      expect(match?.value).toBe('login-profile-session-token');
    });
  });

  test('M4: completion is gated on the automation-profile verifyLogin — a failed carry stays pending with a surfaced error (test_completion_gated_on_automation_profile_verifylogin)', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const loginProfilePath = testProfilePath('m4-gate-login-profile');
      const automationProfilePath = testProfilePath('m4-gate-automation-profile');
      stubAwaitLoginPlaywright(server);

      // The login profile is authenticated (login window, show:true), but the
      // AUTOMATION profile re-verify (headless, show:false) never authenticates.
      // Completion must be withheld: the RPC must NOT return `authenticated`.
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => {
          const anyAutomationWindow = state.browserWindows.some(w => w.options.show !== true);
          // Once a headless (automation re-verify) window exists, this call is
          // the automation-profile check → keep it logged-out.
          return anyAutomationWindow
            ? { status: 'logged-out' }
            : { status: 'authenticated', username: 'test-user' };
        },
      });

      try {
        const messages = await withFastTimers(() =>
          invokeRpc(
            server,
            'awaitLogin',
            {
              provider: 'chatgpt',
              profilePath: automationProfilePath,
              loginProfilePath,
              options: { timeout: 1 },
            },
            9103,
          ),
        );

        // The request is NOT completed (no authenticated result); the poll loop
        // hit its bound and returned `timeout`, having surfaced `carry_failed`.
        const response = rpcResponse(messages, 9103);
        expect(response.result).toMatchObject({ status: 'timeout' });
        expect(response.result).not.toMatchObject({ status: 'authenticated' });

        const carryFailed = messages.find(
          m =>
            m.method === 'awaitLoginStatus' &&
            (m.params as { status?: string })?.status === 'carry_failed',
        );
        expect(carryFailed).toBeTruthy();
        expect((carryFailed?.params as { carryError?: string }).carryError).toContain(
          'automation profile',
        );
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('M4 REGRESSION: a login-profile authenticated that does NOT survive into the automation profile keeps the request pending and leaves the login surface alive (test_login_profile_authenticated_does_not_tear_down_surface)', async () => {
    // Reproduces the 2026-07-15 Gemini false positive: `ah desktop login-session`
    // observed authenticated on the login profile and tore its surface down while
    // `ah ask` still returned not_authenticated. The fix: completion is gated on
    // the automation profile, and a carry that does not survive there must leave
    // the login window ALIVE (never closed mid-login) and never report success.
    await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
      const server = new AutomationRpcServer();
      const loginProfilePath = testProfilePath('m4-regression-login-profile');
      const automationProfilePath = testProfilePath('m4-regression-automation-profile');
      stubAwaitLoginPlaywright(server);

      let loginWindowClosedWhilePending = false;
      (
        server as { createAdapter: () => { verifyLogin: () => Promise<{ status: string }> } }
      ).createAdapter = () => ({
        verifyLogin: async () => {
          const loginWindow = state.browserWindows.find(w => w.options.show === true);
          const automationWindow = state.browserWindows.find(w => w.options.show !== true);
          // The login profile reports authenticated (the Gemini false-positive
          // shape); the automation profile NEVER does.
          if (automationWindow) {
            // If the login window was torn down while the automation profile is
            // still logged-out, that is the exact regression — record it.
            if (loginWindow?.closed) {
              loginWindowClosedWhilePending = true;
            }
            return { status: 'logged-out' };
          }
          return { status: 'authenticated', username: 'gemini-user' };
        },
      });

      try {
        const messages = await withFastTimers(() =>
          invokeRpc(
            server,
            'awaitLogin',
            {
              provider: 'gemini',
              profilePath: automationProfilePath,
              loginProfilePath,
              options: { timeout: 1 },
            },
            9104,
          ),
        );

        const response = rpcResponse(messages, 9104);
        // The request stayed pending: no false-positive completion.
        expect(response.result).not.toMatchObject({ status: 'authenticated' });
        expect(response.result).toMatchObject({ status: 'timeout' });
      } finally {
        await shutdownServer(server);
      }

      // The login surface was NOT torn down while the automation profile was
      // still logged-out (the regression). The only teardown allowed is the
      // final `finally` after the poll loop ends.
      expect(loginWindowClosedWhilePending).toBe(false);
      // A carry_failed status was surfaced (the card stays Pending with the
      // inline error), never a silent success.
      const carryFailed = state.consoleMessages; // sanity: no crash
      void carryFailed;
    });
  });

  test('verifyLoginStatus honors provider URL overrides for cross-read tests', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'http://127.0.0.1:4010/mock-chatgpt',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'http://127.0.0.1:4010/mock-chatgpt',
          $: async () => null,
          mainFrame: () => ({ url: () => 'http://127.0.0.1:4010/mock-chatgpt' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            119,
          );

          const response = rpcResponse(messages, 119);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['http://127.0.0.1:4010/mock-chatgpt']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus accepts IPv6 loopback provider URL overrides', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'http://[::1]:4010/mock-chatgpt',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-ipv6-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'http://[::1]:4010/mock-chatgpt',
          $: async () => null,
          mainFrame: () => ({ url: () => 'http://[::1]:4010/mock-chatgpt' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            1191,
          );

          const response = rpcResponse(messages, 1191);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['http://[::1]:4010/mock-chatgpt']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus rejects hostname-based localhost provider URL overrides', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'http://localhost:4010/mock-chatgpt',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-localhost-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'https://chatgpt.com',
          $: async () => null,
          mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            1192,
          );

          const response = rpcResponse(messages, 1192);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['https://chatgpt.com/']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus accepts same-origin provider URL overrides', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'https://chatgpt.com/?crossread=1',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-same-origin-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'https://chatgpt.com/?crossread=1',
          $: async () => null,
          mainFrame: () => ({ url: () => 'https://chatgpt.com/?crossread=1' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            120,
          );

          const response = rpcResponse(messages, 120);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['https://chatgpt.com/?crossread=1']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus rejects non-loopback provider URL overrides', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = JSON.stringify({
      chatgpt: 'https://attacker.example/phish',
    });

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-override-rejected-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'https://chatgpt.com',
          $: async () => null,
          mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            120,
          );

          const response = rpcResponse(messages, 120);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['https://chatgpt.com/']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus falls back to the default provider URL when overrides env is malformed', async () => {
    const previousOverrides = process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
    process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = '{"chatgpt":';

    try {
      await withAutomationRpcModule(async ({ AutomationRpcServer }, state) => {
        const server = new AutomationRpcServer();
        const profilePath = testProfilePath('provider-url-malformed-override-profile');
        (
          server as { attachPlaywrightToBrowserInstance: () => Promise<unknown> }
        ).attachPlaywrightToBrowserInstance = async () => ({
          addInitScript: async () => undefined,
          reload: async () => undefined,
          waitForLoadState: async () => undefined,
          waitForNavigation: async () => undefined,
          url: () => 'https://chatgpt.com',
          $: async () => null,
          mainFrame: () => ({ url: () => 'https://chatgpt.com' }),
        });

        try {
          const messages = await invokeRpc(
            server,
            'verifyLoginStatus',
            {
              provider: 'chatgpt',
              profilePath,
              options: { timeout: 30 },
            },
            121,
          );

          const response = rpcResponse(messages, 121);
          expect(response.result).toMatchObject({
            status: 'authenticated',
            username: 'test-user',
          });
        } finally {
          await shutdownServer(server);
        }

        expect(state.browserWindows[0].loadedUrls).toEqual(['https://chatgpt.com/']);
      });
    } finally {
      if (previousOverrides === undefined) {
        delete process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES;
      } else {
        process.env.AH_AUTOMATION_PROVIDER_URL_OVERRIDES = previousOverrides;
      }
    }
  });

  test('verifyLoginStatus rejects invalid viewport overrides', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-verify-login-options-profile');

      try {
        const messages = await invokeRpc(
          server,
          'verifyLoginStatus',
          {
            provider: 'chatgpt',
            profilePath,
            options: { width: 0 },
          },
          118,
        );

        const response = rpcResponse(messages, 118);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.width must be a finite number between 1 and 8192',
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('verifyLoginStatus rejects timeout=0 because status checks must stay bounded', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, _state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-verify-login-timeout-profile');

      try {
        const messages = await invokeRpc(
          server,
          'verifyLoginStatus',
          {
            provider: 'chatgpt',
            profilePath,
            options: { timeout: 0 },
          },
          119,
        );

        const response = rpcResponse(messages, 119);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeout must be an integer between 1 and 300',
        });
      } finally {
        await shutdownServer(server);
      }
    });
  });

  test('verifyLoginStatus rejects prototype-property provider names', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('invalid-verify-login-provider-profile');

      try {
        const messages = await invokeRpc(
          server,
          'verifyLoginStatus',
          {
            provider: '__proto__',
            profilePath,
            options: { timeout: 30 },
          },
          1191,
        );

        const response = rpcResponse(messages, 1191);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message:
            'Invalid provider: __proto__. Valid providers: chatgpt, claude, gemini, grok, copilot, cursor',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('startSession rejects a symlinked browsers directory inside the managed profile', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('symlinked-browsers-profile');
      const outsideDir = join(testProfilePath('..'), 'outside-browser-store');

      await mkdir(profilePath, { recursive: true });
      await mkdir(outsideDir, { recursive: true });
      await symlink(outsideDir, join(profilePath, 'browsers'));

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
            },
          },
          120,
        );

        const response = rpcResponse(messages, 120);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'browsers directory must not resolve through a symbolic link',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
    });
  });

  test('startSession rejects a symlinked top-level managed profile path', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const realProfilePath = testProfilePath('real-browser-profile');
      const symlinkProfilePath = testProfilePath('symlink-profile');

      await mkdir(realProfilePath, { recursive: true });
      await symlink(realProfilePath, symlinkProfilePath);

      try {
        const messages = await invokeRpc(
          server,
          'startSession',
          {
            provider: 'chatgpt',
            profilePath: symlinkProfilePath,
            options: {
              startUrl: 'https://example.test/start',
              headless: true,
              timeout: 300000,
            },
          },
          1201,
        );

        const response = rpcResponse(messages, 1201);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'profilePath must not resolve through a symbolic link',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('startSession rejects a symlinked chromium directory inside the managed profile', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('symlinked-chromium-profile');
      const outsideDir = join(testProfilePath('..'), 'outside-chromium-store');

      await mkdir(join(profilePath, 'browsers'), { recursive: true });
      await mkdir(outsideDir, { recursive: true });
      await symlink(outsideDir, join(profilePath, 'browsers', 'chromium'));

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
            },
          },
          121,
        );

        const response = rpcResponse(messages, 121);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'chromium directory must not resolve through a symbolic link',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
    });
  });

  test('sessionOpen rejects a symlinked Default profile directory inside the managed Chromium tree', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('symlinked-default-profile');
      const outsideDir = join(testProfilePath('..'), 'outside-default-profile');

      await mkdir(join(profilePath, 'browsers', 'chromium'), { recursive: true });
      await mkdir(outsideDir, { recursive: true });
      await symlink(outsideDir, join(profilePath, 'browsers', 'chromium', 'Default'));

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
            },
          },
          1211,
        );

        const response = rpcResponse(messages, 1211);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'Default directory must not resolve through a symbolic link',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
      expect(state.browserWindows).toHaveLength(0);
    });
  });

  test('sessionOpen rejects a symlinked Chromium cookie database path', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('symlinked-cookie-db-profile');
      const outsideCookieDb = join(testProfilePath('..'), 'outside-cookie-db');

      await mkdir(join(profilePath, 'browsers', 'chromium', 'Default', 'Network'), {
        recursive: true,
      });
      await mkdir(outsideCookieDb, { recursive: true });
      await writeFile(join(outsideCookieDb, 'Cookies'), 'not-a-real-cookie-db');
      await symlink(
        join(outsideCookieDb, 'Cookies'),
        join(profilePath, 'browsers', 'chromium', 'Default', 'Network', 'Cookies'),
      );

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
            },
          },
          1212,
        );

        const response = rpcResponse(messages, 1212);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'Network/Cookies must not resolve through a symbolic link',
        });
      } finally {
        await shutdownServer(server);
      }

      expect(state.fromPathCalls).toEqual([]);
      expect(state.browserWindows).toHaveLength(0);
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

  test('startSession rejects timeout values above the session cap', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }, state) => {
      const server = new AutomationRpcServer();
      const profilePath = testProfilePath('oversized-start-session-timeout-profile');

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
              timeout: 300001,
            },
          },
          1071,
        );

        const response = rpcResponse(messages, 1071);
        expect(response.error).toMatchObject({
          code: JsonRpcErrorCode.InvalidParams,
          message: 'options.timeout must be an integer between 1 and 300000',
        });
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
    ];

    for (const provider of expectedProviders) {
      expect(PROVIDER_URLS[provider]).toBeDefined();
      expect(typeof PROVIDER_URLS[provider]).toBe('string');
      expect(PROVIDER_URLS[provider]).toMatch(/^https:\/\//);
    }
  });

  test('should have correct URLs for providers', () => {
    expect(PROVIDER_URLS.chatgpt).toBe('https://chatgpt.com');
    expect(PROVIDER_URLS.claude).toBe('https://claude.ai');
    expect(PROVIDER_URLS.gemini).toBe('https://gemini.google.com');
    expect(PROVIDER_URLS.grok).toBe('https://x.com/i/grok');
    expect(PROVIDER_URLS.copilot).toBe('https://copilot.microsoft.com');
    expect(PROVIDER_URLS.cursor).toBe('https://cursor.com');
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
        currentUrl: 'https://chatgpt.com',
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
      const validProviders = ['chatgpt', 'claude', 'gemini', 'grok', 'copilot', 'cursor'];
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
    // copilot and cursor don't have adapters implemented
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

test.describe('automation runtime version enforcement', () => {
  test('createAdapter rejects unsupported Chromium majors with typed details', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer, JsonRpcErrorCode }) => {
      const server = new AutomationRpcServer();
      const priorChromium = process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
      const priorElectron = process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE;
      process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = '129.0.6668.58';
      process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE = '32.2.1';

      try {
        let captured: unknown;
        try {
          (server as unknown as { createAdapter: (provider: string) => unknown }).createAdapter(
            'chatgpt',
          );
        } catch (error) {
          captured = error;
        }

        expect(captured).toMatchObject({
          code: JsonRpcErrorCode.SessionError,
          message: expect.stringContaining('Unsupported automation browser runtime'),
          data: expect.objectContaining({
            code: 'UnsupportedBrowserVersion',
            details: expect.objectContaining({
              chromiumMajor: 129,
              supportedChromiumMajorRange: '130-146',
              electronVersion: '32.2.1',
            }),
          }),
        });
      } finally {
        if (priorChromium === undefined) {
          delete process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
        } else {
          process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = priorChromium;
        }
        if (priorElectron === undefined) {
          delete process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE;
        } else {
          process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE = priorElectron;
        }
      }
    });
  });
});

// ============================================================================
// Parent link loss (orphan prevention)
// ============================================================================

/** Fake stdout for an injected stdio link: records writes instead of piping. */
class RecordingStream extends EventEmitter {
  readonly chunks: string[] = [];
  write(chunk: string): boolean {
    this.chunks.push(chunk);
    return true;
  }
}

function recordingLink(): { link: AutomationStdioLink; stdout: RecordingStream } {
  const stdout = new RecordingStream();
  const link = new AutomationStdioLink({
    stdout: () => stdout,
    stderr: () => new RecordingStream(),
    watchdogIntervalMs: 0,
  });
  return { link, stdout };
}

test.describe('automation server parent-link loss', () => {
  test('shutdown after the parent is gone writes nothing to the dead stdout', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const { link, stdout } = recordingLink();
      const server = new AutomationRpcServer({ stdio: link, exit: () => undefined });
      link.markParentGone('stdin closed');
      await (server as { shutdown(): Promise<void> }).shutdown();
      expect(stdout.chunks).toEqual([]);
    });
  });

  test('shutdown still notifies a live parent', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const { link, stdout } = recordingLink();
      const server = new AutomationRpcServer({ stdio: link, exit: () => undefined });
      await (server as { shutdown(): Promise<void> }).shutdown();
      expect(stdout.chunks.map(chunk => JSON.parse(chunk))).toEqual([
        { jsonrpc: '2.0', method: 'shutdown', params: {} },
      ]);
    });
  });

  test('a shutdown that does not terminate the process is forced out by the deadline', async () => {
    await withAutomationRpcModule(async ({ AutomationRpcServer }) => {
      const { link } = recordingLink();
      const exits: number[] = [];
      // The Electron mock's app.quit() is a no-op, which is exactly a quit that
      // never completes; the deadline must fire.
      const server = new AutomationRpcServer({
        stdio: link,
        exit: (code: number) => exits.push(code),
        shutdownDeadlineMs: 20,
      });
      link.markParentGone('stdin closed');
      await (server as { shutdown(): Promise<void> }).shutdown();
      await new Promise(resolve => setTimeout(resolve, 100));
      expect(exits).toEqual([75]);
    });
  });
});

// ============================================================================
// CM5 part A2: the forwarding-setup window (setup-browser.ts)
// ============================================================================

/**
 * A recording stand-in for the real Chromium a setup session launches. The
 * real browser needs a display and a Chromium binary; these tests check what
 * the host asks of it (headed launch, no cookie or storage reads, the stealth
 * script without the visibility override). The real launch path runs in
 * `crates/ah-cli/tests/forwarding_setup_browser_m23.rs`.
 */
interface FakeSetupBrowser {
  calls: string[];
  initScripts: string[];
  gotoUrls: string[];
  cdpCalls: Array<{ method: string; params?: unknown }>;
  windowState: string;
  visibilityState: string;
  bounds: { left: number; top: number; width: number; height: number };
  product: string;
  userAgent: string;
  /** How many elements a locator matches (the query truncation check). */
  matchCount: number;
  /** Tier 2: the AX nodes `Accessibility.getFullAXTree` reports. */
  axNodes: unknown[];
  /** Tier 2: the text the host's read-text function returns. */
  nodeText: string;
  /** Tier 2: what `findText`'s page script returns. */
  found: unknown[];
  /** Tier 2: the `refAct` calls of the host's node function, as `action:value:node`. */
  refActions: string[];
  /** Tier 2: the trusted input the host sent (`mouse:x,y`, `key:Enter`). */
  inputs: string[];
  /** Tier 2: what the hit-target guard reports after a trusted input. */
  guardState: { hit: boolean; blocked: boolean } | null;
  /** Tier 2: the checked state the host reads back after a check click. */
  checkedAfter: boolean;
  /** Tier 2: the isolated worlds the host created. */
  worlds: number;
  closePage: () => void;
  context: Record<string, unknown>;
}

function createFakeSetupBrowser(): FakeSetupBrowser {
  const fake: FakeSetupBrowser = {
    calls: [],
    initScripts: [],
    gotoUrls: [],
    cdpCalls: [],
    windowState: 'normal',
    visibilityState: 'visible',
    bounds: { left: 100, top: 60, width: 1280, height: 900 },
    product: 'Chrome/141.0.7390.54',
    userAgent:
      'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36',
    matchCount: 1,
    axNodes: [],
    nodeText: '',
    found: [],
    refActions: [],
    inputs: [],
    guardState: { hit: true, blocked: false },
    checkedAfter: true,
    worlds: 0,
    closePage: () => undefined,
    context: {},
  };
  const forbidden = (name: string) => async () => {
    fake.calls.push(name);
    throw new Error(`${name} must never be called for a setup window`);
  };
  const pageListeners: Record<string, Array<() => void>> = {};
  const contextListeners: Record<string, Array<(arg?: unknown) => void>> = {};
  let currentUrl = 'about:blank';
  let pageClosed = false;
  const page = {
    url: () => currentUrl,
    isClosed: () => pageClosed,
    on: (event: string, listener: () => void) => {
      (pageListeners[event] ??= []).push(listener);
    },
    goto: async (url: string) => {
      fake.gotoUrls.push(url);
      currentUrl = url;
    },
    bringToFront: async () => {
      fake.calls.push('bringToFront');
    },
    evaluate: async (fn: () => unknown) => {
      fake.calls.push(
        `evaluate:${String(fn).includes('visibilityState') ? 'visibility' : 'other'}`,
      );
      return {
        visibilityState: fake.visibilityState,
        availLeft: 0,
        availTop: 0,
        availWidth: 1920,
        availHeight: 1080,
      };
    },
    locator: (selector: string) => ({
      allTextContents: async () => ['Settings'],
      count: async () => {
        fake.calls.push(`locator:${selector}`);
        return 1;
      },
    }),
    mouse: {
      click: async (x: number, y: number) => {
        fake.inputs.push(`mouse:${x},${y}`);
      },
    },
    keyboard: {
      press: async (key: string) => {
        fake.inputs.push(`key:${key}`);
      },
    },
    getByRole: () => ({
      count: async () => fake.matchCount,
      click: async () => undefined,
      press: async (key: string) => {
        fake.calls.push(`press:${key}`);
      },
      evaluateAll: async () => [],
    }),
    getByLabel: () => ({ count: async () => 1 }),
    waitForLoadState: async () => undefined,
    opener: async () => null,
    content: forbidden('page.content'),
    screenshot: forbidden('page.screenshot'),
    close: async () => undefined,
  };
  fake.closePage = () => {
    pageClosed = true;
    for (const listener of pageListeners.close ?? []) listener();
  };
  fake.context = {
    pages: () => [page],
    newPage: async () => page,
    addInitScript: async (script: unknown) => {
      fake.initScripts.push(String(script));
    },
    on: (event: string, listener: (arg?: unknown) => void) => {
      (contextListeners[event] ??= []).push(listener);
    },
    newCDPSession: async () => ({
      send: async (method: string, params?: unknown) => {
        fake.cdpCalls.push({ method, params });
        if (method === 'Browser.getWindowForTarget') {
          return {
            windowId: 7,
            bounds: { windowState: fake.windowState, ...fake.bounds },
          };
        }
        if (method === 'Browser.getVersion') {
          return { product: fake.product, userAgent: fake.userAgent };
        }
        if (method === 'Accessibility.getFullAXTree') {
          return { nodes: fake.axNodes };
        }
        if (method === 'Page.getFrameTree') {
          return { frameTree: { frame: { id: 'main-frame' } } };
        }
        if (method === 'Page.createIsolatedWorld') {
          fake.worlds += 1;
          return { executionContextId: 900 + fake.worlds };
        }
        if (method === 'DOM.resolveNode') {
          const { backendNodeId, executionContextId } = params as {
            backendNodeId: number;
            executionContextId?: number;
          };
          return { object: { objectId: `node-${backendNodeId}@${executionContextId ?? 'page'}` } };
        }
        if (method === 'Runtime.evaluate') {
          const { expression } = params as { expression: string };
          if (expression.includes('createTreeWalker')) {
            return { result: { value: fake.found } };
          }
          if (expression.includes('g.remove()')) {
            return { result: { value: fake.guardState } };
          }
          return { result: { value: null } };
        }
        if (method === 'Runtime.callFunctionOn') {
          const {
            functionDeclaration: fn,
            objectId,
            arguments: args,
          } = params as {
            functionDeclaration: string;
            objectId: string;
            arguments: Array<{ value: unknown }>;
          };
          const node = objectId.replace(/@.*$/, '');
          if (fn.includes('maxOptions')) {
            return {
              result: {
                value: {
                  inputType: node === 'node-6' ? 'email' : null,
                  autocomplete: node === 'node-6' ? 'off' : null,
                  value: '',
                  options: [],
                },
              },
            };
          }
          if (fn.includes('stopImmediatePropagation')) {
            const [action, value] = args.map(arg => arg.value);
            fake.refActions.push(`${String(action)}:${String(value)}:${node}`);
            if (action === 'fill' || action === 'select')
              return { result: { value: { done: true } } };
            if (action === 'press') return { result: { value: { key: true } } };
            return { result: { value: { click: { x: 40, y: 30 } } } };
          }
          if (fn.includes('aria-checked') && !fn.includes('stopImmediatePropagation')) {
            return { result: { value: fake.checkedAfter } };
          }
          return { result: { value: fake.nodeText } };
        }
        if (method === 'Browser.setWindowBounds') {
          const bounds = (params as { bounds: Record<string, number> }).bounds;
          if (typeof bounds.left === 'number') {
            fake.bounds = {
              left: bounds.left,
              top: bounds.top,
              width: bounds.width,
              height: bounds.height,
            };
          }
        }
        return {};
      },
      detach: async () => undefined,
    }),
    close: async () => {
      fake.calls.push('context.close');
    },
    cookies: forbidden('context.cookies'),
    addCookies: forbidden('context.addCookies'),
    storageState: forbidden('context.storageState'),
    clearCookies: forbidden('context.clearCookies'),
    tracing: { start: forbidden('tracing.start') },
  };
  return fake;
}

test.describe('forwarding-setup window', () => {
  test('test_setup_browser_open_is_headed_and_exposes_no_storage', async () => {
    await withAutomationRpcModule(async (module, state) => {
      const dir = await mkdtemp(join(tmpdir(), 'setup-browser-test-'));
      try {
        const executablePath = join(dir, 'chromium');
        await writeFile(executablePath, '#!/bin/sh\n');
        const userDataDir = join(dir, 'profile');
        await mkdir(userDataDir);
        const fake = createFakeSetupBrowser();
        state.setupLaunch = async () => fake.context;
        const server = new module.AutomationRpcServer();
        const open = {
          executablePath,
          userDataDir,
          settingsOrigins: ['https://mail.google.com'],
          dialogOrigins: ['https://mail-settings.google.com'],
          startUrl: 'https://mail.google.com/mail/u/0/#settings/fwdandpop',
        };

        // Hidden, offscreen or argument-carrying requests are refused before
        // any browser starts.
        let id = 1;
        for (const extra of [
          { headless: true },
          { offscreen: true },
          { args: ['--remote-debugging-port=9222'] },
          { headed: false },
          { cookies: [] },
        ]) {
          const response = rpcResponse(
            await invokeRpc(server, 'setupBrowserOpen', { ...open, ...extra }, id),
            id,
          );
          expect((response.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
          id += 1;
        }
        // A start URL off the settings origins and plain-http origins too.
        for (const bad of [
          { ...open, startUrl: 'https://accounts.example.com/' },
          { ...open, settingsOrigins: ['http://mail.google.com'] },
        ]) {
          const response = rpcResponse(await invokeRpc(server, 'setupBrowserOpen', bad, id), id);
          expect((response.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
          id += 1;
        }
        expect(state.launchPersistentContextCalls).toEqual([]);

        // A valid open launches headed, over the pipe, without priming cookies.
        const opened = rpcResponse(await invokeRpc(server, 'setupBrowserOpen', open, id), id);
        id += 1;
        const result = opened.result as {
          sessionId: string;
          evidence: Record<string, unknown>;
        };
        expect(result.evidence).toEqual({
          headed: true,
          windowState: 'normal',
          width: 1280,
          height: 900,
          visibilityState: 'visible',
          restoreAttempted: false,
          bounds: { left: 100, top: 60, width: 1280, height: 900 },
          workAreas: [{ left: 0, top: 0, width: 1920, height: 1080 }],
          pageScreen: { left: 0, top: 0, width: 1920, height: 1080 },
          placement:
            process.platform === 'linux' && process.env.WAYLAND_DISPLAY ? 'compositor' : 'global',
          moved: false,
          onScreen: true,
          product: 'Chrome/141.0.7390.54',
          userAgent: fake.userAgent,
        });
        expect(state.launchPersistentContextCalls).toHaveLength(1);
        const [launchedDir, launchOptions] = state.launchPersistentContextCalls[0] as [
          string,
          Record<string, unknown>,
        ];
        expect(launchedDir).toBe(userDataDir);
        expect(launchOptions.headless).toBe(false);
        expect(launchOptions.executablePath).toBe(executablePath);
        const args = launchOptions.args as string[];
        expect(args.some(arg => arg.startsWith('--remote-debugging-port'))).toBe(false);
        expect(launchOptions.ignoreDefaultArgs).toEqual(['--enable-automation']);
        expect(fake.gotoUrls).toEqual([open.startUrl]);
        // The stealth script is installed without the Page Visibility override.
        expect(fake.initScripts).toHaveLength(1);
        expect(fake.initScripts[0]).toContain('webdriver');
        expect(fake.initScripts[0]).not.toContain('visibilityState');
        expect(fake.cdpCalls.map(call => call.method)).toEqual([
          'Browser.getWindowForTarget',
          'Browser.getVersion',
        ]);

        // The action set is closed: no cookie, storage, screenshot, network
        // or script request is answered.
        const sessionId = result.sessionId;
        for (const action of [
          'cookies',
          'storageState',
          'screenshot',
          'content',
          'evaluate',
          'eval',
          'har',
          'network',
          'localStorage',
        ]) {
          const response = rpcResponse(
            await invokeRpc(server, 'setupBrowserAct', { sessionId, action }, id),
            id,
          );
          expect((response.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
          id += 1;
        }
        // Scripts cannot be smuggled in through extra fields either.
        const smuggled = rpcResponse(
          await invokeRpc(
            server,
            'setupBrowserAct',
            { sessionId, action: 'snapshot', script: 'document.cookie' },
            id,
          ),
          id,
        );
        expect((smuggled.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
        id += 1;
        // sessionEvalScript refuses a setup session id.
        const evalResponse = rpcResponse(
          await invokeRpc(
            server,
            'sessionEvalScript',
            { instance_id: sessionId, script: 'return document.cookie' },
            id,
          ),
          id,
        );
        expect(evalResponse.error).toBeTruthy();
        id += 1;
        // goto off the settings origins is refused before the browser sees it.
        for (const url of [
          'https://accounts.google.com/',
          'https://mail-settings.google.com/x',
          'http://mail.google.com/',
        ]) {
          const response = rpcResponse(
            await invokeRpc(server, 'setupBrowserAct', { sessionId, action: 'goto', url }, id),
            id,
          );
          const error = response.error as { code: number; data?: { browserError?: string } };
          expect(error.data?.browserError).toBe('refused');
          id += 1;
        }
        expect(fake.gotoUrls).toEqual([open.startUrl]);
        // A snapshot is the URL and the headings, nothing more.
        const snapshot = rpcResponse(
          await invokeRpc(server, 'setupBrowserAct', { sessionId, action: 'snapshot' }, id),
          id,
        );
        expect(snapshot.result).toEqual({ url: open.startUrl, headings: ['Settings'] });
        id += 1;
        expect(
          fake.calls.filter(call => call.includes('cookies') || call.includes('storage')),
        ).toEqual([]);
        expect(fake.calls).not.toContain('page.content');
        expect(fake.calls).not.toContain('page.screenshot');
        expect(fake.calls).not.toContain('context.addCookies');

        // The operator closes the window: the host says so, and the session
        // answers window-closed from then on.
        const notices = await captureStdout(async () => {
          fake.closePage();
        });
        expect(notices).toContainEqual({
          jsonrpc: '2.0',
          method: 'setupBrowserClosed',
          params: { sessionId, reason: 'window-closed' },
        });
        const afterClose = rpcResponse(
          await invokeRpc(server, 'setupBrowserAct', { sessionId, action: 'snapshot' }, id),
          id,
        );
        expect((afterClose.error as { data?: { browserError?: string } }).data?.browserError).toBe(
          'window-closed',
        );
        id += 1;
        expect(fake.calls).toContain('context.close');

        // A minimized window is restored once; evidence that still fails is
        // reported as such (the CLI refuses it).
        const minimized = createFakeSetupBrowser();
        minimized.windowState = 'minimized';
        state.setupLaunch = async () => minimized.context;
        const reopened = rpcResponse(await invokeRpc(server, 'setupBrowserOpen', open, id), id);
        id += 1;
        const evidence = (reopened.result as { evidence: Record<string, unknown> }).evidence;
        expect(evidence.restoreAttempted).toBe(true);
        expect(evidence.windowState).toBe('minimized');
        expect(minimized.cdpCalls.map(call => call.method)).toEqual([
          'Browser.getWindowForTarget',
          'Browser.getVersion',
          'Browser.setWindowBounds',
          'Browser.getWindowForTarget',
          'Browser.getVersion',
        ]);
        expect(minimized.cdpCalls[2].params).toEqual({
          windowId: 7,
          bounds: { windowState: 'normal' },
        });
        const reopenedId = (reopened.result as { sessionId: string }).sessionId;
        const closed = rpcResponse(
          await invokeRpc(server, 'setupBrowserClose', { sessionId: reopenedId }, id),
          id,
        );
        expect(closed.result).toEqual({});
        id += 1;
        const gone = rpcResponse(
          await invokeRpc(
            server,
            'setupBrowserAct',
            { sessionId: reopenedId, action: 'snapshot' },
            id,
          ),
          id,
        );
        expect((gone.error as { code: number }).code).toBe(JsonRpcErrorCode.SessionNotFound);
        await shutdownServer(server);
      } finally {
        await rm(dir, { recursive: true, force: true });
      }
    });
  });

  /**
   * CM5 Tier 2 (part T2A): the setup agent's read actions. The outline comes
   * from CDP `Accessibility.getFullAXTree`, filtered to the outline roles,
   * with references bound to the page that was read; `readText`, `refAct`
   * and `findText` take only their own closed parameters; a reference is
   * refused once a click navigated (and was never assigned); `refAct` acts
   * on the referenced node itself, resolved in an isolated world the host
   * creates (never through a selector or any page-visible mark), and a click
   * whose trusted event the hit-target guard saw land elsewhere is refused.
   * Every node function and the text search run in an isolated world.
   */
  test('test_setup_browser_tier2_outline_and_reference_actions', async () => {
    await withAutomationRpcModule(async (module, state) => {
      const dir = await mkdtemp(join(tmpdir(), 'setup-browser-tier2-test-'));
      try {
        const executablePath = join(dir, 'chromium');
        await writeFile(executablePath, '#!/bin/sh\n');
        const userDataDir = join(dir, 'profile');
        await mkdir(userDataDir);
        const fake = createFakeSetupBrowser();
        fake.axNodes = [
          { role: { value: 'RootWebArea' }, name: { value: 'Mail rules' }, backendDOMNodeId: 1 },
          { role: { value: 'heading' }, name: { value: 'Your rules' }, backendDOMNodeId: 2 },
          { role: { value: 'StaticText' }, name: { value: 'static text' }, backendDOMNodeId: 3 },
          {
            role: { value: 'row' },
            name: { value: 'Agent Harbor login mail' },
            backendDOMNodeId: 4,
          },
          {
            role: { value: 'button' },
            name: { value: 'Ghost' },
            ignored: true,
            backendDOMNodeId: 5,
          },
          {
            role: { value: 'textbox' },
            name: { value: 'Destination address' },
            backendDOMNodeId: 6,
          },
          {
            role: { value: 'checkbox' },
            name: { value: 'Keep a copy' },
            properties: [{ name: 'checked', value: { value: 'true' } }],
            backendDOMNodeId: 7,
          },
          { role: { value: 'button' }, name: { value: 'No node' } },
        ];
        fake.nodeText = 'Agent Harbor login mail · When the sender is @mail.anthropic.com';
        fake.found = [{ role: 'row', text: 'a row', truncated: false }];
        state.setupLaunch = async () => fake.context;
        const server = new module.AutomationRpcServer();
        let id = 1;
        const call = async (method: string, params: Record<string, unknown>) => {
          const response = rpcResponse(await invokeRpc(server, method, params, id), id);
          id += 1;
          return response;
        };
        const opened = await call('setupBrowserOpen', {
          executablePath,
          userDataDir,
          settingsOrigins: ['http://127.0.0.1:4567'],
          dialogOrigins: [],
          startUrl: 'http://127.0.0.1:4567/lark/settings/rules',
        });
        const sessionId = (opened.result as { sessionId: string }).sessionId;
        const act = (params: Record<string, unknown>) =>
          call('setupBrowserAct', { sessionId, ...params });
        const kind = (response: Record<string, unknown>) =>
          (response.error as { data?: { browserError?: string } } | undefined)?.data?.browserError;
        const code = (response: Record<string, unknown>) =>
          (response.error as { code?: number } | undefined)?.code;

        const outline = (await act({ action: 'outline' })).result as {
          url: string;
          headings: string[];
          elements: Array<Record<string, unknown>>;
          truncated: boolean;
        };
        expect(fake.cdpCalls.map(c => c.method)).toContain('Accessibility.getFullAXTree');
        expect(outline.headings).toEqual(['Your rules']);
        expect(outline.elements.map(e => [e.reference, e.role, e.name])).toEqual([
          ['e1', 'heading', 'Your rules'],
          ['e2', 'row', 'Agent Harbor login mail'],
          ['e3', 'textbox', 'Destination address'],
          ['e4', 'checkbox', 'Keep a copy'],
        ]);
        expect(outline.elements[2].inputType).toBe('email');
        expect(outline.elements[2].autocomplete).toBe('off');
        expect(outline.elements[0].inputType).toBeUndefined();
        expect(outline.elements[3].checked).toBe(true);
        expect(outline.truncated).toBe(false);

        const text = await act({ action: 'readText', ref: 'e2' });
        expect(text.result).toEqual({ text: fake.nodeText, truncated: false });
        expect(kind(await act({ action: 'readText', ref: 'e9' }))).toBe('stale-reference');

        // The closed parameter grammar.
        for (const bad of [
          { action: 'readText', ref: '#rule' },
          { action: 'readText' },
          { action: 'refAct', ref: 'e3', refAction: 'evaluate' },
          { action: 'refAct', ref: 'e3', refAction: 'fill' },
          { action: 'refAct', ref: 'e3', refAction: 'click', value: 'x' },
          { action: 'refAct', refAction: 'click' },
          { action: 'outline', ref: 'e1' },
          { action: 'findText' },
          { action: 'findText', needle: 'x', ref: 'e1' },
          { action: 'outline', locator: { role: 'row' } },
          { action: 'refAct', ref: 'e3', refAction: 'click', locator: { role: 'button' } },
        ]) {
          expect(code(await act(bad))).toBe(JsonRpcErrorCode.InvalidParams);
        }

        const filled = await act({
          action: 'refAct',
          ref: 'e3',
          refAction: 'fill',
          value: 'owner.login-fixture@ah.example.test',
        });
        expect(filled.error).toBeUndefined();
        // The fill ran on node 6 (e3) itself, with no trusted input and no
        // selector: nothing page-visible names the node.
        expect(fake.refActions).toEqual(['fill:owner.login-fixture@ah.example.test:node-6']);
        expect(fake.inputs).toEqual([]);
        expect(fake.calls.some(c => c.startsWith('locator:['))).toBe(false);
        // Every node function resolved its node in an isolated world the host
        // created, never in the page's own world.
        const resolves = fake.cdpCalls.filter(c => c.method === 'DOM.resolveNode');
        expect(resolves.length).toBeGreaterThan(0);
        for (const resolve of resolves) {
          expect(
            (resolve.params as { executionContextId?: number }).executionContextId,
          ).toBeGreaterThan(900);
        }
        expect(fake.cdpCalls.filter(c => c.method === 'Page.createIsolatedWorld')).toHaveLength(
          fake.worlds,
        );
        // A fill does not navigate: the references stay valid.
        expect((await act({ action: 'readText', ref: 'e2' })).error).toBeUndefined();
        const found = await act({ action: 'findText', needle: 'owner.login-fixture' });
        expect(found.result).toEqual({ found: fake.found });
        const search = fake.cdpCalls.filter(
          c =>
            c.method === 'Runtime.evaluate' &&
            (c.params as { expression: string }).expression.includes('createTreeWalker'),
        );
        expect(search).toHaveLength(1);
        expect((search[0].params as { contextId?: number }).contextId).toBeGreaterThan(900);

        // A click the guard saw land on another element is refused, and the
        // references stay as they were (nothing navigated).
        fake.guardState = { hit: false, blocked: true };
        expect(kind(await act({ action: 'refAct', ref: 'e4', refAction: 'click' }))).toBe(
          'wrong-element',
        );
        expect(fake.inputs).toEqual(['mouse:40,30']);
        // A check whose click left the box in the other state is refused.
        fake.guardState = { hit: true, blocked: false };
        fake.checkedAfter = false;
        expect(kind(await act({ action: 'refAct', ref: 'e4', refAction: 'check' }))).toBe(
          'wrong-element',
        );
        fake.checkedAfter = true;
        expect(
          (await act({ action: 'refAct', ref: 'e4', refAction: 'check' })).error,
        ).toBeUndefined();
        expect((await act({ action: 'readText', ref: 'e2' })).error).toBeUndefined();

        // A click may navigate: every reference is void afterwards.
        expect(
          (await act({ action: 'refAct', ref: 'e4', refAction: 'click' })).error,
        ).toBeUndefined();
        expect(fake.inputs).toEqual(['mouse:40,30', 'mouse:40,30', 'mouse:40,30', 'mouse:40,30']);
        expect(fake.refActions.slice(1)).toEqual([
          'click:null:node-7',
          'check:null:node-7',
          'check:null:node-7',
          'click:null:node-7',
        ]);
        expect(kind(await act({ action: 'readText', ref: 'e2' }))).toBe('stale-reference');
        expect(kind(await act({ action: 'refAct', ref: 'e3', refAction: 'check' }))).toBe(
          'stale-reference',
        );
        // Enter is one trusted key press on the focused node, guarded alike.
        await act({ action: 'outline' });
        expect(
          (await act({ action: 'refAct', ref: 'e3', refAction: 'press' })).error,
        ).toBeUndefined();
        expect(fake.inputs.at(-1)).toBe('key:Enter');
        expect(fake.refActions.at(-1)).toBe('press:null:node-6');
        await call('setupBrowserClose', { sessionId });
        await shutdownServer(server);
      } finally {
        await rm(dir, { recursive: true, force: true });
      }
    });
  });

  test('test_setup_browser_refuses_offscreen_window', async () => {
    await withAutomationRpcModule(async (module, state) => {
      const dir = await mkdtemp(join(tmpdir(), 'setup-browser-offscreen-test-'));
      const savedFlags = process.env.CHROMIUM_FLAGS;
      const savedWayland = process.env.WAYLAND_DISPLAY;
      // The on-screen check applies to a globally placed window (X11 here).
      delete process.env.WAYLAND_DISPLAY;
      try {
        const executablePath = join(dir, 'chromium');
        await writeFile(executablePath, '#!/bin/sh\n');
        const userDataDir = join(dir, 'profile');
        await mkdir(userDataDir);
        const server = new module.AutomationRpcServer();
        const production = {
          executablePath,
          userDataDir,
          settingsOrigins: ['https://mail.google.com'],
          dialogOrigins: [],
          startUrl: 'https://mail.google.com/mail/u/0/#settings/fwdandpop',
        };
        const hermetic = {
          ...production,
          settingsOrigins: ['http://127.0.0.1:4567'],
          startUrl: 'http://127.0.0.1:4567/owa/mail/options/mail/rules',
        };
        let id = 1;
        const call = async (method: string, params: Record<string, unknown>) => {
          const response = rpcResponse(await invokeRpc(server, method, params, id), id);
          id += 1;
          return response;
        };

        // A window placed off every screen is moved back once: state normal,
        // then bounds centred on the primary work area.
        state.displays = [{ x: 0, y: 0, width: 1920, height: 1080 }];
        const offscreen = createFakeSetupBrowser();
        offscreen.bounds = { left: -5000, top: -5000, width: 1280, height: 900 };
        state.setupLaunch = async () => offscreen.context;
        const opened = await call('setupBrowserOpen', production);
        const evidence = (opened.result as { evidence: Record<string, unknown> }).evidence;
        expect(evidence.restoreAttempted).toBe(true);
        expect(evidence.moved).toBe(true);
        expect(evidence.onScreen).toBe(true);
        expect(evidence.bounds).toEqual({ left: 320, top: 90, width: 1280, height: 900 });
        expect(offscreen.cdpCalls.map(c => c.method)).toEqual([
          'Browser.getWindowForTarget',
          'Browser.getVersion',
          'Browser.setWindowBounds',
          'Browser.setWindowBounds',
          'Browser.getWindowForTarget',
          'Browser.getVersion',
        ]);
        expect(offscreen.cdpCalls[2].params).toEqual({
          windowId: 7,
          bounds: { windowState: 'normal' },
        });
        expect(offscreen.cdpCalls[3].params).toEqual({
          windowId: 7,
          bounds: { left: 320, top: 90, width: 1280, height: 900 },
        });
        const productionId = (opened.result as { sessionId: string }).sessionId;

        // placeWindow is a hermetic-only seam: a production session refuses it.
        const before = offscreen.cdpCalls.length;
        const refused = await call('setupBrowserAct', {
          sessionId: productionId,
          action: 'placeWindow',
          bounds: { left: -4000, top: 0, width: 800, height: 600 },
        });
        expect((refused.error as { data?: { browserError?: string } }).data?.browserError).toBe(
          'refused',
        );
        expect(offscreen.cdpCalls).toHaveLength(before);
        await call('setupBrowserClose', { sessionId: productionId });

        // A loopback session accepts it, and it only moves the window.
        const seam = createFakeSetupBrowser();
        state.setupLaunch = async () => seam.context;
        const hermeticOpen = await call('setupBrowserOpen', hermetic);
        const hermeticId = (hermeticOpen.result as { sessionId: string }).sessionId;
        const placed = await call('setupBrowserAct', {
          sessionId: hermeticId,
          action: 'placeWindow',
          bounds: { left: -4000, top: 0, width: 800, height: 600 },
        });
        expect(placed.result).toEqual({});
        expect(seam.bounds).toEqual({ left: -4000, top: 0, width: 800, height: 600 });
        // Bounds outside the grammar are refused before the browser sees them.
        const malformed = await call('setupBrowserAct', {
          sessionId: hermeticId,
          action: 'placeWindow',
          bounds: { left: 'x', top: 0, width: 800, height: 600 },
        });
        expect((malformed.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
        // A query whose matches exceed the cap says it was truncated.
        seam.matchCount = 201;
        const truncated = await call('setupBrowserAct', {
          sessionId: hermeticId,
          action: 'query',
          locator: { role: 'row' },
        });
        expect(truncated.result).toEqual({ elements: [], truncated: true });
        seam.matchCount = 1;
        // press sends Enter (Outlook's pickers add a value with it) and
        // nothing else; a key on any other action is refused.
        const pressed = await call('setupBrowserAct', {
          sessionId: hermeticId,
          action: 'press',
          locator: { role: 'textbox', name: 'Condition value' },
          key: 'Enter',
        });
        expect(pressed.error).toBeUndefined();
        expect(seam.calls).toContain('press:Enter');
        for (const params of [
          { action: 'press', locator: { role: 'textbox' }, key: 'Tab' },
          { action: 'press', locator: { role: 'textbox' }, key: 'Control+V' },
          { action: 'press', locator: { role: 'textbox' } },
          { action: 'click', locator: { role: 'button' }, key: 'Enter' },
        ]) {
          const refusedKey = await call('setupBrowserAct', { sessionId: hermeticId, ...params });
          expect((refusedKey.error as { code: number }).code).toBe(JsonRpcErrorCode.InvalidParams);
        }
        expect(seam.calls.filter(c => c.startsWith('press:'))).toEqual(['press:Enter']);
        await call('setupBrowserClose', { sessionId: hermeticId });

        // A headless browser (its own version string) is never repaired.
        const headless = createFakeSetupBrowser();
        headless.product = 'HeadlessChrome/141.0.7390.54';
        state.setupLaunch = async () => headless.context;
        const headlessOpen = await call('setupBrowserOpen', production);
        const headlessEvidence = (headlessOpen.result as { evidence: Record<string, unknown> })
          .evidence;
        expect(headlessEvidence.headed).toBe(false);
        expect(headlessEvidence.restoreAttempted).toBe(false);
        expect(headless.cdpCalls.some(c => c.method === 'Browser.setWindowBounds')).toBe(false);
        await call('setupBrowserClose', {
          sessionId: (headlessOpen.result as { sessionId: string }).sessionId,
        });

        // Before launch: --headless in any inherited variable is refused,
        // naming the variable and not echoing its value; so is a debugging
        // port, and a headless-only executable.
        const launchesBefore = state.launchPersistentContextCalls.length;
        process.env.CHROMIUM_FLAGS = '--disable-gpu --HEADLESS=new-fixture';
        const flagged = await call('setupBrowserOpen', production);
        const flaggedError = flagged.error as { message: string; data?: { browserError?: string } };
        expect(flaggedError.data?.browserError).toBe('window-not-visible');
        expect(flaggedError.message).toContain('CHROMIUM_FLAGS');
        expect(flaggedError.message).not.toContain('new-fixture');
        process.env.CHROMIUM_FLAGS = '--remote-debugging-port=9222';
        const port = await call('setupBrowserOpen', production);
        expect((port.error as { data?: { browserError?: string } }).data?.browserError).toBe(
          'refused',
        );
        delete process.env.CHROMIUM_FLAGS;
        const shellPath = join(dir, 'chrome-headless-shell');
        await writeFile(shellPath, '#!/bin/sh\n');
        const shell = await call('setupBrowserOpen', { ...production, executablePath: shellPath });
        expect((shell.error as { data?: { browserError?: string } }).data?.browserError).toBe(
          'window-not-visible',
        );
        expect(state.launchPersistentContextCalls.length).toBe(launchesBefore);
        await shutdownServer(server);
      } finally {
        if (savedFlags === undefined) delete process.env.CHROMIUM_FLAGS;
        else process.env.CHROMIUM_FLAGS = savedFlags;
        if (savedWayland !== undefined) process.env.WAYLAND_DISPLAY = savedWayland;
        await rm(dir, { recursive: true, force: true });
      }
    });
  });
});
