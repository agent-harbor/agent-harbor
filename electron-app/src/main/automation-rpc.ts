/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * JSON-RPC 2.0 server for Electron automation mode.
 *
 * This module implements an RPC server that allows external processes (like cloud-worker)
 * to control the Electron app for browser automation sessions. Communication is done over
 * stdio using newline-delimited JSON (NDJSON).
 *
 * Protocol: JSON-RPC 2.0 (https://www.jsonrpc.org/specification)
 *
 * @module automation-rpc
 */

import {
  app,
  BrowserWindow,
  session as electronSession,
  type NativeImage,
  type Rectangle,
  type Session,
} from 'electron';
import { createInterface, Interface } from 'readline';
import { createDecipheriv, createHmac, randomUUID } from 'crypto';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
// `node:sqlite` is loaded lazily at call time (see loadDatabaseSyncCtor). It is a
// Node.js 22.5+ / 24 stable builtin and does NOT exist in the Node.js runtime
// bundled with Electron 33.x (Node 20). A top-level static import here would
// force ESM resolution at module init and crash EVERY Electron launch with
// `ERR_UNKNOWN_BUILTIN_MODULE: node:sqlite` — even though only the Linux
// Chromium-cookie priming path (best-effort, wrapped in try/catch) uses it.
// Keeping the reference behind a runtime lookup means the main GUI, the tests,
// and non-Linux automation flows load fine on Node 20, and the Linux cookie
// path degrades to "no cookies imported" when sqlite is unavailable.
type DatabaseSyncCtor = new (
  path: string,
  options?: { readOnly?: boolean },
) => {
  prepare(sql: string): { get(): unknown; all(): unknown[] };
  close(): void;
};
let cachedDatabaseSyncCtor: DatabaseSyncCtor | null | undefined;
function loadDatabaseSyncCtor(): DatabaseSyncCtor | null {
  if (cachedDatabaseSyncCtor !== undefined) {
    return cachedDatabaseSyncCtor;
  }
  try {
    const req = createRequire(import.meta.url);
    const mod = req('node:sqlite') as { DatabaseSync?: DatabaseSyncCtor };
    cachedDatabaseSyncCtor = mod.DatabaseSync ?? null;
  } catch {
    cachedDatabaseSyncCtor = null;
  }
  return cachedDatabaseSyncCtor;
}
import {
  chmodSync,
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  realpathSync,
  statSync,
  type Stats,
} from 'fs';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'path';
import vm from 'node:vm';
import { chromium, type Browser, type BrowserContext, type Frame, type Page } from 'playwright';
import { type AutomationShell } from './browser-automation/automation-shell';
import { AutomationStdioLink, armShutdownDeadline } from './automation-stdio';
import {
  ChatServiceAdapter,
  ChatError,
  ChatGptAdapter,
  ClaudeAdapter,
  GeminiAdapter,
  GrokAdapter,
  SUPPORTED_CHROMIUM_MAJOR_RANGE,
  chatStreamEventToJson,
  chatSummaryToJson,
  type ChatSummaryJson,
  detectAutomationBrowserRuntime,
  isSupportedAutomationBrowserRuntime,
} from './browser-automation/adapters';
import {
  assignExchangeTimesToTurns,
  fetchGeminiExchangeTimes,
} from './browser-automation/adapters/gemini/history-rpc';
import { applySidebarRankTimes } from './browser-automation/backfill-times';

// ============================================================================
// JSON-RPC 2.0 Types
// ============================================================================

/**
 * JSON-RPC 2.0 request object.
 * @see https://www.jsonrpc.org/specification#request_object
 */
export interface JsonRpcRequest {
  jsonrpc: '2.0';
  method: string;
  params?: unknown;
  id?: string | number | null;
}

/**
 * JSON-RPC 2.0 successful response object.
 * @see https://www.jsonrpc.org/specification#response_object
 */
export interface JsonRpcSuccessResponse {
  jsonrpc: '2.0';
  result: unknown;
  id: string | number | null;
}

/**
 * JSON-RPC 2.0 error codes.
 * @see https://www.jsonrpc.org/specification#error_object
 */
export enum JsonRpcErrorCode {
  /** Invalid JSON was received by the server. */
  ParseError = -32700,
  /** The JSON sent is not a valid Request object. */
  InvalidRequest = -32600,
  /** The method does not exist or is not available. */
  MethodNotFound = -32601,
  /** Invalid method parameter(s). */
  InvalidParams = -32602,
  /** Internal JSON-RPC error. */
  InternalError = -32603,
  /** Reserved for implementation-defined server-errors: Session not found. */
  SessionNotFound = -32000,
  /** Reserved for implementation-defined server-errors: Session error. */
  SessionError = -32001,
  /** Reserved for implementation-defined server-errors: Invalid provider. */
  InvalidProvider = -32002,
  /** Reserved for implementation-defined server-errors: Authentication failed. */
  AuthenticationFailed = -32003,
  /** Reserved for implementation-defined server-errors: Research timeout. */
  ResearchTimeout = -32004,
  /** Reserved for implementation-defined server-errors: Streaming error. */
  StreamingError = -32005,
}

/**
 * JSON-RPC 2.0 error object.
 */
export interface JsonRpcError {
  code: JsonRpcErrorCode | number;
  message: string;
  data?: unknown;
}

/**
 * JSON-RPC 2.0 error response object.
 */
export interface JsonRpcErrorResponse {
  jsonrpc: '2.0';
  error: JsonRpcError;
  id: string | number | null;
}

export type JsonRpcResponse = JsonRpcSuccessResponse | JsonRpcErrorResponse;

// ============================================================================
// Automation Session Types
// ============================================================================

/** Supported cloud provider identifiers. */
export type ProviderType =
  | 'chatgpt'
  | 'claude'
  | 'gemini'
  | 'grok'
  | 'copilot'
  | 'cursor'
  | 'jules';

/** Provider URL mappings. */
export const PROVIDER_URLS: Record<ProviderType, string> = {
  chatgpt: 'https://chatgpt.com',
  claude: 'https://claude.ai',
  gemini: 'https://gemini.google.com',
  grok: 'https://x.com/i/grok',
  copilot: 'https://copilot.microsoft.com',
  cursor: 'https://cursor.com',
  jules: 'https://jules.ai',
};

/**
 * Per-provider TEMPORARY / incognito start URLs (`ah ask --incognito` /
 * `--temporary`). A temporary chat opens a no-memory, no-history conversation:
 * the model neither reads nor writes cross-conversation memory (e.g. ChatGPT's
 * Memory) and the chat is not saved to history — isolating each query. Only
 * providers that expose a temporary mode are listed; a provider absent from
 * this map has no temporary URL, so `incognito` falls back to the normal URL
 * (with a diagnostic emitted at the call site).
 */
export const TEMPORARY_CHAT_URLS: Partial<Record<ProviderType, string>> = {
  chatgpt: 'https://chatgpt.com/?temporary-chat=true',
};

const AGENT_BROWSER_PROFILES_DIR_ENV = 'AGENT_BROWSER_PROFILES_DIR';
const PROVIDER_URL_OVERRIDES_ENV = 'AH_AUTOMATION_PROVIDER_URL_OVERRIDES';
const PROFILE_NAME_PATTERN = /^[a-z0-9][a-z0-9-_@.]{0,62}$/;
const DEFAULT_BROWSER_VIEWPORT_WIDTH = 1280;
const DEFAULT_BROWSER_VIEWPORT_HEIGHT = 900;
const MAX_BROWSER_VIEWPORT_DIMENSION = 8192;
const MAX_AUTOMATION_SESSION_TIMEOUT_MS = 300_000;
const MAX_SCRIPT_TIMEOUT_MS = 300_000;
// Browser operations use the caller's exact script deadline. Give their typed
// timeout errors a short window to settle before the temporary window closes
// or the generic script watchdog fires. The RPC client has a larger transport
// grace around this worker call.
const SCRIPT_COMPLETION_GRACE_MS = 250;
const MAX_SCRIPT_MEMORY_CAP_BYTES = 512 * 1024 * 1024;
const MAX_LOGIN_TIMEOUT_SECS = 3600;
const MAX_VERIFY_LOGIN_TIMEOUT_SECS = 300;
const AUTOMATION_PROCESS_STARTED_AT_MS = Date.now();
const MAX_CHROMIUM_COOKIE_DB_BYTES = 64 * 1024 * 1024;
const MAX_CHROMIUM_COOKIE_ROWS = 10_000;
const MAX_CHROMIUM_COOKIE_NAME_BYTES = 1024;
const MAX_CHROMIUM_COOKIE_VALUE_BYTES = 8192;

function writeProtocolSafeDiagnostic(message: string): void {
  process.stderr.write(`${message}\n`);
}

function formatUnknownError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Stealth / "look like an ordinary browser" init script, applied before any page
 * script runs (Playwright `addInitScript`). The automation browser is a real
 * Chromium, but a few residual tells make sites (notably Google's OAuth
 * "secure browsers" check, and chatgpt.com's edge) treat it as automation:
 *
 * - `navigator.webdriver === true` — set because the window is driven over CDP.
 * - **Broken/absent WebGL** — on headless/no-GPU hosts the browser previously ran
 *   with `--disable-gpu`, so `canvas.getContext('webgl')` returned `null`; a real
 *   desktop Chrome always has WebGL. The browser now runs software WebGL
 *   (SwiftShader), whose `UNMASKED_RENDERER` string ("SwiftShader"/"llvmpipe") is
 *   itself a software-rendering tell, so we present a plausible hardware GPU.
 * - Missing `window.chrome.runtime`, a duplicated `navigator.languages` entry, and
 *   backgrounded Page Visibility (the window is offscreen) are lesser tells.
 *
 * Kept as a single self-contained function so it serializes cleanly for
 * `addInitScript` (no external references).
 */
const STEALTH_INIT_SCRIPT = () => {
  try {
    Object.defineProperty(navigator, 'webdriver', { configurable: true, get: () => false });
  } catch {
    /* ignore */
  }
  // A plausible desktop GPU so WebGL fingerprinting doesn't see SwiftShader/llvmpipe.
  try {
    const VENDOR = 0x9245; // UNMASKED_VENDOR_WEBGL
    const RENDERER = 0x9246; // UNMASKED_RENDERER_WEBGL
    const spoofVendor = 'Google Inc. (Intel)';
    const spoofRenderer =
      'ANGLE (Intel, Mesa Intel(R) UHD Graphics (CML GT2), OpenGL 4.6 (Core Profile))';
    const patch = (proto: { prototype: { getParameter: (p: number) => unknown } } | undefined) => {
      if (!proto || !proto.prototype || !proto.prototype.getParameter) return;
      const orig = proto.prototype.getParameter;
      proto.prototype.getParameter = function (param: number) {
        if (param === VENDOR) return spoofVendor;
        if (param === RENDERER) return spoofRenderer;
        return orig.call(this, param);
      };
    };
    patch((globalThis as any).WebGLRenderingContext);
    patch((globalThis as any).WebGL2RenderingContext);
  } catch {
    /* ignore */
  }
  // Real Chrome exposes window.chrome.runtime; automation builds often lack it.
  try {
    const w = window as any;
    w.chrome = w.chrome || {};
    if (!w.chrome.runtime) w.chrome.runtime = {};
  } catch {
    /* ignore */
  }
  // De-duplicate navigator.languages (["en-US","en","en"] → ["en-US","en"]).
  try {
    Object.defineProperty(navigator, 'languages', {
      configurable: true,
      get: () => ['en-US', 'en'],
    });
  } catch {
    /* ignore */
  }
  // Page Visibility spoofed visible — the window is offscreen/hidden and some sites
  // pause work for backgrounded tabs.
  try {
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'visible',
    });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    (document as any).hasFocus = () => true;
  } catch {
    /* page may restrict redefinition */
  }
};

async function acceptGoogleConsentIfPresent(page: Page, timeoutMs: number): Promise<void> {
  if (!page.url().includes('consent.google.com')) {
    return;
  }

  for (const selector of [
    'button[aria-label="Accept all"]',
    'button:has-text("Accept all")',
    'button:has-text("I agree")',
    'button:has-text("Agree")',
    'form[action*="consent"] button',
  ]) {
    try {
      const button = await page.$(selector);
      if (!button) {
        continue;
      }
      await button.click();
      await page.waitForNavigation({ waitUntil: 'domcontentloaded', timeout: timeoutMs });
      return;
    } catch {
      // Try the next selector or continue if navigation does not settle.
    }
  }
}

async function preparePageForProviderChecks(page: Page, timeoutMs: number): Promise<void> {
  await page.addInitScript(STEALTH_INIT_SCRIPT);
  await page.reload({ waitUntil: 'domcontentloaded', timeout: timeoutMs }).catch(() => undefined);
  await page.waitForLoadState('domcontentloaded', { timeout: timeoutMs }).catch(() => undefined);
  await acceptGoogleConsentIfPresent(page, timeoutMs);
}

/**
 * Request parameters for starting a new automation session.
 */
export interface StartSessionRequest {
  /** Cloud provider identifier. */
  provider: ProviderType;
  /** Absolute path to one Agent Browser Profile root. */
  profilePath: string;
  /** Additional session options. */
  options?: {
    /** Whether to run in headless mode (hidden window). Default: true */
    headless?: boolean;
    /** Custom start URL (overrides provider default). */
    startUrl?: string;
    /** Session timeout in milliseconds. Default: 300000 (5 min) */
    timeout?: number;
    /** Window width. Default: 1280 */
    width?: number;
    /** Window height. Default: 900 */
    height?: number;
  };
}

/**
 * Request parameters for opening a profile-bound browser automation instance.
 */
export interface SessionOpenRequest {
  /** Path to the Agent Browser Profile root. */
  profile: string;
  /** Additional session options. */
  options?: {
    /** Whether to run hidden. Default: true */
    headless?: boolean;
    /** Initial URL. Default: about:blank */
    startUrl?: string;
    /** Navigation timeout in milliseconds. Default: 60000 */
    timeout?: number;
    /** Window width. Default: 1280 */
    width?: number;
    /** Window height. Default: 900 */
    height?: number;
  };
}

export interface SessionEvalScriptRequest {
  instance_id?: string;
  instanceId?: string;
  script: string;
  profile?: {
    name?: string;
    root?: string;
  };
  options?: {
    timeoutMs?: number;
    includeBody?: boolean;
    memoryCapBytes?: number;
  };
}

interface BrowserRunArtifact {
  name: string;
  path: string;
  mime: string;
  bytes: number;
  body_base64: string;
}

interface BrowserRunEvent {
  type: string;
  ts_ms: number;
  level?: string;
  text?: string;
  url?: string;
}

interface BrowserNetworkEntry {
  url: string;
  method: string;
  status?: number;
  requestHeaders: Record<string, string>;
  responseHeaders?: Record<string, string>;
  timing: { startedMs: number; durationMs: number };
  body?: string;
}

interface SessionEvalScriptResponse {
  result: unknown;
  artifacts: BrowserRunArtifact[];
  events: BrowserRunEvent[];
  error?: {
    code: BrowserErrorCode;
    message: string;
  };
}

type BrowserErrorCode =
  | 'TIMEOUT'
  | 'NAVIGATION_FAILED'
  | 'SELECTOR_NOT_FOUND'
  | 'EVAL_ERROR'
  | 'PROFILE_NOT_READY'
  | 'INTERNAL';

/**
 * State of an automation session.
 */
export type SessionState = 'starting' | 'ready' | 'busy' | 'error' | 'closed';

/**
 * Status information for an automation session.
 */
export interface SessionStatus {
  /** Unique session identifier. */
  sessionId: string;
  /** Current state of the session. */
  state: SessionState;
  /** Current URL loaded in the session window. */
  currentUrl?: string;
  /** Error message if state is 'error'. */
  error?: string;
  /** Provider for this session. */
  provider: ProviderType;
  /** Whether the window is currently visible. */
  visible: boolean;
}

/**
 * Request parameters for submitting a research brief.
 * This method creates a session, submits a prompt to the specified provider,
 * and streams the response events back to the caller.
 */
export interface SubmitResearchBriefRequest {
  /** Cloud provider identifier. */
  provider: ProviderType;
  /** Absolute path to one Agent Browser Profile root. */
  profilePath: string;
  /** The research question or prompt to submit. */
  researchBrief: string;
  /** Additional options for the research brief. */
  options?: {
    /** Timeout in seconds (default: 300). */
    timeout?: number;
    /** Whether to stream events (default: true). */
    stream?: boolean;
    /** Optional model selection (provider-specific). */
    model?: string;
    /**
     * Reasoning / intelligence mode to select before submitting. An `ah ask`
     * thinking level (`instant` | `think` | `xthink` | `deep-think`) or a literal
     * service menu label. Selected explicitly on every submit because ChatGPT
     * persists the last-used mode across sessions.
     */
    thinkingLevel?: string;
    /** Window width. Default: 1280 */
    width?: number;
    /** Window height. Default: 900 */
    height?: number;
    /**
     * Enable deep research mode for more thorough research with multi-step
     * web searches. Supported by ChatGPT and Gemini.
     * Note: Deep research takes significantly longer than normal queries.
     */
    deepResearch?: boolean;
    /**
     * Keep the browser session alive after the response completes.
     * When true, the session is NOT closed, allowing follow-up prompts
     * via `continueResearchBrief`. The session ID is returned and can
     * be used for continuation. Default: false (session is closed).
     */
    keepAlive?: boolean;
    /**
     * Continue an existing service conversation instead of starting a fresh
     * chat. When set, the automation opens the conversation URL
     * (`/c/{id}`, `/app/{id}`, …) before submitting, so the cloud model
     * retains the full prior context of that thread. This works across CLI
     * invocations because it targets the service's own conversation id, not
     * the in-process `sessionId`. Obtain the id from a prior response's
     * `conversationId`.
     */
    conversationId?: string;
    /**
     * Continue the MOST RECENT conversation for this profile instead of a
     * fresh chat. When true (and no explicit `conversationId` is given) the
     * automation opens the top thread from the sidebar before submitting.
     */
    continueSession?: boolean;
    /**
     * Browser engine directive (`ah ask --browser`). When omitted, the default
     * Electron-hosted automated browser drives the automation. When set to a
     * `chromium` engine, the server launches a REAL system Chromium (via
     * Playwright) that reads the managed profile's cookies natively — a normal
     * fingerprint clears Cloudflare bot challenges the Electron browser trips.
     */
    engine?: BrowserEngineDirective;
    /**
     * Open a TEMPORARY / no-memory / no-history conversation (`ah ask
     * --incognito` / `--temporary`). When true, the automation selects the
     * provider's temporary-chat start URL (see {@link TEMPORARY_CHAT_URLS}) so
     * the model neither reads nor writes cross-conversation memory and the chat
     * is not saved to history. Providers without a temporary URL fall back to
     * the normal start URL (a diagnostic is emitted). Omitted/false keeps the
     * normal memory-backed chat.
     */
    incognito?: boolean;
  };
}

/**
 * Engine directive for {@link SubmitResearchBriefRequest}. Only the real
 * `chromium` engine is represented explicitly; the Electron default is the
 * absence of this field (backward compatible with older CLIs).
 */
export interface BrowserEngineDirective {
  engine: 'chromium';
  /** Absolute path to the real Chromium-family executable to launch. */
  executablePath: string;
  /**
   * The managed chromium `--user-data-dir` (the same profile the login flow
   * populates). The real Chromium reads its own cookies from here.
   */
  userDataDir: string;
}

/**
 * Request parameters for continuing an existing research brief session.
 * Sends a follow-up prompt to an already-open browser conversation.
 */
export interface ContinueResearchBriefRequest {
  /** Session ID from a previous submitResearchBrief with keepAlive=true. */
  sessionId: string;
  /** The follow-up prompt to submit. */
  prompt: string;
  /** Additional options. */
  options?: {
    /** Timeout in seconds (default: 300). */
    timeout?: number;
    /** Whether to stream events (default: true). */
    stream?: boolean;
    /** Reasoning / intelligence mode to (re)select before the follow-up. */
    thinkingLevel?: string;
  };
}

/**
 * Response from submitResearchBrief when streaming is disabled.
 */
export interface SubmitResearchBriefResponse {
  /** Unique session identifier used for this research brief. */
  sessionId: string;
  /** The complete response text. */
  content: string;
  /** Model that generated the response (if available). */
  model?: string;
  /** Duration of the response in milliseconds. */
  durationMs?: number;
  /**
   * The service's own conversation id (parsed from the page URL after the
   * submit completed), or undefined when the service does not expose a
   * per-conversation URL. Pass this back as `options.conversationId` on a
   * later call to continue the same thread across CLI invocations.
   */
  conversationId?: string;
}

/**
 * Internal representation of an automation session.
 */
interface AutomationSession {
  id: string;
  provider: ProviderType;
  profilePath: string;
  state: SessionState;
  error?: string;
  shell: AutomationShell | null;
  window: BrowserWindow | null;
  startedAt: Date;
  timeout: number;
  timeoutHandle?: ReturnType<typeof setTimeout>;
  /** Chat adapter instance for this session (set when using submitResearchBrief). */
  adapter?: ChatServiceAdapter;
  /** Playwright Frame for adapter operations. */
  frame?: Frame;
  /** Profile-bound browser instance that owns the Electron BrowserWindow. */
  browserInstanceId?: string;
  /** Playwright Page attached over CDP to the Electron BrowserWindow. */
  page?: Page;
  /**
   * Persistent Playwright context for a real system Chromium launched by the
   * `chromium` engine directive (instead of an Electron BrowserWindow). Closed
   * on session teardown, which also terminates the launched browser process.
   */
  launchedContext?: BrowserContext;
}

interface BrowserAutomationInstance {
  id: string;
  profile: string;
  chromiumProfilePath: string;
  electronSession: Session;
  window: BrowserWindow;
  childWindows: BrowserWindow[];
  /** Playwright Page attached over CDP for script-level page operations. */
  page?: Page;
  startedAt: Date;
  timeout: number;
  timeoutHandle?: ReturnType<typeof setTimeout>;
  network: BrowserNetworkEntry[];
  networkStartedAt: number;
  pendingRequests: Map<string, { url: string; method: string; startedAt: number }>;
  runEventSink?: (event: Omit<BrowserRunEvent, 'ts_ms'>) => void;
}

interface ChromiumCookieRow {
  hostKey: string;
  name: string;
  path: string;
  isSecure: boolean;
  isHttpOnly: boolean;
  expiresUtc: bigint;
  hasExpires: boolean;
  value: string;
  encryptedValueHex: string;
  sameSite?: number;
}

// ============================================================================
// RPC Method Handler Types
// ============================================================================

/**
 * Type for RPC method handlers.
 */
type RpcMethodHandler = (params: unknown) => Promise<unknown>;

// ============================================================================
// AutomationRpcServer Class
// ============================================================================

/**
 * Upper bound on a graceful automation shutdown before the process is forced
 * to exit (see {@link AutomationRpcServer.shutdown}).
 */
const DEFAULT_SHUTDOWN_DEADLINE_MS = 10_000;

/** Exit code when the shutdown deadline forces the process down. */
const SHUTDOWN_DEADLINE_EXIT_CODE = 75; // EX_TEMPFAIL

/** Construction options for {@link AutomationRpcServer}. */
export interface AutomationRpcServerOptions {
  /** The stdio protocol link; defaults to one over `process.stdout`/`stderr`. */
  stdio?: AutomationStdioLink;
  /** Hard process exit used by the shutdown deadline; defaults to `app.exit`. */
  exit?: (code: number) => void;
  /** Graceful-shutdown deadline in milliseconds. */
  shutdownDeadlineMs?: number;
}

function defaultAutomationExit(code: number): void {
  // `app.exit` skips `before-quit`/window-close handlers, which is the point of
  // the fallback. Unit tests bundle a minimal Electron mock without it.
  const exit = (app as Partial<Pick<typeof app, 'exit'>>).exit;
  exit?.call(app, code);
}

/**
 * JSON-RPC 2.0 server for controlling Electron automation sessions.
 *
 * The server communicates over stdio using newline-delimited JSON (NDJSON).
 * Each line is a complete JSON-RPC 2.0 request or response.
 *
 * @example
 * ```typescript
 * const server = new AutomationRpcServer();
 * await server.start();
 * // Server now listens on stdin and responds on stdout
 * ```
 */
export class AutomationRpcServer {
  private sessions: Map<string, AutomationSession> = new Map();
  private browserInstances: Map<string, BrowserAutomationInstance> = new Map();
  private cdpBrowser: Browser | null = null;
  private readline: Interface | null = null;
  private isShuttingDown = false;
  private methods: Map<string, RpcMethodHandler>;
  private readonly stdio: AutomationStdioLink;
  private readonly exitProcess: (code: number) => void;
  private readonly shutdownDeadlineMs: number;

  constructor(options: AutomationRpcServerOptions = {}) {
    this.stdio = options.stdio ?? new AutomationStdioLink();
    this.exitProcess = options.exit ?? defaultAutomationExit;
    this.shutdownDeadlineMs = options.shutdownDeadlineMs ?? DEFAULT_SHUTDOWN_DEADLINE_MS;

    // Register all RPC methods
    this.methods = new Map<string, RpcMethodHandler>([
      ['ping', this.handlePing.bind(this)],
      ['startSession', this.handleStartSession.bind(this)],
      ['getSessionStatus', this.handleGetSessionStatus.bind(this)],
      ['sendInput', this.handleSendInput.bind(this)],
      ['closeSession', this.handleCloseSession.bind(this)],
      ['showSession', this.handleShowSession.bind(this)],
      ['hideSession', this.handleHideSession.bind(this)],
      ['listSessions', this.handleListSessions.bind(this)],
      ['shutdown', this.handleShutdown.bind(this)],
      ['sessionOpen', this.handleSessionOpen.bind(this)],
      ['sessionEvalScript', this.handleSessionEvalScript.bind(this)],
      ['submitResearchBrief', this.handleSubmitResearchBrief.bind(this)],
      ['continueResearchBrief', this.handleContinueResearchBrief.bind(this)],
      ['verifyLoginStatus', this.handleVerifyLoginStatus.bind(this)],
      ['awaitLogin', this.handleAwaitLogin.bind(this)],
      ['listThreads', this.handleListThreads.bind(this)],
      ['getThread', this.handleGetThread.bind(this)],
      ['backfillThreads', this.handleBackfillThreads.bind(this)],
    ]);
  }

  /**
   * Start the RPC server, listening on stdin for requests.
   *
   * The server will:
   * 1. Read JSON-RPC requests from stdin (one per line)
   * 2. Process each request and call the appropriate handler
   * 3. Write JSON-RPC responses to stdout (one per line)
   */
  async start(): Promise<void> {
    // Set up readline interface for stdin
    this.readline = createInterface({
      input: process.stdin,
      output: undefined, // We write to stdout directly
      terminal: false,
    });

    // Handle each line as a JSON-RPC request
    this.readline.on('line', (line: string) => {
      this.handleLine(line).catch((err: unknown) => {
        // Log internal errors but don't crash the server
        console.error('[AutomationRpcServer] Internal error:', err);
      });
    });

    // Handle stdin close (parent process died or pipe closed). The parent can
    // no longer send requests, so nothing can read our output either: mark it
    // gone before shutting down so the shutdown path never writes into a pipe
    // without a reader (an asynchronous EPIPE).
    this.readline.on('close', () => {
      if (!this.isShuttingDown) {
        this.stdio.writeDiagnostic('[AutomationRpcServer] stdin closed, initiating shutdown');
        this.stdio.markParentGone('stdin closed');
      }
    });

    // Every parent-loss signal (stdin EOF, EPIPE on stdout/stderr, the parent
    // pid watchdog) converges on one time-bounded shutdown.
    this.stdio.onParentGone(() => {
      this.shutdown().catch((err: unknown) => {
        this.stdio.writeDiagnostic(`[AutomationRpcServer] Error during shutdown: ${String(err)}`);
      });
    });
    this.stdio.attach();

    // Signal that the server is ready
    this.sendNotification('ready', { pid: process.pid });
  }

  /**
   * Handle a single line of input (one JSON-RPC request).
   */
  private async handleLine(line: string): Promise<void> {
    const trimmed = line.trim();
    if (trimmed === '') {
      return; // Ignore empty lines
    }

    let request: JsonRpcRequest;
    let requestId: string | number | null = null;

    try {
      // Parse JSON
      const parsed: unknown = JSON.parse(trimmed);

      // Validate JSON-RPC 2.0 structure
      if (!this.isValidRequest(parsed)) {
        this.sendError(null, JsonRpcErrorCode.InvalidRequest, 'Invalid Request');
        return;
      }

      request = parsed;
      requestId = request.id ?? null;

      // Handle the request
      const result = await this.dispatchMethod(request.method, request.params);

      // Send response (only if id is present - notifications don't get responses)
      if (request.id !== undefined) {
        this.sendResult(requestId, result);
      }
    } catch (error) {
      if (error instanceof SyntaxError) {
        this.sendError(null, JsonRpcErrorCode.ParseError, 'Parse error');
      } else if (error instanceof RpcError) {
        this.sendError(requestId, error.code, error.message, error.data);
      } else {
        const message = error instanceof Error ? error.message : 'Internal error';
        this.sendError(requestId, JsonRpcErrorCode.InternalError, message);
      }
    }
  }

  /**
   * Validate that parsed JSON is a valid JSON-RPC 2.0 request.
   */
  private isValidRequest(parsed: unknown): parsed is JsonRpcRequest {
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
   * Dispatch a method call to the appropriate handler.
   */
  private async dispatchMethod(method: string, params: unknown): Promise<unknown> {
    const handler = this.methods.get(method);
    if (!handler) {
      throw new RpcError(JsonRpcErrorCode.MethodNotFound, `Method not found: ${method}`);
    }

    return handler(params);
  }

  /**
   * Send a successful result response.
   */
  private sendResult(id: string | number | null, result: unknown): void {
    const response: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result,
      id,
    };
    this.sendResponse(response);
  }

  /**
   * Send an error response.
   */
  private sendError(
    id: string | number | null,
    code: JsonRpcErrorCode | number,
    message: string,
    data?: unknown,
  ): void {
    const error: JsonRpcError = { code, message };
    if (data !== undefined) {
      error.data = data;
    }

    const response: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error,
      id,
    };
    this.sendResponse(response);
  }

  /**
   * Send a notification (request without id, no response expected).
   */
  private sendNotification(method: string, params?: unknown): void {
    const notification = {
      jsonrpc: '2.0' as const,
      method,
      params,
    };
    this.stdio.writeLine(JSON.stringify(notification));
  }

  /**
   * Write a response to stdout. Dropped once the parent is gone.
   */
  private sendResponse(response: JsonRpcResponse): void {
    this.stdio.writeLine(JSON.stringify(response));
  }

  // ==========================================================================
  // RPC Method Handlers
  // ==========================================================================

  /**
   * Health check method.
   * @returns 'pong'
   */
  private async handlePing(_params: unknown): Promise<string> {
    return 'pong';
  }

  /**
   * Start a new automation session.
   */
  private async handleStartSession(params: unknown): Promise<{ sessionId: string }> {
    const request = this.validateStartSessionRequest(params);

    // Validate provider
    if (!isValidProvider(request.provider)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidProvider,
        `Invalid provider: ${request.provider}. Valid providers: ${Object.keys(PROVIDER_URLS).join(', ')}`,
      );
    }
    const profilePath = resolveAgentBrowserProfilePath(request.profilePath);

    // Generate session ID
    const sessionId = randomUUID();

    // Determine start URL
    const startUrl = request.options?.startUrl ?? PROVIDER_URLS[request.provider];

    // Create session record
    const session: AutomationSession = {
      id: sessionId,
      provider: request.provider,
      profilePath,
      state: 'starting',
      shell: null,
      window: null,
      startedAt: new Date(),
      timeout: request.options?.timeout ?? 300000,
    };

    this.sessions.set(sessionId, session);

    // Set up session timeout
    session.timeoutHandle = setTimeout(() => {
      this.handleSessionTimeout(sessionId);
    }, session.timeout);

    try {
      const instance = await this.openBrowserAutomationInstance(profilePath, {
        headless: request.options?.headless,
        startUrl,
        timeout: session.timeout,
        width: request.options?.width,
        height: request.options?.height,
      });
      session.browserInstanceId = instance.id;
      session.window = instance.window;

      // Update session state
      session.state = 'ready';

      // Notify that session is ready
      this.sendNotification('sessionReady', { sessionId, provider: request.provider });

      return { sessionId };
    } catch (error) {
      // Handle errors during session creation
      session.state = 'error';
      session.error =
        error instanceof Error ? error.message : 'Unknown error during session creation';

      // Clean up timeout
      if (session.timeoutHandle) {
        clearTimeout(session.timeoutHandle);
      }

      if (error instanceof RpcError) {
        throw error;
      }

      throw new RpcError(JsonRpcErrorCode.SessionError, session.error);
    }
  }

  /**
   * Open a profile-bound browser automation instance.
   *
   * The BrowserWindow is backed by an Electron session rooted at
   * the managed Chromium profile directory. When a real browser has only
   * written cookies into `Default/`, we reuse that subprofile directly so
   * Electron sees the same login state without an extra copy step.
   */
  private async handleSessionOpen(params: unknown): Promise<string> {
    const request = this.validateSessionOpenRequest(params);

    try {
      const instance = await this.openBrowserAutomationInstance(request.profile, {
        headless: request.options?.headless,
        startUrl: request.options?.startUrl,
        timeout: request.options?.timeout,
        width: request.options?.width,
        height: request.options?.height,
      });
      return instance.id;
    } catch (error) {
      if (error instanceof RpcError) {
        throw error;
      }
      const message = error instanceof Error ? error.message : 'Unknown sessionOpen error';
      throw new RpcError(JsonRpcErrorCode.SessionError, message);
    }
  }

  /**
   * Interactive login handoff. Opens the automation browser as a **visible,
   * non-offscreen** window (rendered into the session compositor so a remote
   * display — wayvnc/noVNC surfaced in the WebUI — can show it) at the service's
   * login page, using the *login* profile (`loginProfilePath`, or `profilePath`
   * when the login and automation profiles coincide). The user completes the
   * login in that window; this polls `verifyLogin` as the request's completion
   * *detector*. On the first `authenticated` observation it runs the credential
   * carry into the automation profile and re-verifies there (see
   * {@link carryAndVerifyAutomationProfile}); it only returns `authenticated`
   * once the automation profile confirms, otherwise it keeps the window alive and
   * reports `carry_failed`. This is the spec's "surface the viewport, user logs
   * in, carry + re-verify, resume" flow (Interactive-Login-Requests M4).
   *
   * @param params - `{ provider, profilePath, loginProfilePath?, options?: { timeout?, width?, height? } }`
   * @returns `{ status, username?, carryError? }`; `status` is `authenticated`
   *   only after the automation profile re-verify passes
   */
  private async handleAwaitLogin(params: unknown): Promise<{
    status: string;
    username?: string;
    carryError?: string;
  }> {
    const req = validateProviderLoginRequest(params, 'awaitLogin', true, MAX_LOGIN_TIMEOUT_SECS);
    const { options } = req;
    // `timeout: 0` means "no expiry" — the login window lives until the user
    // completes login or the session is torn down (the caller closes the RPC /
    // kills the process). This makes the GUI session's lifetime bound to the
    // requesting session rather than an arbitrary clock. Any positive value is a
    // hard cap in seconds. A generous 1h cap is used for window/attach operations
    // that still need *some* bound even in the unbounded-login case.
    const noExpiry = options.timeout === 0;
    const timeoutMs = noExpiry ? 3_600_000 : (options.timeout ?? 600) * 1000;
    const adapter = this.createAdapter(req.provider);
    const startUrl = providerUrlFor(req.provider);

    // The login surface's profile: the system-Chromium *login* profile when the
    // caller distinguishes it, otherwise the automation profile itself (legacy
    // same-profile handoff). The window drives the login profile.
    const loginProfilePath = req.loginProfilePath ?? req.profilePath;

    // Visible window (not offscreen) so the compositor/remote-display shows it.
    const instance = await this.openBrowserAutomationInstance(loginProfilePath, {
      closeOnTimeout: false,
      headless: false,
      startUrl,
      timeout: timeoutMs,
      width: options.width,
      height: options.height,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      // Present as an ordinary browser BEFORE the login page's anti-automation
      // checks run (Google's OAuth "secure browsers" check especially), then reload
      // so the initial navigation is re-fetched with the stealth script in place.
      await preparePageForProviderChecks(page, timeoutMs);

      const frame = page.mainFrame();
      // With no-expiry, poll until authenticated (or the window/process is torn
      // down); otherwise bound the poll by the deadline.
      const deadline = noExpiry ? Number.POSITIVE_INFINITY : Date.now() + timeoutMs;
      let last = 'unknown';
      // Poll verifyLogin until authenticated or timeout. The window stays visible
      // the whole time so the user can complete any login/2FA steps.
      //
      // Interactive-Login-Requests M4 (normative decisions 6 + 7): this poll is
      // the request's completion *detector*, not the completion itself. The first
      // `authenticated` observation is against the *login* profile; it triggers
      // the credential carry (login profile → automation profile) and a re-verify
      // *against the automation profile*. The RPC only returns `authenticated`
      // (which drives the request Pending → Completed and fires the resume seam)
      // once the automation profile itself confirms. If the carry does not survive
      // — the user is visibly signed in in the surface but the automation profile
      // still reports logged-out — the RPC returns `carry_failed` and the login
      // window is LEFT ALIVE (not torn down), so the user can retry. This is the
      // direct fix for the 2026-07-15 Gemini false positive where the surface was
      // torn down on a login-profile authenticated signal while `ah ask` still
      // saw not_authenticated.
      while (Date.now() < deadline) {
        if (!this.isBrowserInstanceOpen(instance.id)) {
          throw new RpcError(
            JsonRpcErrorCode.SessionError,
            'Login window closed before authentication completed',
          );
        }
        const status = await adapter
          .verifyLogin(frame)
          .catch(() => ({ status: 'unknown' as const }));
        if (status.status !== last) {
          last = status.status;
          this.sendNotification('awaitLoginStatus', {
            provider: req.provider,
            status: status.status,
          });
        }
        if (status.status === 'authenticated') {
          // Detector fired against the login profile. Carry the credentials into
          // the automation profile and re-verify there before completing.
          const carry = await this.carryAndVerifyAutomationProfile(
            req.provider,
            loginProfilePath,
            req.profilePath,
            timeoutMs,
          );
          if (carry.status === 'authenticated') {
            return { status: 'authenticated', username: carry.username };
          }
          // Carry did not survive into the automation profile. Surface the error,
          // keep the login window alive, and keep polling so the user can retry.
          if (last !== 'carry_failed') {
            last = 'carry_failed';
            this.sendNotification('awaitLoginStatus', {
              provider: req.provider,
              status: 'carry_failed',
              carryError: carry.carryError,
            });
          }
        }
        await new Promise(r => setTimeout(r, 3000));
      }
      return { status: 'timeout' };
    } finally {
      // Tear down the login window; cookies persist in the profile on disk.
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  /**
   * Interactive-Login-Requests M4 credential carry gate (normative decision 7).
   *
   * Runs after the login-profile detector observes `authenticated`. Re-encodes
   * the system-Chromium *login* profile's cookies into the Electron *automation*
   * profile store layout (`primeLinuxChromiumCookiesIntoSession` on Linux), then
   * re-runs `verifyLogin` **against the automation profile** in a headless
   * instance. Returns `authenticated` only when the automation profile confirms;
   * otherwise returns `carry_failed` with a diagnostic `carryError`, leaving the
   * caller's login window untouched so it stays alive for a retry.
   *
   * This is intentionally NOT a completion path: it never tears the login surface
   * down and never reports success unless the profile the automation actually
   * reads is authenticated.
   */
  private async carryAndVerifyAutomationProfile(
    provider: ProviderType,
    loginProfilePath: string,
    automationProfilePath: string,
    timeoutMs: number,
  ): Promise<{ status: 'authenticated' | 'carry_failed'; username?: string; carryError?: string }> {
    // 1. Credential carry: re-encode the login profile cookie store into the
    //    automation profile's Electron session store layout.
    try {
      await this.carryLoginProfileCookiesIntoAutomationProfile(
        loginProfilePath,
        automationProfilePath,
      );
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      return {
        status: 'carry_failed',
        carryError: `credential carry failed: ${message}`,
      };
    }

    // 2. Carry verification gate: re-verify against the AUTOMATION profile (not
    //    the login profile) in a headless instance. This is the exact profile
    //    `ah ask` reads, so a pass here is the only thing that may complete the
    //    request.
    const adapter = this.createAdapter(provider);
    const startUrl = providerUrlFor(provider);
    const verifyTimeoutMs = Math.max(5000, Math.min(timeoutMs, 60000));
    const instance = await this.openBrowserAutomationInstance(automationProfilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl,
      timeout: verifyTimeoutMs,
    });
    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, verifyTimeoutMs);
      await preparePageForProviderChecks(page, verifyTimeoutMs);
      const frame = page.mainFrame();
      let loginStatus = await adapter
        .verifyLogin(frame)
        .catch(() => ({ status: 'unknown' as const }));
      const deadline = Date.now() + Math.min(verifyTimeoutMs, 25000);
      while (loginStatus.status !== 'authenticated' && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 1500));
        loginStatus = await adapter
          .verifyLogin(frame)
          .catch(() => ({ status: 'unknown' as const }));
      }
      if (loginStatus.status === 'authenticated') {
        return {
          status: 'authenticated',
          username: 'username' in loginStatus ? loginStatus.username : undefined,
        };
      }
      return {
        status: 'carry_failed',
        carryError: `automation profile still reports '${loginStatus.status}' after credential carry from the login profile`,
      };
    } finally {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  /**
   * Re-encode the system-Chromium *login* profile's cookies into the Electron
   * *automation* profile store layout — the credential-carry primitive for
   * Interactive-Login-Requests M4 (normative decision 7). On Linux this reads the
   * login profile's `--password-store=basic` Chrome-layout `Cookies` DB and
   * primes the flat Electron session store the automation host consumes via
   * {@link primeLinuxChromiumCookiesIntoSession}. When the login and automation
   * profiles coincide (legacy same-profile handoff) this is still a well-defined
   * (idempotent) prime.
   */
  private async carryLoginProfileCookiesIntoAutomationProfile(
    loginProfilePath: string,
    automationProfilePath: string,
  ): Promise<void> {
    const automationRoot = resolveAgentBrowserProfilePath(automationProfilePath);
    const automationChromiumPath = ensureManagedChromiumProfilePath(automationRoot);
    const automationSessionPath = resolveElectronSessionProfilePath(automationChromiumPath);
    const usesManagedDefaultSession =
      resolve(app.getPath('userData')) === resolve(automationSessionPath);
    const automationSession = usesManagedDefaultSession
      ? electronSession.defaultSession
      : electronSession.fromPath(automationSessionPath);

    // The source cookie DB is the LOGIN profile's managed Chromium cookie store —
    // where the system-Chromium login surface wrote the authenticated session.
    const loginRoot = resolveAgentBrowserProfilePath(loginProfilePath);
    const loginChromiumPath = ensureManagedChromiumProfilePath(loginRoot);
    const loginSessionPath = resolveElectronSessionProfilePath(loginChromiumPath);
    const loginCookieDbPath = resolveManagedChromiumCookieDbPath(
      loginSessionPath,
      loginChromiumPath,
    );

    await primeLinuxChromiumCookiesIntoSession(automationSession, loginCookieDbPath);
  }

  private async handleVerifyLoginStatus(params: unknown): Promise<{
    status: string;
    username?: string;
  }> {
    const req = validateProviderLoginRequest(
      params,
      'verifyLoginStatus',
      false,
      MAX_VERIFY_LOGIN_TIMEOUT_SECS,
    );
    const { options } = req;

    const timeoutMs = Math.max(5000, (options.timeout ?? 30) * 1000);
    const adapter = this.createAdapter(req.provider);
    const startUrl = providerUrlFor(req.provider);

    // Real system Chromium engine (`ah ask --browser`). The auth check MUST run
    // on the same engine as the query, otherwise the Electron BrowserWindow path
    // trips Cloudflare and reports not-authenticated even though the managed
    // chromium profile is logged in. Launch the real Chromium (native cookies,
    // normal fingerprint), verify, and tear the context down afterwards.
    if (options.engine?.engine === 'chromium') {
      const launched = await this.launchRealChromium(options.engine, startUrl, timeoutMs);
      try {
        const frame = launched.page.mainFrame();
        let loginStatus = await adapter
          .verifyLogin(frame)
          .catch(() => ({ status: 'unknown' as const }));
        const deadline = Date.now() + Math.min(timeoutMs, 25000);
        while (loginStatus.status === 'unknown' && Date.now() < deadline) {
          await new Promise(resolve => setTimeout(resolve, 1500));
          loginStatus = await adapter
            .verifyLogin(frame)
            .catch(() => ({ status: 'unknown' as const }));
        }
        return {
          status: loginStatus.status,
          username: 'username' in loginStatus ? loginStatus.username : undefined,
        };
      } finally {
        await launched.context.close().catch(() => undefined);
      }
    }

    const instance = await this.openBrowserAutomationInstance(req.profilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl,
      timeout: timeoutMs,
      width: options.width,
      height: options.height,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      await preparePageForProviderChecks(page, timeoutMs);

      const frame = page.mainFrame();
      let loginStatus = await adapter
        .verifyLogin(frame)
        .catch(() => ({ status: 'unknown' as const }));
      const deadline = Date.now() + Math.min(timeoutMs, 25000);
      while (loginStatus.status === 'unknown' && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 1500));
        loginStatus = await adapter
          .verifyLogin(frame)
          .catch(() => ({ status: 'unknown' as const }));
      }

      return {
        status: loginStatus.status,
        username: 'username' in loginStatus ? loginStatus.username : undefined,
      };
    } finally {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  // ==========================================================================
  // Thread listing / retrieval (`ah threads list` / `ah threads get`)
  // ==========================================================================

  /**
   * List the existing conversation threads for a provider profile.
   *
   * Opens a headless authenticated browser at the provider's chat URL, verifies
   * the profile is logged in (failing fast with AuthenticationFailed otherwise —
   * `ah threads` never falls into interactive login), reveals + scrapes the
   * history sidebar via the adapter, and returns the threads (id, title, url,
   * last-updated when available).
   */
  private async handleListThreads(
    params: unknown,
  ): Promise<{ provider: string; threads: ChatSummaryJson[] }> {
    const req = this.validateThreadsRequest(params, 'listThreads', false);
    const timeoutMs = Math.max(15000, (req.timeout ?? 60) * 1000);
    const adapter = this.createAdapter(req.provider);
    const instance = await this.openBrowserAutomationInstance(req.profilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl: providerUrlFor(req.provider),
      timeout: timeoutMs,
      // A wide viewport keeps provider history a persistent side rail rather
      // than an auto-collapsing mobile drawer, so the thread list is scrapable.
      width: 1600,
      height: 1000,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      this.defeatBackgroundThrottling(instance, page);
      await preparePageForProviderChecks(page, timeoutMs);
      const frame = page.mainFrame();

      await this.requireAuthenticated(adapter, frame, req.provider);

      const threads = await adapter.listThreads(
        frame,
        req.limit !== undefined ? { limit: req.limit } : undefined,
      );
      return {
        provider: req.provider,
        threads: threads.map(chatSummaryToJson),
      };
    } finally {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  /**
   * Fetch the full content of a single conversation thread as Markdown.
   *
   * Opens the conversation's own URL (`/c/{id}`, `/app/{id}`, …) in a headless
   * authenticated browser, verifies login, and extracts every turn via the
   * adapter's conversation extractor.
   */
  private async handleGetThread(params: unknown): Promise<{
    provider: string;
    sessionId: string;
    title?: string;
    url: string;
    content: string;
  }> {
    const req = this.validateThreadsRequest(params, 'getThread', true);
    const sessionId = req.sessionId as string;
    const timeoutMs = Math.max(15000, (req.timeout ?? 120) * 1000);
    const adapter = this.createAdapter(req.provider);

    const startUrl = adapter.conversationUrl(sessionId);
    const instance = await this.openBrowserAutomationInstance(req.profilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl,
      timeout: timeoutMs,
      width: 1600,
      height: 1000,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      // The automation window renders offscreen, so the tab reports
      // `visibilityState === 'hidden'` and Chromium throttles it — Gemini (and
      // other SPAs) then never fetch/render an opened conversation's turns. Stop
      // background throttling and spoof a visible, focused tab (same defeat the
      // submit path uses) so the conversation content actually loads.
      this.defeatBackgroundThrottling(instance, page);
      await preparePageForProviderChecks(page, timeoutMs);
      const frame = page.mainFrame();

      await this.requireAuthenticated(adapter, frame, req.provider);

      // Open the conversation through the adapter (which may route via the app
      // shell rather than a cold direct-URL load) and let the SPA fetch and
      // render the conversation history.
      await adapter.openConversation(frame, sessionId);
      await page.waitForLoadState('networkidle', { timeout: 20000 }).catch(() => undefined);

      const content = await adapter.extractConversationMarkdown(frame);
      let title: string | undefined;
      try {
        const pageTitle = await frame.title();
        if (pageTitle) {
          title = pageTitle.replace(/\s*[|\-–]\s*(ChatGPT|Gemini|Claude|Grok).*$/i, '').trim();
          if (!title) title = undefined;
        }
      } catch {
        /* best effort */
      }

      return {
        provider: req.provider,
        sessionId,
        title,
        url: frame.url(),
        content,
      };
    } finally {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  /**
   * Stop Chromium from throttling the offscreen automation tab and spoof a
   * visible, focused document. Without this the tab reports
   * `visibilityState === 'hidden'`, so provider SPAs pause data fetching and an
   * opened conversation never renders its turns. Mirrors the defeat applied on
   * the submit path.
   */
  private defeatBackgroundThrottling(instance: BrowserAutomationInstance, page: Page): void {
    try {
      instance.window.webContents.setBackgroundThrottling(false);
    } catch {
      /* best effort */
    }
    page
      .evaluate(() => {
        document.dispatchEvent(new Event('visibilitychange'));
        window.dispatchEvent(new Event('focus'));
      })
      .catch(() => undefined);
  }

  /**
   * Poll `verifyLogin` and throw AuthenticationFailed if the profile is not
   * authenticated within the deadline. Shared by the thread handlers so
   * `ah threads` fails fast on a not-authenticated profile instead of ever
   * entering an interactive login.
   */
  private async requireAuthenticated(
    adapter: ChatServiceAdapter,
    frame: Frame,
    provider: string,
  ): Promise<{ status: 'authenticated'; username?: string }> {
    let loginStatus = await adapter
      .verifyLogin(frame)
      .catch(() => ({ status: 'unknown' as const }));
    let notAuthCount = loginStatus.status === 'not_authenticated' ? 1 : 0;
    const deadline = Date.now() + 20000;
    while (loginStatus.status !== 'authenticated' && Date.now() < deadline) {
      if (notAuthCount >= 2) {
        break;
      }
      await new Promise(resolve => setTimeout(resolve, 1500));
      loginStatus = await adapter.verifyLogin(frame).catch(() => ({ status: 'unknown' as const }));
      if (loginStatus.status === 'not_authenticated') {
        notAuthCount++;
      } else {
        notAuthCount = 0;
      }
    }
    if (loginStatus.status !== 'authenticated') {
      throw new RpcError(
        JsonRpcErrorCode.AuthenticationFailed,
        `Not authenticated with ${provider}. Run 'ah desktop login-session --service ${provider}' to sign in. (url=${frame.url()}, status=${loginStatus.status})`,
        { provider, loginStatus },
      );
    }
    return {
      status: 'authenticated',
      username: 'username' in loginStatus ? loginStatus.username : undefined,
    };
  }

  /**
   * Backfill conversation threads and their full turn history for a `(provider, profile)`
   * within a SINGLE authenticated browser window.
   */
  private async handleBackfillThreads(params: unknown): Promise<{
    provider: string;
    accountEmail?: string;
    username?: string;
    discoveredThreads: Array<{
      id: string;
      title?: string;
      url?: string;
      updatedAt?: string;
    }>;
    threads: Array<{
      id: string;
      title: string;
      url: string;
      createdAt?: string;
      updatedAt?: string;
      timestampSource?: 'sidebar_rank';
      model?: string;
      workspaceId?: string;
      turns: Array<{
        index: number;
        role: string;
        content: string;
        timestamp?: string;
        turnId?: string;
      }>;
      markdown: string;
    }>;
  }> {
    const req = this.validateBackfillThreadsRequest(params);
    const timeoutMs = Math.max(30000, (req.timeout ?? 600) * 1000);
    const maxThreads = req.limit !== undefined && req.limit > 0 ? req.limit : 2000;
    const skipSet = new Set<string>(req.skipSessionIds ?? []);
    const adapter = this.createAdapter(req.provider);

    const instance = await this.openBrowserAutomationInstance(req.profilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl: providerUrlFor(req.provider),
      timeout: timeoutMs,
      width: 1600,
      height: 1000,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      this.defeatBackgroundThrottling(instance, page);
      await preparePageForProviderChecks(page, timeoutMs);
      const frame = page.mainFrame();

      const authInfo = await this.requireAuthenticated(adapter, frame, req.provider);
      let accountEmail: string | undefined =
        authInfo.username && authInfo.username.includes('@') ? authInfo.username : undefined;

      type ExtractedTurn = {
        index: number;
        role: string;
        content: string;
        timestamp?: string;
        turnId?: string;
      };
      type ExtractedThread = {
        id: string;
        title: string;
        url: string;
        createdAt?: string;
        updatedAt?: string;
        /** Set when the times are approximate (see `applySidebarRankTimes`). */
        timestampSource?: 'sidebar_rank';
        model?: string;
        workspaceId?: string;
        turns: ExtractedTurn[];
        markdown: string;
      };
      type DiscoveredSummary = {
        id: string;
        title?: string;
        url?: string;
        updatedAt?: string;
        workspaceId?: string;
      };

      const formatMarkdown = (turns: ExtractedTurn[]): string =>
        turns
          .filter(t => t.content.trim().length > 0)
          .map(t => {
            const who =
              t.role === 'user' ? 'User' : t.role === 'assistant' ? 'Assistant' : 'System';
            return `## ${who}\n\n${t.content.trim()}`;
          })
          .join('\n\n');

      const parseMarkdownToTurns = (md: string): ExtractedTurn[] => {
        const turns: ExtractedTurn[] = [];
        const sections = md.split(/^## (User|Assistant|System)\s*$/m);
        // sections: [preamble, role1, body1, role2, body2, ...]
        let idx = 0;
        for (let i = 1; i + 1 < sections.length; i += 2) {
          const roleHeader = sections[i].trim().toLowerCase();
          const body = sections[i + 1].trim();
          if (!body) continue;
          const role =
            roleHeader === 'user' ? 'user' : roleHeader === 'assistant' ? 'assistant' : 'system';
          turns.push({ index: idx++, role, content: body });
        }
        if (turns.length === 0 && md.trim().length > 0) {
          turns.push({ index: 0, role: 'assistant', content: md.trim() });
        }
        return turns;
      };

      // ----------------------------------------------------------------------
      // 1. ChatGPT Backfill (In-page `/backend-api` pagination + DOM fallback)
      // ----------------------------------------------------------------------
      if (req.provider === 'chatgpt') {
        const gptBatch = await frame
          .evaluate(
            async ({ maxItems, skipIds }: { maxItems: number; skipIds: string[] }) => {
              const skip = new Set<string>(skipIds);
              const discovered: Array<{
                id: string;
                title?: string;
                url?: string;
                createdAt?: string;
                updatedAt?: string;
                workspaceId?: string;
              }> = [];
              const seenIds = new Set<string>();
              let email: string | undefined;
              let token: string | undefined;

              try {
                const sessResp = await fetch('/api/auth/session', { credentials: 'include' });
                if (sessResp.ok) {
                  const sess = (await sessResp.json()) as {
                    accessToken?: string;
                    user?: { email?: string };
                  };
                  token = sess?.accessToken;
                  if (sess?.user?.email) {
                    email = sess.user.email;
                  }
                }
              } catch {
                /* ignore */
              }

              const toIso = (val: unknown): string | undefined => {
                if (typeof val === 'number' && Number.isFinite(val) && val > 0) {
                  // ChatGPT timestamps are seconds (or ms if > 1e11)
                  const ms = val > 1e11 ? val : val * 1000;
                  return new Date(ms).toISOString();
                }
                if (typeof val === 'string' && val.trim()) {
                  const d = new Date(val);
                  if (!Number.isNaN(d.getTime())) return d.toISOString();
                }
                return undefined;
              };

              if (token) {
                const workspaceIds: (string | undefined)[] = [undefined];
                try {
                  const cookieMatch = document.cookie.match(/(?:^|;\s*)_account=([^;]+)/);
                  if (cookieMatch?.[1]) {
                    const cookieAcc = decodeURIComponent(cookieMatch[1]).trim();
                    if (cookieAcc && !workspaceIds.includes(cookieAcc)) {
                      workspaceIds.push(cookieAcc);
                    }
                  }
                  const accResp = await fetch('/backend-api/accounts/check/v4-2023-04-27', {
                    headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
                    credentials: 'include',
                  });
                  if (accResp.ok) {
                    const accData = (await accResp.json()) as {
                      accounts?: Record<string, { account?: { account_id?: string } }>;
                    };
                    if (accData?.accounts) {
                      for (const key of Object.keys(accData.accounts)) {
                        const id = accData.accounts[key]?.account?.account_id || key;
                        if (id && id !== 'default' && !workspaceIds.includes(id)) {
                          workspaceIds.push(id);
                        }
                      }
                    }
                  }
                } catch {
                  /* ignore */
                }

                for (const wsId of workspaceIds) {
                  const headers: Record<string, string> = {
                    Authorization: `Bearer ${token}`,
                    Accept: 'application/json',
                  };
                  if (wsId) headers['ChatGPT-Account-Id'] = wsId;

                  for (const isArchived of [false, true]) {
                    let offset = 0;
                    const pageSize = 100;
                    while (offset < 5000) {
                      const archParam = isArchived ? '&is_archived=true' : '';
                      const resp = await fetch(
                        `/backend-api/conversations?offset=${offset}&limit=${pageSize}&order=updated${archParam}`,
                        { headers, credentials: 'include' },
                      );
                      if (!resp.ok) break;
                      const data = (await resp.json()) as {
                        items?: Array<{
                          id?: string;
                          title?: string;
                          create_time?: number | string;
                          update_time?: number | string;
                        }>;
                        total?: number;
                      };
                      const items = Array.isArray(data?.items) ? data.items : [];
                      if (items.length === 0) break;
                      for (const item of items) {
                        if (!item?.id || seenIds.has(item.id)) continue;
                        seenIds.add(item.id);
                        discovered.push({
                          id: item.id,
                          title: item.title?.trim() || undefined,
                          url: `https://chatgpt.com/c/${item.id}`,
                          createdAt: toIso(item.create_time),
                          updatedAt: toIso(item.update_time),
                          workspaceId: wsId,
                        });
                      }
                      offset += items.length;
                      if (typeof data.total === 'number' && offset >= data.total) break;
                      if (items.length < pageSize) break;
                    }
                  }
                }
              }

              // Fetch full conversation detail for up to maxItems non-skipped threads
              const targets = discovered.filter(d => !skip.has(d.id)).slice(0, maxItems);
              const extracted: Array<{
                id: string;
                title: string;
                url: string;
                createdAt?: string;
                updatedAt?: string;
                model?: string;
                workspaceId?: string;
                turns: Array<{
                  index: number;
                  role: string;
                  content: string;
                  timestamp?: string;
                  turnId?: string;
                }>;
              }> = [];

              if (token && targets.length > 0) {
                const concurrency = 8;
                for (let i = 0; i < targets.length; i += concurrency) {
                  const chunk = targets.slice(i, i + concurrency);
                  const chunkResults = await Promise.all(
                    chunk.map(async item => {
                      const headers: Record<string, string> = {
                        Authorization: `Bearer ${token}`,
                        Accept: 'application/json',
                      };
                      if (item.workspaceId) {
                        headers['ChatGPT-Account-Id'] = item.workspaceId;
                      }
                      try {
                        const r = await fetch(`/backend-api/conversation/${item.id}`, {
                          headers,
                          credentials: 'include',
                          signal: AbortSignal.timeout(10000),
                        });
                        if (!r.ok) return null;
                        const detail = (await r.json()) as {
                          title?: string;
                          create_time?: number | string;
                          update_time?: number | string;
                          default_model_slug?: string;
                          current_node?: string;
                          mapping?: Record<
                            string,
                            {
                              id?: string;
                              parent?: string | null;
                              children?: string[];
                              message?: {
                                id?: string;
                                author?: { role?: string };
                                create_time?: number | string;
                                content?: {
                                  content_type?: string;
                                  parts?: unknown[];
                                  text?: string;
                                };
                                metadata?: {
                                  model_slug?: string;
                                  default_model_slug?: string;
                                  is_visually_hidden_from_conversation?: boolean;
                                };
                              } | null;
                            }
                          >;
                        };
                        const mapping = detail?.mapping ?? {};
                        const orderedNodes: Array<NonNullable<(typeof mapping)[string]>> = [];
                        if (detail?.current_node && mapping[detail.current_node]) {
                          const visited = new Set<string>();
                          let curr: string | null | undefined = detail.current_node;
                          while (curr && mapping[curr] && !visited.has(curr)) {
                            visited.add(curr);
                            orderedNodes.push(mapping[curr]);
                            curr = mapping[curr].parent;
                          }
                          orderedNodes.reverse();
                        } else {
                          orderedNodes.push(...Object.values(mapping));
                        }

                        let convModel = detail?.default_model_slug;
                        const turns: Array<{
                          index: number;
                          role: string;
                          content: string;
                          timestamp?: string;
                          turnId?: string;
                        }> = [];

                        for (const node of orderedNodes) {
                          const msg = node?.message;
                          if (!msg) continue;
                          if (msg.metadata?.is_visually_hidden_from_conversation) continue;
                          const rawRole = msg.author?.role || '';
                          if (rawRole !== 'user' && rawRole !== 'assistant') continue;
                          if (msg.metadata?.model_slug) {
                            convModel = msg.metadata.model_slug;
                          } else if (!convModel && msg.metadata?.default_model_slug) {
                            convModel = msg.metadata.default_model_slug;
                          }

                          let text = '';
                          if (Array.isArray(msg.content?.parts)) {
                            const textParts: string[] = [];
                            for (const part of msg.content.parts) {
                              if (typeof part === 'string') {
                                textParts.push(part);
                              } else if (
                                part &&
                                typeof part === 'object' &&
                                'text' in part &&
                                typeof (part as { text?: unknown }).text === 'string'
                              ) {
                                textParts.push((part as { text: string }).text);
                              }
                            }
                            text = textParts.join('\n').trim();
                          } else if (typeof msg.content?.text === 'string') {
                            text = msg.content.text.trim();
                          }
                          if (!text) continue;

                          turns.push({
                            index: turns.length,
                            role: rawRole,
                            content: text,
                            timestamp: toIso(msg.create_time),
                            turnId: msg.id,
                          });
                        }

                        if (turns.length === 0) return null;
                        return {
                          id: item.id,
                          title: (detail?.title || item.title || item.id).trim(),
                          url: item.url || `https://chatgpt.com/c/${item.id}`,
                          createdAt: toIso(detail?.create_time) || item.createdAt,
                          updatedAt: toIso(detail?.update_time) || item.updatedAt,
                          model: convModel,
                          workspaceId: item.workspaceId,
                          turns,
                        };
                      } catch {
                        return null;
                      }
                    }),
                  );
                  for (const res of chunkResults) {
                    if (res) extracted.push(res);
                  }
                }
              }

              return { email, discovered, extracted };
            },
            { maxItems: maxThreads, skipIds: Array.from(skipSet) },
          )
          .catch(() => ({
            email: undefined,
            discovered: [] as DiscoveredSummary[],
            extracted: [] as Array<Omit<ExtractedThread, 'markdown'>>,
          }));

        if (gptBatch.email) {
          accountEmail = gptBatch.email;
        }

        const discoveredMap = new Map<string, DiscoveredSummary>();
        for (const d of gptBatch.discovered) {
          discoveredMap.set(d.id, d);
        }

        const extractedMap = new Map<string, ExtractedThread>();
        for (const ext of gptBatch.extracted) {
          extractedMap.set(ext.id, {
            ...ext,
            markdown: formatMarkdown(ext.turns),
          });
        }

        // Only fall back to slow DOM scraping if the in-page backend-api returned nothing
        if (gptBatch.discovered.length === 0) {
          const domList = await adapter.listThreads(frame, { limit: maxThreads }).catch(() => []);
          for (const domItem of domList) {
            if (!discoveredMap.has(domItem.id)) {
              discoveredMap.set(domItem.id, {
                id: domItem.id,
                title: domItem.title,
                url: domItem.url || `https://chatgpt.com/c/${domItem.id}`,
              });
            }
          }

          const remainingTargets = Array.from(discoveredMap.values())
            .filter(d => !skipSet.has(d.id) && !extractedMap.has(d.id))
            .slice(0, Math.max(0, maxThreads - extractedMap.size));

          for (const target of remainingTargets) {
            try {
              await adapter.openConversation(frame, target.id);
              await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => undefined);
              const md = await adapter.extractConversationMarkdown(frame);
              const turns = parseMarkdownToTurns(md);
              if (turns.length > 0) {
                extractedMap.set(target.id, {
                  id: target.id,
                  title: target.title || target.id,
                  url: target.url || `https://chatgpt.com/c/${target.id}`,
                  updatedAt: target.updatedAt,
                  workspaceId: target.workspaceId,
                  turns,
                  markdown: md,
                });
              }
            } catch {
              /* skip individual broken thread */
            }
          }
        }

        return {
          provider: req.provider,
          accountEmail,
          username: authInfo.username,
          discoveredThreads: Array.from(discoveredMap.values()),
          threads: Array.from(extractedMap.values()),
        };
      }

      // ----------------------------------------------------------------------
      // 2. Claude Backfill (In-page `/api/organizations` + DOM fallback)
      // ----------------------------------------------------------------------
      if (req.provider === 'claude') {
        const claudeBatch = await frame
          .evaluate(
            async ({ maxItems, skipIds }: { maxItems: number; skipIds: string[] }) => {
              const skip = new Set<string>(skipIds);
              let email: string | undefined;
              const discovered: Array<{
                id: string;
                title?: string;
                url?: string;
                createdAt?: string;
                updatedAt?: string;
                model?: string;
                orgUuid: string;
              }> = [];
              const seen = new Set<string>();

              try {
                const bootResp = await fetch('/api/bootstrap', {
                  credentials: 'include',
                  headers: { Accept: 'application/json' },
                });
                if (bootResp.ok) {
                  const boot = (await bootResp.json()) as {
                    account?: { email_address?: string };
                  };
                  if (boot?.account?.email_address) {
                    email = boot.account.email_address;
                  }
                }
              } catch {
                /* ignore */
              }

              try {
                const orgResp = await fetch('/api/organizations', {
                  credentials: 'include',
                  headers: { Accept: 'application/json' },
                });
                if (orgResp.ok) {
                  const orgs = (await orgResp.json()) as Array<{ uuid?: string }>;
                  if (Array.isArray(orgs)) {
                    for (const org of orgs) {
                      if (!org?.uuid) continue;
                      const listResp = await fetch(
                        `/api/organizations/${org.uuid}/chat_conversations`,
                        {
                          credentials: 'include',
                          headers: { Accept: 'application/json' },
                        },
                      );
                      if (!listResp.ok) continue;
                      const list = (await listResp.json()) as Array<{
                        uuid?: string;
                        name?: string;
                        summary?: string;
                        model?: string;
                        created_at?: string;
                        updated_at?: string;
                      }>;
                      if (!Array.isArray(list)) continue;
                      for (const c of list) {
                        if (!c?.uuid || seen.has(c.uuid)) continue;
                        seen.add(c.uuid);
                        discovered.push({
                          id: c.uuid,
                          title: (c.name || c.summary || '').trim() || undefined,
                          url: `https://claude.ai/chat/${c.uuid}`,
                          createdAt: c.created_at,
                          updatedAt: c.updated_at,
                          model: c.model,
                          orgUuid: org.uuid,
                        });
                      }
                    }
                  }
                }
              } catch {
                /* ignore */
              }

              const targets = discovered.filter(d => !skip.has(d.id)).slice(0, maxItems);
              const extracted: Array<{
                id: string;
                title: string;
                url: string;
                createdAt?: string;
                updatedAt?: string;
                model?: string;
                workspaceId?: string;
                turns: Array<{
                  index: number;
                  role: string;
                  content: string;
                  timestamp?: string;
                  turnId?: string;
                }>;
              }> = [];

              const concurrency = 8;
              for (let i = 0; i < targets.length; i += concurrency) {
                const chunk = targets.slice(i, i + concurrency);
                const chunkRes = await Promise.all(
                  chunk.map(async item => {
                    try {
                      let r = await fetch(
                        `/api/organizations/${item.orgUuid}/chat_conversations/${item.id}?tree=True&rendering_mode=messages&render_all_tools=true`,
                        {
                          credentials: 'include',
                          headers: { Accept: 'application/json' },
                          signal: AbortSignal.timeout(10000),
                        },
                      );
                      if (!r.ok) {
                        r = await fetch(
                          `/api/organizations/${item.orgUuid}/chat_conversations/${item.id}`,
                          {
                            credentials: 'include',
                            headers: { Accept: 'application/json' },
                            signal: AbortSignal.timeout(10000),
                          },
                        );
                      }
                      if (!r.ok) return null;
                      const detail = (await r.json()) as {
                        uuid?: string;
                        name?: string;
                        model?: string;
                        created_at?: string;
                        updated_at?: string;
                        chat_messages?: Array<{
                          uuid?: string;
                          index?: number;
                          sender?: string;
                          text?: string;
                          created_at?: string;
                          updated_at?: string;
                          content?: Array<{
                            type?: string;
                            text?: string;
                            thinking?: string;
                          }>;
                        }>;
                      };
                      const msgs = Array.isArray(detail?.chat_messages)
                        ? [...detail.chat_messages]
                        : [];
                      msgs.sort((a, b) => (a.index ?? 0) - (b.index ?? 0));
                      const turns: Array<{
                        index: number;
                        role: string;
                        content: string;
                        timestamp?: string;
                        turnId?: string;
                      }> = [];
                      for (const m of msgs) {
                        const role = m.sender === 'human' ? 'user' : 'assistant';
                        let text = '';
                        if (Array.isArray(m.content) && m.content.length > 0) {
                          const parts: string[] = [];
                          for (const block of m.content) {
                            if (block?.type === 'text' && block.text) {
                              parts.push(block.text);
                            }
                          }
                          text = parts.join('\n\n').trim();
                        }
                        if (!text && typeof m.text === 'string') {
                          text = m.text.trim();
                        }
                        if (!text) continue;
                        turns.push({
                          index: turns.length,
                          role,
                          content: text,
                          timestamp: m.created_at || m.updated_at,
                          turnId: m.uuid,
                        });
                      }
                      if (turns.length === 0) return null;
                      return {
                        id: item.id,
                        title: (detail?.name || item.title || item.id).trim(),
                        url: item.url || `https://claude.ai/chat/${item.id}`,
                        createdAt: detail?.created_at || item.createdAt,
                        updatedAt: detail?.updated_at || item.updatedAt,
                        model: detail?.model || item.model,
                        workspaceId: item.orgUuid,
                        turns,
                      };
                    } catch {
                      return null;
                    }
                  }),
                );
                for (const res of chunkRes) {
                  if (res) extracted.push(res);
                }
              }

              return { email, discovered, extracted };
            },
            { maxItems: maxThreads, skipIds: Array.from(skipSet) },
          )
          .catch(() => ({
            email: undefined,
            discovered: [] as DiscoveredSummary[],
            extracted: [] as Array<Omit<ExtractedThread, 'markdown'>>,
          }));

        if (claudeBatch.email) {
          accountEmail = claudeBatch.email;
        }

        const discoveredMap = new Map<string, DiscoveredSummary>();
        for (const d of claudeBatch.discovered) {
          discoveredMap.set(d.id, d);
        }

        const extractedMap = new Map<string, ExtractedThread>();
        for (const ext of claudeBatch.extracted) {
          extractedMap.set(ext.id, {
            ...ext,
            markdown: formatMarkdown(ext.turns),
          });
        }

        if (claudeBatch.discovered.length === 0) {
          const domList = await adapter.listThreads(frame, { limit: maxThreads }).catch(() => []);
          for (const domItem of domList) {
            if (!discoveredMap.has(domItem.id)) {
              discoveredMap.set(domItem.id, {
                id: domItem.id,
                title: domItem.title,
                url: domItem.url || `https://claude.ai/chat/${domItem.id}`,
              });
            }
          }

          const remainingTargets = Array.from(discoveredMap.values())
            .filter(d => !skipSet.has(d.id) && !extractedMap.has(d.id))
            .slice(0, Math.max(0, maxThreads - extractedMap.size));

          for (const target of remainingTargets) {
            try {
              await adapter.openConversation(frame, target.id);
              await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => undefined);
              const md = await adapter.extractConversationMarkdown(frame);
              const turns = parseMarkdownToTurns(md);
              if (turns.length > 0) {
                extractedMap.set(target.id, {
                  id: target.id,
                  title: target.title || target.id,
                  url: target.url || `https://claude.ai/chat/${target.id}`,
                  updatedAt: target.updatedAt,
                  turns,
                  markdown: md,
                });
              }
            } catch {
              /* skip */
            }
          }
        }

        return {
          provider: req.provider,
          accountEmail,
          username: authInfo.username,
          discoveredThreads: Array.from(discoveredMap.values()),
          threads: Array.from(extractedMap.values()),
        };
      }

      // ----------------------------------------------------------------------
      // 3. Grok Backfill (In-page `/rest/app-chat/conversations` + DOM fallback)
      // ----------------------------------------------------------------------
      if (req.provider === 'grok') {
        const grokBatch = await frame
          .evaluate(
            async ({ maxItems, skipIds }: { maxItems: number; skipIds: string[] }) => {
              const skip = new Set<string>(skipIds);
              const discovered: Array<{
                id: string;
                title?: string;
                url?: string;
                createdAt?: string;
                updatedAt?: string;
              }> = [];
              const seen = new Set<string>();

              try {
                let pageToken: string | undefined;
                for (let pageIdx = 0; pageIdx < 25 && discovered.length < maxItems; pageIdx++) {
                  const url = pageToken
                    ? `/rest/app-chat/conversations?pageSize=100&pageToken=${encodeURIComponent(pageToken)}`
                    : '/rest/app-chat/conversations?pageSize=100';
                  const resp = await fetch(url, {
                    credentials: 'include',
                    headers: { Accept: 'application/json' },
                  });
                  if (!resp.ok) break;
                  const data = (await resp.json()) as {
                    conversations?: Array<{
                      conversationId?: string;
                      id?: string;
                      title?: string;
                      createTime?: string;
                      modifyTime?: string;
                    }>;
                    nextPageToken?: string;
                  };
                  const list = Array.isArray(data?.conversations) ? data.conversations : [];
                  if (list.length === 0) break;
                  for (const c of list) {
                    const id = c?.conversationId || c?.id;
                    if (!id || seen.has(id)) continue;
                    seen.add(id);
                    discovered.push({
                      id,
                      title: (c.title || '').trim() || undefined,
                      url: `https://grok.com/chat/${id}`,
                      createdAt: c.createTime,
                      updatedAt: c.modifyTime,
                    });
                  }
                  if (!data?.nextPageToken) break;
                  pageToken = data.nextPageToken;
                }
              } catch {
                /* ignore */
              }

              const targets = discovered.filter(d => !skip.has(d.id)).slice(0, maxItems);
              const extracted: Array<{
                id: string;
                title: string;
                url: string;
                createdAt?: string;
                updatedAt?: string;
                model?: string;
                turns: Array<{
                  index: number;
                  role: string;
                  content: string;
                  timestamp?: string;
                  turnId?: string;
                }>;
              }> = [];

              for (const item of targets) {
                try {
                  const nodeResp = await fetch(
                    `/rest/app-chat/conversations/${item.id}/response-node?includeThreads=true`,
                    {
                      credentials: 'include',
                      headers: { Accept: 'application/json' },
                    },
                  );
                  if (!nodeResp.ok) continue;
                  const nodeData = (await nodeResp.json()) as {
                    responseNodes?: Array<{ responseId?: string }>;
                  };
                  const responseIds = (nodeData?.responseNodes ?? [])
                    .map(n => n.responseId)
                    .filter((id): id is string => Boolean(id));
                  if (responseIds.length === 0) continue;

                  const loadResp = await fetch(
                    `/rest/app-chat/conversations/${item.id}/load-responses`,
                    {
                      method: 'POST',
                      credentials: 'include',
                      headers: {
                        'Content-Type': 'application/json',
                        Accept: 'application/json',
                      },
                      body: JSON.stringify({ responseIds }),
                    },
                  );
                  if (!loadResp.ok) continue;
                  const loadData = (await loadResp.json()) as {
                    responses?: Array<{
                      responseId?: string;
                      message?: string;
                      sender?: string;
                      createTime?: string;
                      model?: string;
                    }>;
                  };
                  const responses = Array.isArray(loadData?.responses) ? loadData.responses : [];
                  let model: string | undefined;
                  const turns: Array<{
                    index: number;
                    role: string;
                    content: string;
                    timestamp?: string;
                    turnId?: string;
                  }> = [];
                  for (const r of responses) {
                    const text = (r.message || '').trim();
                    if (!text) continue;
                    const senderLower = (r.sender || '').toLowerCase();
                    const role =
                      senderLower === 'human' || senderLower === 'user' ? 'user' : 'assistant';
                    if (r.model) model = r.model;
                    turns.push({
                      index: turns.length,
                      role,
                      content: text,
                      timestamp: r.createTime,
                      turnId: r.responseId,
                    });
                  }
                  if (turns.length > 0) {
                    extracted.push({
                      id: item.id,
                      title: item.title || item.id,
                      url: item.url || `https://grok.com/chat/${item.id}`,
                      createdAt: item.createdAt,
                      updatedAt: item.updatedAt,
                      model,
                      turns,
                    });
                  }
                } catch {
                  /* fall through to DOM */
                }
              }

              return { discovered, extracted };
            },
            { maxItems: maxThreads, skipIds: Array.from(skipSet) },
          )
          .catch(() => ({
            discovered: [] as DiscoveredSummary[],
            extracted: [] as Array<Omit<ExtractedThread, 'markdown'>>,
          }));

        const discoveredMap = new Map<string, DiscoveredSummary>();
        for (const d of grokBatch.discovered) {
          discoveredMap.set(d.id, d);
        }

        const extractedMap = new Map<string, ExtractedThread>();
        for (const ext of grokBatch.extracted) {
          extractedMap.set(ext.id, {
            ...ext,
            markdown: formatMarkdown(ext.turns),
          });
        }

        if (grokBatch.discovered.length === 0) {
          const domList = await adapter.listThreads(frame, { limit: maxThreads }).catch(() => []);
          for (const domItem of domList) {
            if (!discoveredMap.has(domItem.id)) {
              discoveredMap.set(domItem.id, {
                id: domItem.id,
                title: domItem.title,
                url: domItem.url || `https://grok.com/chat/${domItem.id}`,
              });
            }
          }

          const remainingTargets = Array.from(discoveredMap.values())
            .filter(d => !skipSet.has(d.id) && !extractedMap.has(d.id))
            .slice(0, Math.max(0, maxThreads - extractedMap.size));

          for (const target of remainingTargets) {
            try {
              await adapter.openConversation(frame, target.id);
              await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => undefined);
              const md = await adapter.extractConversationMarkdown(frame);
              const turns = parseMarkdownToTurns(md);
              if (turns.length > 0) {
                extractedMap.set(target.id, {
                  id: target.id,
                  title: target.title || target.id,
                  url: target.url || `https://grok.com/chat/${target.id}`,
                  updatedAt: target.updatedAt,
                  turns,
                  markdown: md,
                });
              }
            } catch {
              /* skip */
            }
          }
        }

        return {
          provider: req.provider,
          accountEmail,
          username: authInfo.username,
          discoveredThreads: Array.from(discoveredMap.values()),
          threads: Array.from(extractedMap.values()),
        };
      }

      // ----------------------------------------------------------------------
      // 4. Gemini (& generic fallback) Backfill inside a single open SPA tab
      // ----------------------------------------------------------------------
      if (!accountEmail && req.provider === 'gemini') {
        accountEmail = await frame
          .evaluate(() => {
            const emailRegex = /[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}/;
            const candidates = Array.from(
              document.querySelectorAll(
                'button[aria-label*="Google Account"], a[aria-label*="Google Account"], [data-email]',
              ),
            );
            for (const el of candidates) {
              const attr = el.getAttribute('data-email') || el.getAttribute('aria-label') || '';
              const m = attr.match(emailRegex);
              if (m) return m[0].toLowerCase();
            }
            return undefined;
          })
          .catch(() => undefined);
      }

      const listed = await adapter.listThreads(frame, { limit: maxThreads }).catch(() => []);
      const discoveredThreads: DiscoveredSummary[] = listed.map(t => ({
        id: t.id,
        title: t.title,
        url: t.url,
        updatedAt: t.updatedAt ? t.updatedAt.toISOString() : undefined,
      }));

      // When the provider exposed no times at all, keep the sidebar's recency
      // order (newest first) as approximate times one second apart below the
      // sync time, flagged so the store never lets them overwrite real times.
      const approximateTimes = applySidebarRankTimes(discoveredThreads, new Date());

      const targets = discoveredThreads.filter(t => !skipSet.has(t.id)).slice(0, maxThreads);
      const extractedThreads: ExtractedThread[] = [];

      for (const target of targets) {
        try {
          await adapter.openConversation(frame, target.id);
          if (req.provider !== 'gemini') {
            await page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => undefined);
          }
          const md = await adapter.extractConversationMarkdown(frame);
          const turns = parseMarkdownToTurns(md);
          if (turns.length === 0) continue;

          let title = target.title;
          if (!title) {
            try {
              const pageTitle = await frame.title();
              if (pageTitle) {
                title = pageTitle
                  .replace(/\s*[|\-–]\s*(ChatGPT|Gemini|Claude|Grok).*$/i, '')
                  .trim();
              }
            } catch {
              /* ignore */
            }
          }

          let createdAt: string | undefined;
          let updatedAt = target.updatedAt;
          if (req.provider === 'gemini') {
            // Gemini's page has no visible dates; its read RPC has one time per
            // exchange. The oldest is the creation time, and per-turn times are
            // attached when the extracted turns line up with the exchanges.
            const exchangeTimes = await fetchGeminiExchangeTimes(frame, target.id).catch(
              () => [] as (Date | undefined)[],
            );
            const known = exchangeTimes.filter((d): d is Date => d !== undefined);
            if (known.length > 0) {
              createdAt = new Date(Math.min(...known.map(d => d.getTime()))).toISOString();
              const newest = new Date(Math.max(...known.map(d => d.getTime()))).toISOString();
              if (approximateTimes || !updatedAt || newest > updatedAt) updatedAt = newest;
            }
            const perTurn = assignExchangeTimesToTurns(
              turns.map(t => t.role),
              exchangeTimes,
            );
            perTurn?.forEach((ts, i) => {
              if (ts) turns[i].timestamp = ts;
            });
          }

          extractedThreads.push({
            id: target.id,
            title: title || target.id,
            url: target.url || frame.url(),
            createdAt,
            updatedAt,
            timestampSource: approximateTimes && !createdAt ? 'sidebar_rank' : undefined,
            turns,
            markdown: md,
          });
        } catch {
          /* continue to next thread */
        }
      }

      return {
        provider: req.provider,
        accountEmail,
        username: authInfo.username,
        discoveredThreads,
        threads: extractedThreads,
      };
    } finally {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
    }
  }

  private validateBackfillThreadsRequest(params: unknown): {
    provider: ProviderType;
    profilePath: string;
    limit?: number;
    skipSessionIds?: string[];
    timeout?: number;
  } {
    const base = this.validateThreadsRequest(params, 'backfillThreads', false);
    const obj = params as Record<string, unknown>;
    let skipSessionIds: string[] | undefined;
    if (obj.skipSessionIds !== undefined) {
      if (
        !Array.isArray(obj.skipSessionIds) ||
        !obj.skipSessionIds.every(item => typeof item === 'string')
      ) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'skipSessionIds must be an array of strings',
        );
      }
      skipSessionIds = obj.skipSessionIds as string[];
    }
    return { ...base, skipSessionIds };
  }

  /**
   * Validate `listThreads` / `getThread` request params.
   * `requireSession` enforces a non-empty `sessionId` (getThread).
   */
  private validateThreadsRequest(
    params: unknown,
    methodName: string,
    requireSession: boolean,
  ): {
    provider: ProviderType;
    profilePath: string;
    sessionId?: string;
    limit?: number;
    timeout?: number;
  } {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, `${methodName} requires an object`);
    }
    const obj = params as Record<string, unknown>;
    if (typeof obj.provider !== 'string' || !isValidProvider(obj.provider)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `Invalid provider. Valid providers: ${Object.keys(PROVIDER_URLS).join(', ')}`,
      );
    }
    if (typeof obj.profilePath !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'profilePath must be a string');
    }
    const profilePath = resolveAgentBrowserProfilePath(obj.profilePath);

    let sessionId: string | undefined;
    if (requireSession) {
      if (typeof obj.sessionId !== 'string' || obj.sessionId.trim() === '') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'sessionId must be a non-empty string');
      }
      sessionId = obj.sessionId.trim();
    }

    let limit: number | undefined;
    if (obj.limit !== undefined) {
      if (typeof obj.limit !== 'number' || obj.limit < 0) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'limit must be a non-negative number');
      }
      limit = obj.limit;
    }
    let timeout: number | undefined;
    if (obj.timeout !== undefined) {
      if (typeof obj.timeout !== 'number' || obj.timeout <= 0) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'timeout must be a positive number');
      }
      timeout = obj.timeout;
    }

    return { provider: obj.provider, profilePath, sessionId, limit, timeout };
  }

  private async openBrowserAutomationInstance(
    profile: string,
    options?: {
      closeOnTimeout?: boolean;
      headless?: boolean;
      startUrl?: string;
      timeout?: number;
      width?: number;
      height?: number;
    },
  ): Promise<BrowserAutomationInstance> {
    const instanceId = randomUUID();
    const timeout = options?.timeout ?? 60000;
    const profileRoot = resolveAgentBrowserProfilePath(profile);
    const chromiumProfilePath = ensureManagedChromiumProfilePath(profileRoot);
    const electronSessionProfilePath = resolveElectronSessionProfilePath(chromiumProfilePath);
    const usesManagedDefaultSession =
      resolve(app.getPath('userData')) === resolve(electronSessionProfilePath);
    const profileSession = usesManagedDefaultSession
      ? electronSession.defaultSession
      : electronSession.fromPath(electronSessionProfilePath);
    const defaultProfilePath = resolveManagedExistingDirectoryChild(
      chromiumProfilePath,
      chromiumProfilePath,
      'Default',
    );
    if (
      defaultProfilePath !== null &&
      resolve(defaultProfilePath) !== resolve(electronSessionProfilePath)
    ) {
      await primeLinuxChromiumCookiesIntoSession(
        profileSession,
        resolveManagedChromiumCookieDbPath(defaultProfilePath, chromiumProfilePath),
      );
    }
    await primeLinuxChromiumCookiesIntoSession(
      profileSession,
      resolveManagedChromiumCookieDbPath(electronSessionProfilePath, chromiumProfilePath),
    );
    const headless = options?.headless !== false;
    const width = normalizeBrowserViewportDimension(options?.width, DEFAULT_BROWSER_VIEWPORT_WIDTH);
    const height = normalizeBrowserViewportDimension(
      options?.height,
      DEFAULT_BROWSER_VIEWPORT_HEIGHT,
    );
    const startUrl = validateAutomationNavigationUrl(options?.startUrl ?? 'about:blank');

    const window = new BrowserWindow({
      show: !headless,
      width,
      height,
      useContentSize: true,
      paintWhenInitiallyHidden: true,
      webPreferences: {
        session: profileSession,
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
        offscreen: headless,
      },
    });
    window.setContentSize(width, height);
    window.webContents.setWindowOpenHandler(() => ({
      action: 'allow',
      overrideBrowserWindowOptions: {
        show: !headless,
        width: Math.min(width, 640),
        height: Math.min(height, 560),
        useContentSize: true,
        paintWhenInitiallyHidden: true,
        webPreferences: {
          session: profileSession,
          contextIsolation: true,
          nodeIntegration: false,
          sandbox: true,
          offscreen: headless,
        },
      },
    }));

    const instance: BrowserAutomationInstance = {
      id: instanceId,
      profile: profileRoot,
      chromiumProfilePath,
      electronSession: profileSession,
      window,
      childWindows: [],
      startedAt: new Date(),
      timeout,
      network: [],
      networkStartedAt: Date.now(),
      pendingRequests: new Map(),
    };

    window.webContents.on('did-create-window', childWindow => {
      childWindow.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
      instance.childWindows.push(childWindow);
    });

    this.browserInstances.set(instanceId, instance);
    this.attachBrowserInstanceObservers(instance);

    try {
      await this.loadBrowserWindowUrl(
        instance,
        startUrl,
        timeout,
        'sessionOpen navigation timed out',
      );
      if (options?.closeOnTimeout !== false) {
        instance.timeoutHandle = setTimeout(() => {
          this.closeBrowserInstanceById(instanceId).catch((error: unknown) => {
            console.error(`[AutomationRpcServer] Error closing timed-out browser instance:`, error);
          });
        }, timeout + SCRIPT_COMPLETION_GRACE_MS);
      }
      return instance;
    } catch (error) {
      await this.closeBrowserInstanceById(instanceId);
      throw error;
    }
  }

  /**
   * Validate SessionOpenRequest parameters.
   */
  private validateSessionOpenRequest(params: unknown): SessionOpenRequest {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.profile !== 'string' || obj.profile.trim() === '') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'profile must be a non-empty string');
    }

    if (obj.options !== undefined) {
      if (typeof obj.options !== 'object' || obj.options === null) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options must be an object');
      }

      const options = obj.options as Record<string, unknown>;
      if (options.headless !== undefined && typeof options.headless !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.headless must be a boolean');
      }
      if (options.startUrl !== undefined && typeof options.startUrl !== 'string') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.startUrl must be a string');
      }
      if (options.timeout !== undefined && typeof options.timeout !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeout must be a number');
      }
      validateFiniteIntegerRange(
        options.timeout,
        'options.timeout',
        1,
        MAX_AUTOMATION_SESSION_TIMEOUT_MS,
      );
      if (options.width !== undefined && typeof options.width !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.width must be a number');
      }
      validateBrowserViewportDimension(options.width, 'options.width');
      if (options.height !== undefined && typeof options.height !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.height must be a number');
      }
      validateBrowserViewportDimension(options.height, 'options.height');
    }

    return params as SessionOpenRequest;
  }

  private async handleSessionEvalScript(params: unknown): Promise<SessionEvalScriptResponse> {
    const request = this.validateSessionEvalScriptRequest(params);
    const instanceId = request.instance_id ?? request.instanceId;
    const instance = this.browserInstances.get(instanceId);
    if (!instance || instance.window.isDestroyed()) {
      return {
        result: null,
        artifacts: [],
        events: [],
        error: {
          code: 'PROFILE_NOT_READY',
          message: `Browser instance not ready: ${instanceId}`,
        },
      };
    }

    const startedAt = Date.now();
    const events: BrowserRunEvent[] = [];
    const artifacts: BrowserRunArtifact[] = [];
    let artifactBytes = 0;
    const timeoutMs = request.options?.timeoutMs ?? 60000;
    const memoryBaselineBytes = process.memoryUsage().rss;
    let scriptWatchdog: ReturnType<typeof setTimeout> | undefined;
    const pushEvent = (event: Omit<BrowserRunEvent, 'ts_ms'>): void => {
      events.push({ ...event, ts_ms: Date.now() - startedAt });
    };

    const recordArtifact = (name: string, body: Buffer, mimeType?: string): { path: string } => {
      const path = sanitizeArtifactName(name);
      if (artifactBytes + body.length > 5 * 1024 * 1024) {
        throw browserError(
          'INTERNAL',
          `artifact output exceeds 5 MiB cap (${artifactBytes + body.length} bytes)`,
        );
      }
      artifactBytes += body.length;
      artifacts.push({
        name: path.replace(/\.[^.]+$/, '') || path,
        path,
        mime: inferArtifactMime(path, mimeType),
        bytes: body.length,
        body_base64: body.toString('base64'),
      });
      return { path };
    };

    try {
      enforceMemoryGrowthCap(memoryBaselineBytes, request.options?.memoryCapBytes);
      await this.installBrowserPageEventBridge(instance);
      instance.runEventSink = pushEvent;
      const scriptDeadlineMs = Date.now() + timeoutMs;
      const browser = this.createBrowserGlobal(
        instance,
        request.profile,
        recordArtifact,
        request.options?.includeBody === true,
        scriptDeadlineMs,
      );
      const runConsole = createRunConsole(pushEvent);
      const context = vm.createContext({
        browser,
        console: runConsole,
        Buffer,
        TextEncoder,
        TextDecoder,
        URL,
        setTimeout,
        clearTimeout,
      });
      const source = `"use strict"; (async () => { ${request.script}\n })()`;
      const result = await Promise.race([
        vm.runInContext(source, context, {
          timeout: Math.min(timeoutMs, 5000),
        }) as Promise<unknown>,
        new Promise<never>((_, reject) => {
          scriptWatchdog = setTimeout(
            () => reject(browserError('TIMEOUT', 'browser script timed out')),
            timeoutMs + SCRIPT_COMPLETION_GRACE_MS,
          );
        }),
      ]);
      enforceMemoryGrowthCap(memoryBaselineBytes, request.options?.memoryCapBytes);
      return { result: result ?? null, artifacts, events };
    } catch (error) {
      const mapped = mapBrowserError(error);
      return {
        result: null,
        artifacts,
        events,
        error: mapped,
      };
    } finally {
      if (scriptWatchdog !== undefined) {
        clearTimeout(scriptWatchdog);
      }
      if (instance.runEventSink === pushEvent) {
        instance.runEventSink = undefined;
      }
    }
  }

  private validateSessionEvalScriptRequest(params: unknown): Required<SessionEvalScriptRequest> {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;
    const instanceId = obj.instance_id ?? obj.instanceId;
    if (typeof instanceId !== 'string' || instanceId.trim() === '') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'instance_id must be a non-empty string');
    }
    if (typeof obj.script !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'script must be a string');
    }
    if (obj.profile !== undefined && (typeof obj.profile !== 'object' || obj.profile === null)) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'profile must be an object');
    }
    if (obj.options !== undefined && (typeof obj.options !== 'object' || obj.options === null)) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options must be an object');
    }

    const options = (obj.options ?? {}) as Record<string, unknown>;
    if (options.timeoutMs !== undefined && typeof options.timeoutMs !== 'number') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeoutMs must be a number');
    }
    validateFiniteIntegerRange(options.timeoutMs, 'options.timeoutMs', 1, MAX_SCRIPT_TIMEOUT_MS);
    if (options.includeBody !== undefined && typeof options.includeBody !== 'boolean') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.includeBody must be a boolean');
    }
    if (options.memoryCapBytes !== undefined && typeof options.memoryCapBytes !== 'number') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.memoryCapBytes must be a number');
    }
    validateFiniteIntegerRange(
      options.memoryCapBytes,
      'options.memoryCapBytes',
      1,
      MAX_SCRIPT_MEMORY_CAP_BYTES,
    );

    return {
      instance_id: instanceId,
      instanceId,
      script: obj.script,
      profile: (obj.profile ?? {}) as { name?: string; root?: string },
      options: {
        timeoutMs: (options.timeoutMs as number | undefined) ?? 60000,
        includeBody: (options.includeBody as boolean | undefined) ?? false,
        memoryCapBytes: (options.memoryCapBytes as number | undefined) ?? 256 * 1024 * 1024,
      },
    };
  }

  private attachBrowserInstanceObservers(instance: BrowserAutomationInstance): void {
    instance.window.webContents.on('console-message', (_event, level, message) => {
      const normalized = typeof level === 'string' ? level : String(level);
      if (message.startsWith('__AH_BROWSER_PAGEERROR__:')) {
        instance.networkStartedAt = instance.networkStartedAt || Date.now();
        instance.runEventSink?.({
          type: 'pageerror',
          text: message.slice('__AH_BROWSER_PAGEERROR__:'.length),
        });
        return;
      }
      instance.runEventSink?.({ type: 'console', level: normalized, text: message });
      // Console messages are copied during a run by installBrowserPageEventBridge;
      // this listener keeps the webContents alive for host-level diagnostics.
      writeProtocolSafeDiagnostic(`[ah browser console:${normalized}] ${message}`);
    });

    instance.electronSession.setPermissionRequestHandler((_webContents, permission, callback) => {
      instance.runEventSink?.({ type: 'permissionrequest', text: permission });
      writeProtocolSafeDiagnostic(`[ah browser permissionrequest] ${permission}`);
      callback(false);
    });

    const filter = { urls: ['http://*/*', 'https://*/*'] };
    instance.electronSession.webRequest.onBeforeRequest(filter, (details, callback) => {
      instance.pendingRequests.set(details.id.toString(), {
        url: details.url,
        method: details.method,
        startedAt: Date.now(),
      });
      callback({});
    });
    instance.electronSession.webRequest.onCompleted(filter, details => {
      const started = instance.pendingRequests.get(details.id.toString());
      instance.pendingRequests.delete(details.id.toString());
      instance.network.push({
        url: details.url,
        method: started?.method ?? details.method,
        status: details.statusCode,
        requestHeaders: {},
        responseHeaders: normalizeHeaders(details.responseHeaders),
        timing: {
          startedMs: (started?.startedAt ?? Date.now()) - instance.networkStartedAt,
          durationMs: Date.now() - (started?.startedAt ?? Date.now()),
        },
      });
    });
    instance.electronSession.webRequest.onErrorOccurred(filter, details => {
      const started = instance.pendingRequests.get(details.id.toString());
      instance.pendingRequests.delete(details.id.toString());
      instance.network.push({
        url: details.url,
        method: started?.method ?? details.method,
        requestHeaders: {},
        timing: {
          startedMs: (started?.startedAt ?? Date.now()) - instance.networkStartedAt,
          durationMs: Date.now() - (started?.startedAt ?? Date.now()),
        },
      });
    });
  }

  private async installBrowserPageEventBridge(instance: BrowserAutomationInstance): Promise<void> {
    if (instance.window.isDestroyed()) {
      throw browserError('PROFILE_NOT_READY', 'browser window is closed');
    }
    await instance.window.webContents.executeJavaScript(
      `
      (() => {
        if (window.__ahBrowserEventsInstalled) return;
        Object.defineProperty(window, "__ahBrowserEventsInstalled", { value: true });
        window.addEventListener("error", event => {
          console.error("__AH_BROWSER_PAGEERROR__:" + (event.error?.message || event.message || "page error"));
        });
        window.addEventListener("unhandledrejection", event => {
          console.error("__AH_BROWSER_PAGEERROR__:" + (event.reason?.message || String(event.reason)));
        });
      })();
      `,
      true,
    );
  }

  private createBrowserGlobal(
    instance: BrowserAutomationInstance,
    profile: { name?: string; root?: string },
    recordArtifact: (name: string, body: Buffer, mimeType?: string) => { path: string },
    includeBody: boolean,
    scriptDeadlineMs: number,
  ): Record<string, unknown> {
    const webContents = instance.window.webContents;
    const operationDeadline = (timeoutMs: number | undefined): number =>
      Math.min(Date.now() + (timeoutMs ?? 60000), scriptDeadlineMs);
    const operationTimeout = (timeoutMs: number | undefined): number =>
      Math.max(1, operationDeadline(timeoutMs) - Date.now());
    const runInPage = async <T>(script: string): Promise<T> => {
      try {
        return (await webContents.executeJavaScript(script, true)) as T;
      } catch (error) {
        throw browserError(
          errorCodeFromMessage(error, 'EVAL_ERROR'),
          error instanceof Error ? error.message : String(error),
        );
      }
    };

    return Object.freeze({
      goto: async (url: string, opts?: { waitUntil?: string; timeout?: number }) => {
        try {
          const approvedUrl = validateAutomationNavigationUrl(url);
          await this.loadBrowserWindowUrl(
            instance,
            approvedUrl,
            operationTimeout(opts?.timeout),
            'navigation timed out',
            opts?.waitUntil,
          );
          await this.installBrowserPageEventBridge(instance);
          return { url: webContents.getURL(), status: 200 };
        } catch (error) {
          throw browserError(
            errorCodeFromMessage(error, 'NAVIGATION_FAILED'),
            error instanceof Error ? error.message : String(error),
          );
        }
      },
      dom: async (opts?: { accessibility?: boolean; html?: boolean; selector?: string }) => {
        if (opts?.html) {
          return runInPage<string>(domHtmlScript(opts.selector));
        }
        return runInPage<unknown>(accessibilitySnapshotScript(opts?.selector));
      },
      screenshot: async (
        name: string,
        opts?: {
          fullPage?: boolean;
          selector?: string;
          type?: string;
          quality?: number;
          preferPlaywright?: boolean;
        },
      ) => {
        const preferPlaywright = opts?.preferPlaywright === true;
        if (!preferPlaywright && !opts?.selector && webContents.isOffscreen()) {
          const image = await this.captureBrowserWindowPng(
            instance,
            opts?.fullPage === true,
            runInPage,
          );
          return recordArtifact(name, image, 'image/png');
        }

        try {
          const page =
            instance.page ??
            (await this.attachPlaywrightToBrowserInstance(instance, instance.timeout));
          instance.page = page;
          await page
            .waitForLoadState('domcontentloaded', {
              timeout: Math.min(instance.timeout, 10000),
            })
            .catch(() => undefined);

          const image = opts?.selector
            ? await (async () => {
                const element = await page.$(opts.selector!);
                if (!element) {
                  throw browserError('SELECTOR_NOT_FOUND', `selector not found: ${opts.selector}`);
                }
                return element.screenshot({ type: 'png' });
              })()
            : await page.screenshot({ fullPage: opts?.fullPage === true, type: 'png' });
          return recordArtifact(name, Buffer.from(image), 'image/png');
        } catch (error) {
          if (!opts?.selector) {
            try {
              const image = await this.captureBrowserWindowPng(
                instance,
                opts?.fullPage === true,
                runInPage,
              );
              return recordArtifact(name, image, 'image/png');
            } catch {
              // Preserve the primary Playwright/CDP error below.
            }
          }
          throw browserError(
            errorCodeFromMessage(error, 'INTERNAL'),
            error instanceof Error ? error.message : String(error),
          );
        }
      },
      evaluate: async (
        jsExprOrFn: string | ((...args: unknown[]) => unknown),
        ...args: unknown[]
      ) => {
        const source =
          typeof jsExprOrFn === 'function'
            ? `(${jsExprOrFn.toString()})(...${JSON.stringify(args)})`
            : String(jsExprOrFn);
        return runInPage<unknown>(`Promise.resolve(${source})`);
      },
      popups: async () => {
        instance.childWindows = instance.childWindows.filter(w => !w.isDestroyed());
        return instance.childWindows.map((w, index) => ({
          index,
          url: w.webContents.getURL(),
          title: typeof w.getTitle === 'function' ? w.getTitle() : '',
        }));
      },
      evaluatePopup: async (
        indexOrExpr: number | string | ((...args: unknown[]) => unknown),
        maybeExpr?: string | ((...args: unknown[]) => unknown),
        ...args: unknown[]
      ) => {
        instance.childWindows = instance.childWindows.filter(w => !w.isDestroyed());
        const index =
          typeof indexOrExpr === 'number' ? indexOrExpr : instance.childWindows.length - 1;
        const expr = typeof indexOrExpr === 'number' ? maybeExpr : indexOrExpr;
        const popup = instance.childWindows[index];
        if (!popup || popup.isDestroyed()) {
          throw browserError('SELECTOR_NOT_FOUND', `popup window not found at index ${index}`);
        }
        const source =
          typeof expr === 'function'
            ? `(${expr.toString()})(...${JSON.stringify(args)})`
            : String(expr);
        try {
          return await popup.webContents.executeJavaScript(`Promise.resolve(${source})`, true);
        } catch (error) {
          throw browserError(
            errorCodeFromMessage(error, 'EVAL_ERROR'),
            error instanceof Error ? error.message : String(error),
          );
        }
      },
      fetch: async (url: string, init?: RequestInit) => {
        const approvedUrl = validateAutomationFetchUrl(url);
        const payload = JSON.stringify({ url: approvedUrl, init: init ?? {}, includeBody });
        const responseBodySnippet = includeBody ? 'result.body = await response.text();' : '';
        return runInPage<unknown>(
          `fetch(${payload}.url, ${payload}.init).then(async response => {
            const headers = {};
            response.headers.forEach((value, key) => { headers[key] = value; });
            const result = { status: response.status, headers };
            ${responseBodySnippet}
            return result;
          })`,
        );
      },
      network: async () => instance.network.map(entry => ({ ...entry })),
      clearNetwork: () => {
        instance.network = [];
        instance.pendingRequests.clear();
        instance.networkStartedAt = Date.now();
      },
      click: async (selector: string) => {
        const ok = await runInPage<boolean>(
          `(() => {
            const el = document.querySelector(${JSON.stringify(selector)});
            if (!el) return false;
            el.click();
            return true;
          })()`,
        );
        if (!ok) throw browserError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`);
      },
      type: async (selector: string, text: string) => {
        const ok = await runInPage<boolean>(
          `(() => {
            const el = document.querySelector(${JSON.stringify(selector)});
            if (!el) return false;
            el.focus();
            el.value = ${JSON.stringify(text)};
            el.dispatchEvent(new Event("input", { bubbles: true }));
            return true;
          })()`,
        );
        if (!ok) throw browserError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`);
      },
      waitFor: async (selector: string, opts?: { timeout?: number; state?: string }) => {
        const deadline = operationDeadline(opts?.timeout);
        const state = opts?.state ?? 'attached';
        while (Date.now() < deadline) {
          const ok = await runInPage<boolean>(
            `(() => {
              const el = document.querySelector(${JSON.stringify(selector)});
              if (${JSON.stringify(state)} === "hidden") return !el;
              if (!el) return false;
              if (${JSON.stringify(state)} === "visible") {
                const style = getComputedStyle(el);
                return style.visibility !== "hidden" && style.display !== "none";
              }
              return true;
            })()`,
          );
          if (ok) return;
          await new Promise(resolve => setTimeout(resolve, 50));
        }
        throw browserError('SELECTOR_NOT_FOUND', `selector not found before timeout: ${selector}`);
      },
      waitForText: async (text: string, opts?: { timeout?: number }) => {
        const needle = String(text ?? '');
        const deadline = operationDeadline(opts?.timeout);
        while (Date.now() < deadline) {
          const ok = await runInPage<boolean>(
            `(() => {
              const body = document.body;
              const pageText = body ? (body.innerText || body.textContent || "") : "";
              return pageText.includes(${JSON.stringify(needle)});
            })()`,
          );
          if (ok) return;
          await new Promise(resolve => setTimeout(resolve, 50));
        }
        throw browserError('SELECTOR_NOT_FOUND', `text not found before timeout: ${needle}`);
      },
      cookies: async (domain?: string) => {
        return instance.electronSession.cookies.get(domain ? { domain } : {});
      },
      artifact: async (name: string, body: string | Uint8Array, mimeType?: string) => {
        return recordArtifact(name, Buffer.isBuffer(body) ? body : Buffer.from(body), mimeType);
      },
      profile: Object.freeze({
        name: profile.name ?? 'default',
        root: profile.root ?? instance.profile,
      }),
      dispose: async () => undefined,
    });
  }

  private async captureBrowserWindowPng(
    instance: BrowserAutomationInstance,
    fullPage: boolean,
    runInPage: <T>(script: string) => Promise<T>,
  ): Promise<Buffer> {
    const { window } = instance;
    const webContents = window.webContents;
    const bounds = window.getBounds();
    try {
      if (fullPage) {
        const size = await runInPage<{ width: number; height: number }>(
          `(() => ({
            width: Math.max(document.documentElement.scrollWidth, document.body?.scrollWidth || 0, ${bounds.width}),
            height: Math.max(document.documentElement.scrollHeight, document.body?.scrollHeight || 0, ${bounds.height})
          }))()`,
        );
        window.setSize(
          Math.max(bounds.width, Math.min(size.width, 4096)),
          Math.max(bounds.height, Math.min(size.height, 20000)),
        );
        await new Promise(resolve => setTimeout(resolve, 50));
      }

      if (webContents.isOffscreen()) {
        return this.captureOffscreenPaintPng(instance);
      }
      const image = await webContents.capturePage();
      return image.toPNG();
    } finally {
      if (fullPage) {
        window.setBounds(bounds);
      }
    }
  }

  private async captureOffscreenPaintPng(instance: BrowserAutomationInstance): Promise<Buffer> {
    const webContents = instance.window.webContents;
    return await new Promise<Buffer>((resolve, reject) => {
      let settled = false;
      let lastRejectedFrameReason = 'no paint frame received';
      let retryHandle: ReturnType<typeof setTimeout> | undefined;
      const cleanup = (): void => {
        settled = true;
        clearTimeout(timeout);
        if (retryHandle !== undefined) {
          clearTimeout(retryHandle);
        }
        webContents.removeListener('paint', onPaint);
      };
      const requestPaint = (): void => {
        if (settled) {
          return;
        }
        if (!webContents.isPainting()) {
          webContents.startPainting();
        }
        webContents.invalidate();
      };
      const timeout = setTimeout(
        () => {
          cleanup();
          reject(browserError('TIMEOUT', `screenshot paint timed out: ${lastRejectedFrameReason}`));
        },
        Math.min(instance.timeout, 5000),
      );

      const onPaint = (_event: unknown, _dirtyRect: Rectangle, image: NativeImage): void => {
        const png = image.toPNG();
        const frameCheck = usableOffscreenPaintFrame(image, png);
        if (frameCheck.ok) {
          cleanup();
          resolve(png);
          return;
        }
        lastRejectedFrameReason = frameCheck.reason;
        retryHandle = setTimeout(requestPaint, 50);
      };

      webContents.on('paint', onPaint);
      requestPaint();
    });
  }

  private async loadBrowserWindowUrl(
    instance: BrowserAutomationInstance,
    url: string,
    timeoutMs: number,
    timeoutMessage: string,
    waitUntil?: string,
  ): Promise<void> {
    const webContents = instance.window.webContents;
    let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
    let domReady = false;
    let resolveEarly: (() => void) | undefined;
    const waitForDomOnly = waitUntil === 'domcontentloaded' || waitUntil === 'commit';
    const onDomReady = (): void => {
      domReady = true;
      resolveEarly?.();
    };
    webContents.on('dom-ready', onDomReady);
    try {
      const loadPromise = instance.window.loadURL(url).catch(async (error: unknown) => {
        const message = error instanceof Error ? error.message : String(error);
        const errno = (error as { errno?: number } | null)?.errno;
        if (errno === -3 || message.includes('ERR_ABORTED')) {
          if (domReady) {
            return;
          }
          await new Promise<void>(resolve => {
            resolveEarly = resolve;
          });
          return;
        }
        throw error;
      });
      const candidates: Promise<void>[] = [
        loadPromise,
        new Promise<void>((resolve, reject) => {
          timeoutHandle = setTimeout(
            () => {
              if (domReady) {
                resolve();
                return;
              }
              if (!instance.window.isDestroyed()) {
                instance.window.webContents.stop();
              }
              reject(browserError('TIMEOUT', timeoutMessage));
            },
            Math.max(1, timeoutMs),
          );
        }),
      ];
      if (waitForDomOnly) {
        candidates.push(
          new Promise<void>(resolve => {
            if (domReady) {
              resolve();
              return;
            }
            resolveEarly = resolve;
          }),
        );
      }
      await Promise.race(candidates);
    } finally {
      if (timeoutHandle) {
        clearTimeout(timeoutHandle);
      }
      webContents.removeListener('dom-ready', onDomReady);
    }
  }

  private async attachPlaywrightToBrowserInstance(
    instance: BrowserAutomationInstance,
    timeoutMs: number,
  ): Promise<Page> {
    const browser = await this.ensureCdpBrowser();
    const marker = `ah-browser-instance:${instance.id}`;
    // NOTE: the trailing `undefined` is load-bearing. `Object.defineProperty`
    // returns its target object (here `window`), and `executeJavaScript`
    // structured-clones the script's completion value back to the main process.
    // Returning `window` makes that clone throw "An object could not be cloned"
    // (electron/electron#23722), which aborts every attach. Evaluate to a
    // serializable value instead.
    await instance.window.webContents.executeJavaScript(
      `Object.defineProperty(window, "__ahBrowserInstanceId", { value: ${JSON.stringify(marker)}, configurable: true }); undefined;`,
      true,
    );

    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      for (const context of browser.contexts()) {
        for (const page of context.pages()) {
          const matches = await page
            .evaluate(expected => (globalThis as any).__ahBrowserInstanceId === expected, marker)
            .catch(() => false);
          if (matches) {
            return page;
          }
        }
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }

    throw new RpcError(
      JsonRpcErrorCode.SessionError,
      `Unable to attach Playwright to Electron browser instance ${instance.id}`,
    );
  }

  private async ensureCdpBrowser(): Promise<Browser> {
    if (this.cdpBrowser?.isConnected()) {
      return this.cdpBrowser;
    }

    const endpoint = await this.resolveDevToolsEndpoint();
    this.cdpBrowser = await chromium.connectOverCDP(endpoint);
    return this.cdpBrowser;
  }

  /**
   * Launch a REAL system Chromium (the `chromium` engine directive) via
   * Playwright's `launchPersistentContext` and open the given start URL.
   *
   * Chosen over the spawn+connectOverCDP path because the persistent context
   * owns the browser process directly: `context.close()` is a clean, single-call
   * teardown, and `context.pages()` gives the Page/Frame with no DevToolsActivePort
   * polling. Auth is native — the persistent context points at the SAME managed
   * chromium `--user-data-dir` the login flow populated, so the real Chromium
   * reads its own cookies. No cookie priming is performed for this engine.
   *
   * Cloudflare robustness: headless is tried first (env `AH_BROWSER_HEADED=1`
   * forces headed). The real Chromium's normal fingerprint is what clears the
   * challenge; if a headless run still trips Cloudflare, set `AH_BROWSER_HEADED=1`
   * to run headed on the nested display the automation process already inherits
   * (WAYLAND_DISPLAY / XDG_RUNTIME_DIR are passed through from the CLI).
   */
  private async launchRealChromium(
    directive: BrowserEngineDirective,
    startUrl: string,
    timeoutMs: number,
  ): Promise<{ context: BrowserContext; page: Page }> {
    const validatedStartUrl = validateAutomationNavigationUrl(startUrl ?? 'about:blank');
    // Headed clears the strongest Cloudflare (Turnstile) challenges best because
    // headless Chromium is fingerprinted regardless of profile; opt into headed
    // via `AH_BROWSER_HEADED=1` to run on the nested display the automation
    // process already inherits (WAYLAND_DISPLAY / XDG_RUNTIME_DIR). Default stays
    // headless so a normal invocation needs no display.
    const headed =
      process.env.AH_BROWSER_HEADED === '1' ||
      (process.platform === 'linux' &&
        Boolean(process.env.WAYLAND_DISPLAY) &&
        process.env.AH_BROWSER_HEADED !== '0');

    // `--password-store=basic` matches the login flow so Chromium does not block
    // on a system keyring; the next two suppress first-run/default-browser
    // interstitials. Headed on Wayland needs the Ozone platform explicitly,
    // otherwise Chromium tries X11 and aborts with "Missing X server".
    const args = ['--password-store=basic', '--no-first-run', '--no-default-browser-check'];
    if (headed && process.platform === 'linux' && process.env.WAYLAND_DISPLAY) {
      args.push('--ozone-platform=wayland', '--enable-features=UseOzonePlatform');
    }

    const context = await chromium.launchPersistentContext(directive.userDataDir, {
      executablePath: directive.executablePath,
      headless: !headed,
      timeout: timeoutMs,
      viewport: { width: DEFAULT_BROWSER_VIEWPORT_WIDTH, height: DEFAULT_BROWSER_VIEWPORT_HEIGHT },
      // Strip Playwright's `--enable-automation`: it flips navigator.webdriver
      // and other automation tells that Cloudflare's bot detection keys on.
      ignoreDefaultArgs: ['--enable-automation'],
      args,
    });

    try {
      await primePlaywrightContextCookiesFromManagedProfile(context, directive.userDataDir);
      const page = context.pages()[0] ?? (await context.newPage());
      // Apply the same stealth/visibility init script the Electron path uses so
      // navigator.webdriver stealth and Page Visibility spoofing are consistent.
      await preparePageForProviderChecks(page, timeoutMs);
      await page.goto(validatedStartUrl, {
        waitUntil: 'domcontentloaded',
        timeout: timeoutMs,
      });
      return { context, page };
    } catch (error) {
      await context.close().catch(() => undefined);
      throw error;
    }
  }

  private async resolveDevToolsEndpoint(): Promise<string> {
    const activePortPath = join(app.getPath('userData'), 'DevToolsActivePort');
    const deadline = Date.now() + 10000;

    while (Date.now() < deadline) {
      const port = readFreshDevToolsActivePort(activePortPath, AUTOMATION_PROCESS_STARTED_AT_MS);
      if (port !== null) {
        return `http://127.0.0.1:${port}`;
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }

    throw new RpcError(
      JsonRpcErrorCode.SessionError,
      `DevToolsActivePort file not found at ${activePortPath}. Electron must be started with --remote-debugging-port=0 for browser automation.`,
    );
  }

  /**
   * Validate StartSessionRequest parameters.
   */
  private validateStartSessionRequest(params: unknown): StartSessionRequest {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.provider !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'provider must be a string');
    }

    if (typeof obj.profilePath !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'profilePath must be a string');
    }

    // Validate options if present
    if (obj.options !== undefined) {
      if (typeof obj.options !== 'object' || obj.options === null) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options must be an object');
      }

      const options = obj.options as Record<string, unknown>;

      if (options.headless !== undefined && typeof options.headless !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.headless must be a boolean');
      }

      if (options.startUrl !== undefined && typeof options.startUrl !== 'string') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.startUrl must be a string');
      }

      if (options.timeout !== undefined && typeof options.timeout !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeout must be a number');
      }
      validateFiniteIntegerRange(
        options.timeout,
        'options.timeout',
        1,
        MAX_AUTOMATION_SESSION_TIMEOUT_MS,
      );

      if (options.width !== undefined && typeof options.width !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.width must be a number');
      }
      validateBrowserViewportDimension(options.width, 'options.width');

      if (options.height !== undefined && typeof options.height !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.height must be a number');
      }
      validateBrowserViewportDimension(options.height, 'options.height');
    }

    return params as StartSessionRequest;
  }

  /**
   * Get the status of a session.
   */
  private async handleGetSessionStatus(params: unknown): Promise<SessionStatus> {
    const { sessionId } = this.validateSessionIdParam(params);
    const session = this.getSession(sessionId);

    // Get current URL if window is available
    let currentUrl: string | undefined;
    if (session.window && !session.window.isDestroyed()) {
      currentUrl = session.shell?.url() ?? session.window.webContents.getURL() ?? undefined;
    }

    // Check if window is visible
    const visible = session.window?.isVisible() ?? false;

    return {
      sessionId: session.id,
      state: session.state,
      currentUrl,
      error: session.error,
      provider: session.provider,
      visible,
    };
  }

  /**
   * Send input event to a session.
   *
   * This method forwards input events (keyboard, mouse) to the session's window.
   * The event format follows web standard InputEvent/KeyboardEvent/MouseEvent structures.
   */
  private async handleSendInput(params: unknown): Promise<void> {
    const { sessionId, event } = this.validateSendInputParams(params);
    const session = this.getSession(sessionId);

    if (session.state !== 'ready') {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Session is not ready. Current state: ${session.state}`,
      );
    }

    if (!session.window || session.window.isDestroyed()) {
      throw new RpcError(JsonRpcErrorCode.SessionError, 'Session window is not available');
    }

    // Mark session as busy while processing input
    session.state = 'busy';

    try {
      // Forward input event to the webContents
      const webContents = session.window.webContents;

      // Handle different event types
      if (isKeyboardEvent(event)) {
        if (event.type === 'keydown' || event.type === 'keyDown') {
          webContents.sendInputEvent({
            type: 'keyDown',
            keyCode: event.key,
            modifiers: getModifiers(event),
          });
        } else if (event.type === 'keyup' || event.type === 'keyUp') {
          webContents.sendInputEvent({
            type: 'keyUp',
            keyCode: event.key,
            modifiers: getModifiers(event),
          });
        } else if (event.type === 'char') {
          webContents.sendInputEvent({
            type: 'char',
            keyCode: event.key,
            modifiers: getModifiers(event),
          });
        }
      } else if (isMouseEvent(event)) {
        if (event.type === 'click' || event.type === 'mousedown' || event.type === 'mouseDown') {
          webContents.sendInputEvent({
            type: 'mouseDown',
            x: event.x,
            y: event.y,
            button: event.button === 2 ? 'right' : event.button === 1 ? 'middle' : 'left',
            clickCount: event.clickCount ?? 1,
          });
        } else if (event.type === 'mouseup' || event.type === 'mouseUp') {
          webContents.sendInputEvent({
            type: 'mouseUp',
            x: event.x,
            y: event.y,
            button: event.button === 2 ? 'right' : event.button === 1 ? 'middle' : 'left',
          });
        } else if (event.type === 'mousemove' || event.type === 'mouseMove') {
          webContents.sendInputEvent({
            type: 'mouseMove',
            x: event.x,
            y: event.y,
          });
        }
      } else if (isTextInputEvent(event)) {
        // For text input, we simulate typing each character
        await webContents.insertText(event.text);
      }
    } finally {
      // Restore session state
      session.state = 'ready';
    }
  }

  /**
   * Validate sendInput parameters.
   */
  private validateSendInputParams(params: unknown): { sessionId: string; event: InputEventData } {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.sessionId !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'sessionId must be a string');
    }

    if (typeof obj.event !== 'object' || obj.event === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'event must be an object');
    }

    return { sessionId: obj.sessionId, event: obj.event as InputEventData };
  }

  /**
   * Close an automation session.
   */
  private async handleCloseSession(params: unknown): Promise<void> {
    const { sessionId } = this.validateSessionIdParam(params);
    await this.closeSessionById(sessionId);
  }

  /**
   * Show a session's window (make it visible).
   */
  private async handleShowSession(params: unknown): Promise<void> {
    const { sessionId } = this.validateSessionIdParam(params);
    const session = this.getSession(sessionId);

    if (session.shell) {
      session.shell.show();
    } else if (session.window && !session.window.isDestroyed()) {
      session.window.show();
      session.window.focus();
    }
  }

  /**
   * Hide a session's window.
   */
  private async handleHideSession(params: unknown): Promise<void> {
    const { sessionId } = this.validateSessionIdParam(params);
    const session = this.getSession(sessionId);

    if (session.shell) {
      session.shell.hide();
    } else if (session.window && !session.window.isDestroyed()) {
      session.window.hide();
    }
  }

  /**
   * List all active sessions.
   */
  private async handleListSessions(_params: unknown): Promise<SessionStatus[]> {
    const statuses: SessionStatus[] = [];

    // Use Array.from to convert Map values to array for iteration compatibility
    const sessionsArray = Array.from(this.sessions.values());
    for (const session of sessionsArray) {
      const currentUrl =
        session.shell?.url() ??
        (session.window && !session.window.isDestroyed()
          ? session.window.webContents.getURL()
          : undefined);
      const visible = session.window?.isVisible() ?? false;

      statuses.push({
        sessionId: session.id,
        state: session.state,
        currentUrl,
        error: session.error,
        provider: session.provider,
        visible,
      });
    }

    return statuses;
  }

  /**
   * Graceful shutdown of all sessions and the server.
   */
  private async handleShutdown(_params: unknown): Promise<void> {
    await this.shutdown();
  }

  // ==========================================================================
  // Research Brief Handler
  // ==========================================================================

  /**
   * Submit a research brief to a chat provider.
   *
   * This method orchestrates the full lifecycle of a research query:
   * 1. Creates a new automation session with the specified provider
   * 2. Waits for the session to be ready
   * 3. Verifies authentication with the provider
   * 4. Submits the research prompt via the chat adapter
   * 5. Streams response events as JSON-RPC notifications
   * 6. Returns the complete response and cleans up the session
   *
   * @param params - SubmitResearchBriefRequest parameters
   * @returns SubmitResearchBriefResponse with the complete response
   */
  private async handleSubmitResearchBrief(params: unknown): Promise<SubmitResearchBriefResponse> {
    const request = this.validateSubmitResearchBriefRequest(params);

    // Validate provider
    if (!isValidProvider(request.provider)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidProvider,
        `Invalid provider: ${request.provider}. Valid providers: ${Object.keys(PROVIDER_URLS).join(', ')}`,
      );
    }

    // Generate session ID
    const sessionId = randomUUID();

    // Calculate timeout in milliseconds (default: 300 seconds = 5 minutes)
    const timeoutMs = (request.options?.timeout ?? 300) * 1000;
    const shouldStream = request.options?.stream !== false;

    // Create adapter based on provider
    const adapter = this.createAdapter(request.provider);

    // Create session record
    const profilePath = resolveAgentBrowserProfilePath(request.profilePath);
    const session: AutomationSession = {
      id: sessionId,
      provider: request.provider,
      profilePath,
      state: 'starting',
      shell: null,
      window: null,
      startedAt: new Date(),
      timeout: timeoutMs,
      adapter,
    };

    this.sessions.set(sessionId, session);

    // Set up session timeout
    session.timeoutHandle = setTimeout(() => {
      this.handleResearchTimeout(sessionId);
    }, timeoutMs);

    try {
      // Notify that session is starting
      if (shouldStream) {
        this.sendNotification('researchBriefStarting', {
          sessionId,
          provider: request.provider,
        });
      }

      // Determine start URL. When continuing a specific conversation, open its
      // URL directly so the cloud model has the full prior context; otherwise
      // start at the provider's default (fresh chat) URL. `--continue-session`
      // (most-recent) is resolved after auth once the sidebar is available.
      const continueConversationId = request.options?.conversationId;
      const startUrl = continueConversationId
        ? adapter.conversationUrl(continueConversationId)
        : providerStartUrlFor(request.provider, request.options?.incognito ?? false);

      const engineDirective = request.options?.engine;
      let page: Page;
      if (engineDirective?.engine === 'chromium') {
        // Real system Chromium engine (`ah ask --browser`). Launch it directly
        // and attach Playwright; auth is native (reads the managed profile's
        // cookies), so there is no Electron BrowserWindow and no cookie priming.
        const launched = await this.launchRealChromium(engineDirective, startUrl, timeoutMs);
        session.launchedContext = launched.context;
        page = launched.page;
        session.page = page;
      } else {
        // Default: Electron-hosted automated browser (BrowserWindow + CDP).
        const instance = await this.openBrowserAutomationInstance(profilePath, {
          startUrl,
          timeout: timeoutMs,
          width: request.options?.width,
          height: request.options?.height,
        });
        session.browserInstanceId = instance.id;
        session.window = instance.window;

        page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
        session.page = page;

        // The automation window is hidden / offscreen, so the page reports
        // `document.visibilityState === 'hidden'`. ChatGPT (and many SPAs) pause
        // or never start response streaming for a backgrounded tab — the assistant
        // turn appears but no tokens arrive. Defeat that: stop Electron's
        // background throttling and spoof the Page Visibility API to always report
        // a visible, focused tab (applied to the current document and re-applied on
        // every future navigation).
        try {
          instance.window.webContents.setBackgroundThrottling(false);
        } catch {
          /* best effort */
        }
        // Stealth + visibility init script, applied before any page script runs
        // (see STEALTH_INIT_SCRIPT). chatgpt.com's edge returns 403 to every
        // /backend-api/* call when `navigator.webdriver` is set, so the UI renders but
        // no conversation can start.
        await preparePageForProviderChecks(page, timeoutMs);
      }
      await page
        .evaluate(() => {
          document.dispatchEvent(new Event('visibilitychange'));
          window.dispatchEvent(new Event('focus'));
        })
        .catch(() => undefined);

      const frame = page.mainFrame();
      session.frame = frame;

      // Update session state
      session.state = 'ready';

      // Verify authentication. domcontentloaded fires before React renders the
      // UI elements verifyLogin checks for, and on slow / headless / GPU-less
      // hosts that render can take many seconds — a single fixed-delay check
      // races it and returns 'unknown' (neither logged-in nor logged-out
      // matched), which is then misreported as "not authenticated". Poll
      // instead: accept the first 'authenticated', otherwise keep checking up to
      // a deadline before giving up.
      let loginStatus = await adapter.verifyLogin(frame);
      const authDeadline = Date.now() + 25000;
      while (loginStatus.status !== 'authenticated' && Date.now() < authDeadline) {
        await new Promise(resolve => setTimeout(resolve, 1500));
        loginStatus = await adapter.verifyLogin(frame);
      }

      if (loginStatus.status !== 'authenticated') {
        const pageUrl = frame.url();
        throw new RpcError(
          JsonRpcErrorCode.AuthenticationFailed,
          `Not authenticated with ${request.provider}. Please login first. (url=${pageUrl}, status=${loginStatus.status})`,
          { provider: request.provider, loginStatus },
        );
      }

      if (shouldStream) {
        this.sendNotification('researchBriefAuthenticated', {
          sessionId,
          provider: request.provider,
          username: loginStatus.username,
        });
      }

      // `--continue-session` (most recent): no explicit id was given, so pick
      // the top conversation from the now-authenticated sidebar and open it
      // before submitting. A specific `conversationId` was already opened as
      // the start URL above.
      if (!continueConversationId && request.options?.continueSession === true) {
        const opened = await adapter.openMostRecentConversation(frame);
        if (!opened) {
          console.warn(
            '[AutomationRpcServer] continueSession requested but no prior conversation was found; starting a fresh chat',
          );
        }
      }

      // Select model if specified
      if (request.options?.model) {
        try {
          await adapter.selectModel(frame, request.options.model);
        } catch (error) {
          // Model selection might not be supported or the model might not exist
          console.warn(
            `[AutomationRpcServer] Failed to select model ${request.options.model}:`,
            error,
          );
        }
      }

      // Mark session as busy during prompt submission
      session.state = 'busy';

      // Submit the prompt and stream events
      let content = '';
      let model: string | undefined;
      let durationMs: number | undefined;
      const startTime = Date.now();

      // Determine whether to use deep research mode
      const useDeepResearch = request.options?.deepResearch === true;

      // Get the appropriate event generator based on mode
      const eventGenerator = useDeepResearch
        ? adapter.startDeepResearch(frame, request.researchBrief, {
            maxDurationMs: timeoutMs,
          })
        : adapter.submitPrompt(frame, request.researchBrief, {
            timeout: timeoutMs,
            mode: request.options?.thinkingLevel,
          });

      for await (const event of eventGenerator) {
        // Stream event to client if streaming is enabled
        if (shouldStream) {
          this.sendNotification('researchBriefEvent', {
            sessionId,
            event: chatStreamEventToJson(event),
          });
        }

        // Collect response data
        switch (event.event) {
          case 'started':
            model = event.model;
            break;
          case 'text_delta':
            content += event.content;
            break;
          case 'completed':
            durationMs = event.durationMs;
            // Prefer the authoritative final snapshot when the adapter provides
            // it: a re-rendering response can make accumulated deltas duplicate
            // text, so the last full snapshot is the correct response.
            if (event.content && event.content.length > 0) {
              content = event.content;
            }
            break;
          case 'failed':
            throw new RpcError(
              JsonRpcErrorCode.StreamingError,
              `Streaming failed: ${event.error}`,
              { errorCode: event.errorCode, recoverable: event.recoverable },
            );
        }
      }

      // Calculate duration if not provided
      if (durationMs === undefined) {
        durationMs = Date.now() - startTime;
      }

      // Session completed successfully
      session.state = 'ready';

      // Read the service's conversation id from the URL now that the submit
      // has landed (the service mints/updates the id once the first message of
      // a thread is sent). This is what a caller passes back as
      // `options.conversationId` to continue the same thread later.
      const conversationId = adapter.conversationIdFromUrl(frame.url());

      // Clear timeout
      if (session.timeoutHandle) {
        clearTimeout(session.timeoutHandle);
        session.timeoutHandle = undefined;
      }

      // Send completion notification
      if (shouldStream) {
        this.sendNotification('researchBriefCompleted', {
          sessionId,
          durationMs,
        });
      }

      // Clean up the session unless keepAlive is requested
      const keepAlive = request.options?.keepAlive === true;
      if (!keepAlive) {
        await this.closeSessionById(sessionId);
      }

      return {
        sessionId,
        content,
        model,
        durationMs,
        conversationId,
      };
    } catch (error) {
      // Handle errors during research brief submission
      session.state = 'error';
      session.error =
        error instanceof Error ? error.message : 'Unknown error during research brief';

      // Clear timeout
      if (session.timeoutHandle) {
        clearTimeout(session.timeoutHandle);
        session.timeoutHandle = undefined;
      }

      // Send error notification if streaming
      if (shouldStream) {
        this.sendNotification('researchBriefError', {
          sessionId,
          error: session.error,
          code: error instanceof RpcError ? error.code : JsonRpcErrorCode.InternalError,
        });
      }

      // Clean up the session
      try {
        await this.closeSessionById(sessionId);
      } catch (cleanupError) {
        console.error('[AutomationRpcServer] Error during session cleanup:', cleanupError);
      }

      // Re-throw RpcErrors, wrap other errors
      if (error instanceof RpcError) {
        throw error;
      }

      throw new RpcError(JsonRpcErrorCode.SessionError, session.error);
    }
  }

  /**
   * Handle a continuation of an existing research brief session.
   *
   * This sends a follow-up prompt to an already-open browser conversation
   * (created by a prior submitResearchBrief with keepAlive=true). The browser
   * tab stays on the same conversation page, so the cloud LLM already has
   * the full context — only the new message needs to be sent.
   *
   * @param params - ContinueResearchBriefRequest
   * @returns SubmitResearchBriefResponse
   */
  private async handleContinueResearchBrief(params: unknown): Promise<SubmitResearchBriefResponse> {
    // Validate parameters
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }
    const obj = params as Record<string, unknown>;

    if (typeof obj.sessionId !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'sessionId must be a string');
    }
    if (typeof obj.prompt !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'prompt must be a string');
    }

    const sessionId = obj.sessionId as string;
    const prompt = obj.prompt as string;
    const options = (obj.options ?? {}) as Record<string, unknown>;
    const timeoutMs = ((options.timeout as number) ?? 300) * 1000;
    const shouldStream = options.stream !== false;
    const keepAlive = options.keepAlive !== false; // default true for continuations

    // Look up the existing session
    const session = this.sessions.get(sessionId);
    if (!session) {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Session ${sessionId} not found. It may have been closed or timed out.`,
      );
    }

    if (session.state !== 'ready') {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Session ${sessionId} is not ready (state: ${session.state}). Cannot continue.`,
      );
    }

    if (!session.adapter || !session.frame) {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Session ${sessionId} has no adapter or frame. It may not have been created via submitResearchBrief.`,
      );
    }

    // Reset timeout
    if (session.timeoutHandle) {
      clearTimeout(session.timeoutHandle);
    }
    session.timeoutHandle = setTimeout(() => {
      this.handleResearchTimeout(sessionId);
    }, timeoutMs);

    // Mark as busy
    session.state = 'busy';

    try {
      if (shouldStream) {
        this.sendNotification('researchBriefStarting', {
          sessionId,
          provider: session.provider,
        });
      }

      // Submit the follow-up prompt to the same page/conversation
      let content = '';
      let model: string | undefined;
      let durationMs: number | undefined;
      const startTime = Date.now();

      const eventGenerator = session.adapter.submitPrompt(session.frame, prompt, {
        timeout: timeoutMs,
        mode: (params as ContinueResearchBriefRequest).options?.thinkingLevel,
      });

      for await (const event of eventGenerator) {
        if (shouldStream) {
          this.sendNotification('researchBriefEvent', {
            sessionId,
            event: chatStreamEventToJson(event),
          });
        }

        switch (event.event) {
          case 'started':
            model = event.model;
            break;
          case 'text_delta':
            content += event.content;
            break;
          case 'completed':
            durationMs = event.durationMs;
            // Prefer the authoritative final snapshot when the adapter provides
            // it: a re-rendering response can make accumulated deltas duplicate
            // text, so the last full snapshot is the correct response.
            if (event.content && event.content.length > 0) {
              content = event.content;
            }
            break;
          case 'failed':
            throw new RpcError(
              JsonRpcErrorCode.StreamingError,
              `Streaming failed: ${event.error}`,
              { errorCode: event.errorCode, recoverable: event.recoverable },
            );
        }
      }

      if (durationMs === undefined) {
        durationMs = Date.now() - startTime;
      }

      session.state = 'ready';

      if (session.timeoutHandle) {
        clearTimeout(session.timeoutHandle);
        session.timeoutHandle = undefined;
      }

      if (shouldStream) {
        this.sendNotification('researchBriefCompleted', {
          sessionId,
          durationMs,
        });
      }

      // Close session unless keepAlive
      if (!keepAlive) {
        await this.closeSessionById(sessionId);
      }

      return { sessionId, content, model, durationMs };
    } catch (error) {
      session.state = 'error';
      session.error = error instanceof Error ? error.message : 'Unknown error during continuation';

      if (session.timeoutHandle) {
        clearTimeout(session.timeoutHandle);
        session.timeoutHandle = undefined;
      }

      if (shouldStream) {
        this.sendNotification('researchBriefError', {
          sessionId,
          error: session.error,
          code: error instanceof RpcError ? error.code : JsonRpcErrorCode.InternalError,
        });
      }

      // Clean up on error
      try {
        await this.closeSessionById(sessionId);
      } catch (cleanupError) {
        console.error('[AutomationRpcServer] Error during session cleanup:', cleanupError);
      }

      if (error instanceof RpcError) {
        throw error;
      }
      throw new RpcError(JsonRpcErrorCode.SessionError, session.error);
    }
  }

  /**
   * Create a chat adapter for the specified provider.
   *
   * @param provider - The provider type
   * @returns ChatServiceAdapter instance
   */
  private createAdapter(provider: ProviderType): ChatServiceAdapter {
    const runtime = detectAutomationBrowserRuntime();
    if (!isSupportedAutomationBrowserRuntime(runtime, SUPPORTED_CHROMIUM_MAJOR_RANGE)) {
      const error = ChatError.unsupportedBrowserVersion(runtime, SUPPORTED_CHROMIUM_MAJOR_RANGE);
      throw new RpcError(JsonRpcErrorCode.SessionError, error.message, error.toJSON());
    }

    switch (provider) {
      case 'chatgpt':
        return new ChatGptAdapter(runtime);
      case 'claude':
        return new ClaudeAdapter(runtime);
      case 'gemini':
        return new GeminiAdapter(runtime);
      case 'grok':
        return new GrokAdapter(runtime);
      default:
        throw new RpcError(
          JsonRpcErrorCode.InvalidProvider,
          `Adapter not available for provider: ${provider}`,
        );
    }
  }

  /**
   * Validate SubmitResearchBriefRequest parameters.
   */
  private validateSubmitResearchBriefRequest(params: unknown): SubmitResearchBriefRequest {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.provider !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'provider must be a string');
    }

    if (typeof obj.profilePath !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'profilePath must be a string');
    }

    if (typeof obj.researchBrief !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'researchBrief must be a string');
    }

    if (obj.researchBrief.trim() === '') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'researchBrief cannot be empty');
    }

    // Validate options if present
    if (obj.options !== undefined) {
      if (typeof obj.options !== 'object' || obj.options === null) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options must be an object');
      }

      const options = obj.options as Record<string, unknown>;

      if (options.timeout !== undefined && typeof options.timeout !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeout must be a number');
      }

      if (options.timeout !== undefined && options.timeout <= 0) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeout must be positive');
      }

      if (options.stream !== undefined && typeof options.stream !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.stream must be a boolean');
      }

      if (options.model !== undefined && typeof options.model !== 'string') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.model must be a string');
      }

      if (options.thinkingLevel !== undefined && typeof options.thinkingLevel !== 'string') {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.thinkingLevel must be a string',
        );
      }

      if (options.width !== undefined && typeof options.width !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.width must be a number');
      }
      validateBrowserViewportDimension(options.width, 'options.width');

      if (options.height !== undefined && typeof options.height !== 'number') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.height must be a number');
      }
      validateBrowserViewportDimension(options.height, 'options.height');

      if (options.browserExecutable !== undefined) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.browserExecutable is no longer supported; browser automation uses the Electron app browser',
        );
      }

      if (options.deepResearch !== undefined && typeof options.deepResearch !== 'boolean') {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.deepResearch must be a boolean',
        );
      }

      if (options.conversationId !== undefined && typeof options.conversationId !== 'string') {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.conversationId must be a string',
        );
      }

      if (options.continueSession !== undefined && typeof options.continueSession !== 'boolean') {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.continueSession must be a boolean',
        );
      }

      if (options.incognito !== undefined && typeof options.incognito !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.incognito must be a boolean');
      }

      validateEngineDirective(options.engine);
    }

    return params as SubmitResearchBriefRequest;
  }

  /**
   * Handle research timeout.
   * Called when a research brief exceeds its timeout duration.
   */
  private handleResearchTimeout(sessionId: string): void {
    const session = this.sessions.get(sessionId);
    if (!session) {
      return;
    }

    console.error(`[AutomationRpcServer] Research brief ${sessionId} timed out`);

    session.state = 'error';
    session.error = 'Research brief timed out';

    // Notify about timeout
    this.sendNotification('researchBriefTimeout', { sessionId });

    // Close the session
    this.closeSessionById(sessionId).catch((err: unknown) => {
      console.error(`[AutomationRpcServer] Error closing timed-out research session:`, err);
    });
  }

  // ==========================================================================
  // Helper Methods
  // ==========================================================================

  /**
   * Validate sessionId parameter.
   */
  private validateSessionIdParam(params: unknown): { sessionId: string } {
    if (typeof params !== 'object' || params === null) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'params must be an object');
    }

    const obj = params as Record<string, unknown>;

    if (typeof obj.sessionId !== 'string') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'sessionId must be a string');
    }

    return { sessionId: obj.sessionId };
  }

  /**
   * Get a session by ID, throwing if not found.
   */
  private getSession(sessionId: string): AutomationSession {
    const session = this.sessions.get(sessionId);
    if (!session) {
      throw new RpcError(JsonRpcErrorCode.SessionNotFound, `Session not found: ${sessionId}`);
    }
    return session;
  }

  /**
   * Close a session by ID.
   * Cleans up all resources associated with the session.
   */
  private async closeSessionById(sessionId: string): Promise<void> {
    const session = this.sessions.get(sessionId);
    if (!session) {
      // Session doesn't exist - that's fine, treat as success
      return;
    }

    // Clear timeout
    if (session.timeoutHandle) {
      clearTimeout(session.timeoutHandle);
    }

    // Update state
    session.state = 'closed';

    // Tear down a real-Chromium engine context (closes the launched browser
    // process), mirroring the Electron BrowserWindow teardown below.
    if (session.launchedContext) {
      try {
        await session.launchedContext.close();
      } catch (error) {
        console.error('[AutomationRpcServer] Error closing launched Chromium context:', error);
      }
      session.launchedContext = undefined;
    }

    if (session.browserInstanceId) {
      await this.closeBrowserInstanceById(session.browserInstanceId);
    } else if (session.window && !session.window.isDestroyed()) {
      session.window.close();
    }

    // Remove from sessions map
    this.sessions.delete(sessionId);

    // Notify about session closure
    this.sendNotification('sessionClosed', { sessionId });
  }

  private async closeBrowserInstanceById(instanceId: string): Promise<void> {
    const instance = this.browserInstances.get(instanceId);
    if (!instance) {
      return;
    }

    if (instance.timeoutHandle) {
      clearTimeout(instance.timeoutHandle);
    }

    for (const childWindow of instance.childWindows) {
      if (!childWindow.isDestroyed()) {
        childWindow.close();
      }
    }
    instance.childWindows = [];

    if (!instance.window.isDestroyed()) {
      instance.window.close();
    }

    this.browserInstances.delete(instanceId);
    this.sendNotification('browserInstanceClosed', { instanceId });
  }

  private isBrowserInstanceOpen(instanceId: string): boolean {
    const instance = this.browserInstances.get(instanceId);
    return instance !== undefined && !instance.window.isDestroyed();
  }

  /**
   * Handle session timeout.
   */
  private handleSessionTimeout(sessionId: string): void {
    const session = this.sessions.get(sessionId);
    if (!session) {
      return;
    }

    console.error(`[AutomationRpcServer] Session ${sessionId} timed out`);

    session.state = 'error';
    session.error = 'Session timed out';

    // Notify about timeout
    this.sendNotification('sessionTimeout', { sessionId });

    // Close the session
    this.closeSessionById(sessionId).catch((err: unknown) => {
      console.error(`[AutomationRpcServer] Error closing timed-out session:`, err);
    });
  }

  /**
   * Shutdown the RPC server and all sessions.
   */
  async shutdown(): Promise<void> {
    if (this.isShuttingDown) {
      return;
    }

    this.isShuttingDown = true;

    // Closing browser sessions can stall (a wedged renderer, a CDP call that
    // never settles). Bound the whole shutdown so a lost parent can never leave
    // this process behind; `app.quit()` below normally wins the race.
    armShutdownDeadline(this.shutdownDeadlineMs, () => {
      this.stdio.writeDiagnostic(
        `[AutomationRpcServer] graceful shutdown exceeded ${this.shutdownDeadlineMs}ms; forcing exit`,
      );
      this.exitProcess(SHUTDOWN_DEADLINE_EXIT_CODE);
    });

    // Close readline interface
    if (this.readline) {
      this.readline.close();
      this.readline = null;
    }

    // Close all sessions
    const sessionIds = Array.from(this.sessions.keys());
    for (const sessionId of sessionIds) {
      try {
        await this.closeSessionById(sessionId);
      } catch (error) {
        console.error(`[AutomationRpcServer] Error closing session ${sessionId}:`, error);
      }
    }

    const browserInstanceIds = Array.from(this.browserInstances.keys());
    for (const instanceId of browserInstanceIds) {
      try {
        await this.closeBrowserInstanceById(instanceId);
      } catch (error) {
        console.error(`[AutomationRpcServer] Error closing browser instance ${instanceId}:`, error);
      }
    }

    // Notify about shutdown (sendNotification drops it when the parent is
    // gone). The stream error listeners stay attached until exit: this write
    // may still fail asynchronously if the parent exits right after
    // requesting shutdown.
    this.sendNotification('shutdown', {});

    // Quit the app
    app.quit();
  }

  // ==========================================================================
  // Test Helpers (exposed for unit testing)
  // ==========================================================================

  /**
   * Parse a JSON-RPC request (exposed for testing).
   */
  parseRequest(line: string): JsonRpcRequest | null {
    try {
      const parsed: unknown = JSON.parse(line.trim());
      if (this.isValidRequest(parsed)) {
        return parsed;
      }
      return null;
    } catch {
      return null;
    }
  }

  /**
   * Get the number of active sessions (exposed for testing).
   */
  getSessionCount(): number {
    return this.sessions.size;
  }

  getBrowserInstanceCount(): number {
    return this.browserInstances.size;
  }

  /**
   * Check if a session exists (exposed for testing).
   */
  hasSession(sessionId: string): boolean {
    return this.sessions.has(sessionId);
  }
}

function usableOffscreenPaintFrame(
  image: NativeImage,
  png: Buffer,
): { ok: true } | { ok: false; reason: string } {
  if (png.length === 0) {
    return { ok: false, reason: 'empty paint frame' };
  }
  if (image.isEmpty()) {
    return { ok: false, reason: 'empty native image' };
  }
  const size = image.getSize();
  if (size.width <= 0 || size.height <= 0) {
    return { ok: false, reason: `invalid native image size ${size.width}x${size.height}` };
  }
  const bitmap = image.getBitmap();
  if (bitmap.length === 0) {
    return { ok: false, reason: 'empty native image bitmap' };
  }
  if (bitmap.length >= 8 && !bitmapHasVisiblePixelVariation(bitmap)) {
    return { ok: false, reason: 'single-color paint frame' };
  }
  return { ok: true };
}

function bitmapHasVisiblePixelVariation(bitmap: Buffer): boolean {
  const bytesPerPixel = 4;
  const pixels = Math.floor(bitmap.length / bytesPerPixel);
  if (pixels < 2) {
    return true;
  }

  const first = [bitmap[0], bitmap[1], bitmap[2]];
  const step = Math.max(1, Math.floor(pixels / 4096));
  for (let pixel = 1; pixel < pixels; pixel += step) {
    const offset = pixel * bytesPerPixel;
    if (
      bitmap[offset] !== first[0] ||
      bitmap[offset + 1] !== first[1] ||
      bitmap[offset + 2] !== first[2]
    ) {
      return true;
    }
  }
  if ((pixels - 1) % step !== 0) {
    const offset = (pixels - 1) * bytesPerPixel;
    return (
      bitmap[offset] !== first[0] ||
      bitmap[offset + 1] !== first[1] ||
      bitmap[offset + 2] !== first[2]
    );
  }
  return false;
}

function browserError(code: BrowserErrorCode, message: string): Error & { code: BrowserErrorCode } {
  const error = new Error(message) as Error & { code: BrowserErrorCode };
  error.code = code;
  return error;
}

function mapBrowserError(error: unknown): { code: BrowserErrorCode; message: string } {
  if (typeof error === 'object' && error !== null && 'code' in error) {
    const code = (error as { code?: unknown }).code;
    if (
      code === 'TIMEOUT' ||
      code === 'NAVIGATION_FAILED' ||
      code === 'SELECTOR_NOT_FOUND' ||
      code === 'EVAL_ERROR' ||
      code === 'PROFILE_NOT_READY' ||
      code === 'INTERNAL'
    ) {
      return {
        code,
        message: error instanceof Error ? error.message : String(error),
      };
    }
  }

  const message = error instanceof Error ? error.message : String(error);
  return {
    code: errorCodeFromMessage(error, 'EVAL_ERROR'),
    message,
  };
}

function errorCodeFromMessage(error: unknown, fallback: BrowserErrorCode): BrowserErrorCode {
  const message =
    error instanceof Error ? error.message.toLowerCase() : String(error).toLowerCase();
  if (message.includes('timeout') || message.includes('timed out')) return 'TIMEOUT';
  if (message.includes('selector')) return 'SELECTOR_NOT_FOUND';
  if (message.includes('navigation') || message.includes('loadurl')) return 'NAVIGATION_FAILED';
  return fallback;
}

function enforceMemoryGrowthCap(baselineBytes: number, memoryCapBytes = 256 * 1024 * 1024): void {
  const growthBytes = Math.max(0, process.memoryUsage().rss - baselineBytes);
  if (growthBytes > memoryCapBytes) {
    throw browserError(
      'INTERNAL',
      `browser script host exceeded ${memoryCapBytes} byte RSS growth cap`,
    );
  }
}

function sanitizeArtifactName(name: string): string {
  const raw = String(name || 'artifact').replaceAll('\\', '/');
  const leaf = raw.split('/').filter(Boolean).pop() || 'artifact';
  return leaf.replace(/[^A-Za-z0-9._-]/g, '_');
}

function inferArtifactMime(path: string, fallback?: string): string {
  if (fallback) return fallback;
  const lowered = path.toLowerCase();
  if (lowered.endsWith('.png')) return 'image/png';
  if (lowered.endsWith('.jpg') || lowered.endsWith('.jpeg')) return 'image/jpeg';
  if (lowered.endsWith('.json')) return 'application/json';
  if (lowered.endsWith('.html')) return 'text/html';
  if (lowered.endsWith('.txt')) return 'text/plain';
  return 'application/octet-stream';
}

function normalizeHeaders(
  headers: Record<string, string | string[]> | undefined,
): Record<string, string> {
  const normalized: Record<string, string> = {};
  for (const [key, value] of Object.entries(headers ?? {})) {
    normalized[key] = Array.isArray(value) ? value.join(', ') : value;
  }
  return normalized;
}

function createRunConsole(pushEvent: (event: Omit<BrowserRunEvent, 'ts_ms'>) => void): Console {
  const logger =
    (level: string) =>
    (...args: unknown[]) => {
      pushEvent({ type: 'console', level, text: args.map(String).join(' ') });
    };
  return {
    ...console,
    log: logger('log'),
    info: logger('info'),
    warn: logger('warn'),
    error: logger('error'),
  };
}

function domHtmlScript(selector?: string): string {
  if (!selector) {
    return 'document.documentElement.outerHTML';
  }
  const selectorLiteral = JSON.stringify(selector);
  return `(() => {
    const el = document.querySelector(${selectorLiteral});
    if (!el) throw new Error("selector not found: " + ${selectorLiteral});
    return el.outerHTML;
  })()`;
}

function accessibilitySnapshotScript(selector?: string): string {
  const selectorLiteral = selector ? JSON.stringify(selector) : undefined;
  const errorLabelLiteral = JSON.stringify(selector ?? 'document');
  return `(() => {
    const root = ${selectorLiteral ? `document.querySelector(${selectorLiteral})` : 'document.body || document.documentElement'};
    if (!root) throw new Error("selector not found: " + ${errorLabelLiteral});
    const roleFor = element => {
      if (element.getAttribute("role")) return element.getAttribute("role");
      const tag = element.tagName.toLowerCase();
      if (tag === "header") return "banner";
      if (tag === "nav") return "navigation";
      if (tag === "main") return "main";
      if (tag === "footer") return "contentinfo";
      if (tag === "button") return "button";
      if (tag === "a" && element.hasAttribute("href")) return "link";
      if (/^h[1-6]$/.test(tag)) return "heading";
      return null;
    };
    const nameFor = element =>
      element.getAttribute("aria-label") ||
      element.getAttribute("title") ||
      (element.innerText || element.textContent || "").trim().replace(/\\s+/g, " ").slice(0, 120);
    const visit = element => {
      const children = Array.from(element.children).map(visit).filter(Boolean);
      const role = roleFor(element);
      if (!role) return children.length ? { role: "group", name: "", children } : null;
      const node = { role, name: nameFor(element) };
      if (children.length) node.children = children;
      return node;
    };
    return {
      role: "WebArea",
      name: document.title || "",
      children: Array.from(root.children).map(visit).filter(Boolean),
    };
  })()`;
}

// ============================================================================
// Input Event Types
// ============================================================================

interface KeyboardEventData {
  type: 'keydown' | 'keyup' | 'char' | 'keyDown' | 'keyUp';
  key: string;
  code?: string;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
}

interface MouseEventData {
  type: 'click' | 'mousedown' | 'mouseup' | 'mousemove' | 'mouseDown' | 'mouseUp' | 'mouseMove';
  x: number;
  y: number;
  button?: number;
  clickCount?: number;
}

interface TextInputEventData {
  type: 'text';
  text: string;
}

type InputEventData = KeyboardEventData | MouseEventData | TextInputEventData;

function isKeyboardEvent(event: InputEventData): event is KeyboardEventData {
  return ['keydown', 'keyup', 'char', 'keyDown', 'keyUp'].includes(event.type);
}

function isMouseEvent(event: InputEventData): event is MouseEventData {
  return [
    'click',
    'mousedown',
    'mouseup',
    'mousemove',
    'mouseDown',
    'mouseUp',
    'mouseMove',
  ].includes(event.type);
}

function isTextInputEvent(event: InputEventData): event is TextInputEventData {
  return event.type === 'text';
}

/**
 * Electron input event modifier type.
 * @see https://www.electronjs.org/docs/latest/api/structures/input-event
 */
type InputModifier =
  | 'shift'
  | 'control'
  | 'ctrl'
  | 'alt'
  | 'meta'
  | 'command'
  | 'cmd'
  | 'isKeypad'
  | 'isAutoRepeat'
  | 'leftButtonDown'
  | 'middleButtonDown'
  | 'rightButtonDown'
  | 'capsLock'
  | 'numLock'
  | 'left'
  | 'right';

function getModifiers(event: KeyboardEventData): InputModifier[] {
  const modifiers: InputModifier[] = [];
  if (event.ctrlKey) modifiers.push('ctrl');
  if (event.shiftKey) modifiers.push('shift');
  if (event.altKey) modifiers.push('alt');
  if (event.metaKey) modifiers.push('meta');
  return modifiers;
}

// ============================================================================
// Helper Functions
// ============================================================================

/**
 * Check if a provider string is valid.
 */
function isValidProvider(provider: string): provider is ProviderType {
  return Object.hasOwn(PROVIDER_URLS, provider);
}

function normalizeBrowserViewportDimension(value: number | undefined, fallback: number): number {
  if (value === undefined) {
    return fallback;
  }
  return Math.floor(value);
}

function validateBrowserViewportDimension(value: unknown, label: string): void {
  if (value === undefined) {
    return;
  }
  if (
    typeof value !== 'number' ||
    !Number.isFinite(value) ||
    value < 1 ||
    value > MAX_BROWSER_VIEWPORT_DIMENSION
  ) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${label} must be a finite number between 1 and ${MAX_BROWSER_VIEWPORT_DIMENSION}`,
    );
  }
}

function validateFiniteIntegerRange(value: unknown, label: string, min: number, max: number): void {
  if (value === undefined) {
    return;
  }
  if (
    typeof value !== 'number' ||
    !Number.isFinite(value) ||
    !Number.isInteger(value) ||
    value < min ||
    value > max
  ) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${label} must be an integer between ${min} and ${max}`,
    );
  }
}

export function readFreshDevToolsActivePort(
  activePortPath: string,
  minWrittenAtMs: number,
): number | null {
  return readFreshDevToolsActivePortWithFs(activePortPath, minWrittenAtMs, {
    closeSync,
    existsSync,
    fstatSync,
    lstatSync,
    openSync,
    readFileSync,
  });
}

type DevToolsActivePortFs = {
  closeSync: (fd: number) => void;
  existsSync: (path: string) => boolean;
  fstatSync: (fd: number) => Stats;
  lstatSync: (path: string) => Stats;
  openSync: (path: string, flags: number) => number;
  readFileSync: (fd: number, encoding: 'utf8') => string;
};

export function readFreshDevToolsActivePortWithFs(
  activePortPath: string,
  minWrittenAtMs: number,
  fsOps: DevToolsActivePortFs,
): number | null {
  if (!fsOps.existsSync(activePortPath)) {
    return null;
  }

  let metadata;
  try {
    metadata = fsOps.lstatSync(activePortPath);
  } catch (error) {
    if (isMissingFileError(error)) {
      return null;
    }
    throw error;
  }
  if (metadata.isSymbolicLink() || !metadata.isFile()) {
    throw new RpcError(
      JsonRpcErrorCode.SessionError,
      `Invalid DevToolsActivePort file at ${activePortPath}`,
    );
  }
  if (metadata.mtimeMs + 1 < minWrittenAtMs) {
    return null;
  }

  let fd: number | undefined;
  let content: string;
  try {
    fd = fsOps.openSync(activePortPath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0));
    const openedMetadata = fsOps.fstatSync(fd);
    if (
      openedMetadata.dev !== metadata.dev ||
      openedMetadata.ino !== metadata.ino ||
      openedMetadata.mtimeMs !== metadata.mtimeMs ||
      openedMetadata.size !== metadata.size ||
      !openedMetadata.isFile()
    ) {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Invalid DevToolsActivePort file at ${activePortPath}`,
      );
    }
    content = fsOps.readFileSync(fd, 'utf8');
  } catch (error) {
    if (isMissingFileError(error)) {
      return null;
    }
    if (isSymlinkOpenError(error)) {
      throw new RpcError(
        JsonRpcErrorCode.SessionError,
        `Invalid DevToolsActivePort file at ${activePortPath}`,
      );
    }
    throw error;
  } finally {
    if (fd !== undefined) {
      fsOps.closeSync(fd);
    }
  }

  const lines = content.trim().split(/\r?\n/);
  if (lines.length !== 2) {
    throw new RpcError(
      JsonRpcErrorCode.SessionError,
      `Invalid DevToolsActivePort file at ${activePortPath}`,
    );
  }

  const [portLine, websocketPath] = lines;
  if (/^\d+$/.test(portLine)) {
    const port = Number(portLine);
    if (
      Number.isInteger(port) &&
      port >= 1 &&
      port <= 65535 &&
      typeof websocketPath === 'string' &&
      websocketPath.startsWith('/devtools/browser/')
    ) {
      return port;
    }
  }
  throw new RpcError(
    JsonRpcErrorCode.SessionError,
    `Invalid DevToolsActivePort file at ${activePortPath}`,
  );
}

/**
 * Validate an optional `options.engine` browser-engine directive (shared by the
 * `sessionOpen`/`submitResearchBrief` and `verifyLoginStatus` paths). Returns
 * the parsed directive (or `undefined` for the Electron default) so callers can
 * launch a real system Chromium via {@link launchRealChromium}.
 */
function validateEngineDirective(engine: unknown): BrowserEngineDirective | undefined {
  if (engine === undefined) {
    return undefined;
  }
  if (typeof engine !== 'object' || engine === null) {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.engine must be an object');
  }
  const record = engine as Record<string, unknown>;
  if (record.engine !== 'chromium') {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      "options.engine.engine must be 'chromium' (the Electron default omits options.engine)",
    );
  }
  if (typeof record.executablePath !== 'string' || record.executablePath.trim() === '') {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      'options.engine.executablePath must be a non-empty string',
    );
  }
  if (typeof record.userDataDir !== 'string' || record.userDataDir.trim() === '') {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      'options.engine.userDataDir must be a non-empty string',
    );
  }
  return {
    engine: 'chromium',
    executablePath: record.executablePath,
    userDataDir: record.userDataDir,
  };
}

function validateLoginRpcOptions(
  options: unknown,
  allowZeroTimeout: boolean,
  maxTimeoutSecs: number,
): { timeout?: number; width?: number; height?: number; engine?: BrowserEngineDirective } {
  if (options === undefined) {
    return {};
  }
  if (typeof options !== 'object' || options === null) {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options must be an object');
  }
  const record = options as Record<string, unknown>;
  if (record.timeout !== undefined && typeof record.timeout !== 'number') {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.timeout must be a number');
  }
  if (allowZeroTimeout && record.timeout === 0) {
    // Explicitly allow the login-session "no expiry" sentinel.
  } else {
    validateFiniteIntegerRange(record.timeout, 'options.timeout', 1, maxTimeoutSecs);
  }
  if (record.width !== undefined && typeof record.width !== 'number') {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.width must be a number');
  }
  validateBrowserViewportDimension(record.width, 'options.width');
  if (record.height !== undefined && typeof record.height !== 'number') {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.height must be a number');
  }
  validateBrowserViewportDimension(record.height, 'options.height');
  return {
    timeout: record.timeout as number | undefined,
    width: record.width as number | undefined,
    height: record.height as number | undefined,
    engine: validateEngineDirective(record.engine),
  };
}

function validateProviderLoginRequest(
  params: unknown,
  methodName: string,
  allowZeroTimeout: boolean,
  maxTimeoutSecs: number,
): {
  provider: ProviderType;
  profilePath: string;
  loginProfilePath?: string;
  options: { timeout?: number; width?: number; height?: number; engine?: BrowserEngineDirective };
} {
  const req = params as {
    provider: ProviderType;
    profilePath: string;
    loginProfilePath?: unknown;
    options?: unknown;
  };
  if (!req || typeof req.provider !== 'string' || typeof req.profilePath !== 'string') {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${methodName} requires { provider, profilePath }`,
    );
  }
  if (!isValidProvider(req.provider)) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `Invalid provider: ${req.provider}. Valid providers: ${Object.keys(PROVIDER_URLS).join(', ')}`,
    );
  }

  // The *login* profile is where the system-Chromium login surface writes its
  // cookies; the automation `profilePath` is what `ah ask` later reads. They
  // differ whenever the login runs in a real system Chromium (the spec's normal
  // case). When absent, the login and automation profiles coincide (the legacy
  // same-profile handoff) — the carry gate still re-verifies the automation
  // profile before completing.
  let loginProfilePath: string | undefined;
  if (req.loginProfilePath !== undefined) {
    if (typeof req.loginProfilePath !== 'string' || req.loginProfilePath.trim() === '') {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `${methodName} loginProfilePath must be a non-empty string when provided`,
      );
    }
    loginProfilePath = req.loginProfilePath;
  }

  return {
    provider: req.provider,
    profilePath: req.profilePath,
    loginProfilePath,
    options: validateLoginRpcOptions(req.options, allowZeroTimeout, maxTimeoutSecs),
  };
}

function resolveAgentBrowserProfilePath(profilePath: string): string {
  if (!isAbsolute(profilePath)) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      'profilePath must be an absolute Agent Browser Profile path',
    );
  }

  const baseDir = resolveAgentBrowserProfilesBaseDir();
  const resolvedProfilePath = resolve(profilePath);
  const profileName = assertDirectProfileChild(baseDir, resolvedProfilePath);
  if (!PROFILE_NAME_PATTERN.test(profileName) || profileName.includes('..')) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      'profilePath must resolve to a valid Agent Browser Profile name',
    );
  }

  if (existsSync(resolvedProfilePath)) {
    if (lstatSync(resolvedProfilePath).isSymbolicLink()) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'profilePath must not resolve through a symbolic link',
      );
    }

    const realBaseDir = existsSync(baseDir) ? realpathSync(baseDir) : baseDir;
    const realProfilePath = realpathSync(resolvedProfilePath);
    assertDirectProfileChild(realBaseDir, realProfilePath);
  }

  return resolvedProfilePath;
}

export function resolveManagedAutomationUserDataDir(profilePath: string): string {
  const profileRoot = resolveAgentBrowserProfilePath(profilePath);
  return ensureManagedChromiumProfilePath(profileRoot);
}

function ensureManagedChromiumProfilePath(profileRoot: string): string {
  mkdirSync(profileRoot, { recursive: true });
  tightenPrivateDirectoryPermissions(profileRoot);

  const realProfileRoot = realpathSync(profileRoot);
  const browsersDir = ensureManagedDirectoryChild(profileRoot, realProfileRoot, 'browsers');
  const chromiumDir = ensureManagedDirectoryChild(browsersDir, realProfileRoot, 'chromium');
  ensureManagedDirectoryChild(chromiumDir, realProfileRoot, 'Default');
  return chromiumDir;
}

function resolveElectronSessionProfilePath(chromiumProfilePath: string): string {
  const defaultProfilePath = resolveManagedExistingDirectoryChild(
    chromiumProfilePath,
    chromiumProfilePath,
    'Default',
  );
  if (defaultProfilePath === null) {
    return chromiumProfilePath;
  }
  tightenPrivateDirectoryPermissions(defaultProfilePath);

  const defaultCookieCount = readSqliteCookieRowCount(
    resolveManagedChromiumCookieDbPath(defaultProfilePath, chromiumProfilePath),
  );
  if (defaultCookieCount === null || defaultCookieCount <= 0) {
    return chromiumProfilePath;
  }

  const rootCookieCount = readSqliteCookieRowCount(
    resolveManagedChromiumCookieDbPath(chromiumProfilePath, chromiumProfilePath),
  );
  if (rootCookieCount === null || rootCookieCount <= 0) {
    return defaultProfilePath;
  }

  return chromiumProfilePath;
}

function readSqliteCookieRowCount(cookieDbPath: string): number | null {
  if (!existsSync(cookieDbPath)) {
    return null;
  }
  if (!isReasonableChromiumCookieDb(cookieDbPath)) {
    return null;
  }
  const DatabaseSync = loadDatabaseSyncCtor();
  if (DatabaseSync) {
    try {
      const db = new DatabaseSync(cookieDbPath, { readOnly: true });
      try {
        const row = db.prepare('SELECT COUNT(*) AS count FROM cookies').get() as
          | { count: number }
          | undefined;
        return row?.count ?? 0;
      } finally {
        db.close();
      }
    } catch {
      return null;
    }
  }

  try {
    const out = execFileSync(
      'sqlite3',
      ['-json', cookieDbPath, 'SELECT COUNT(*) AS count FROM cookies'],
      { encoding: 'utf8', timeout: 5000 },
    ).trim();
    if (!out) {
      return 0;
    }
    const parsed = JSON.parse(out) as Array<{ count?: number }>;
    return Number(parsed[0]?.count ?? 0);
  } catch {
    return null;
  }
}

function decryptLinuxBasicChromiumCookieValue(encryptedHex: string): string | null {
  if (!encryptedHex || process.platform !== 'linux') {
    return null;
  }

  const encrypted = Buffer.from(encryptedHex, 'hex');
  if (encrypted.length <= 3 || encrypted.subarray(0, 3).toString('utf8') !== 'v10') {
    return null;
  }

  const mac = createHmac('sha1', Buffer.from('peanuts'));
  mac.update(Buffer.from('saltysalt'));
  mac.update(Buffer.from([0, 0, 0, 1]));
  const key = mac.digest().subarray(0, 16);
  const iv = Buffer.alloc(16, 0x20);
  const decipher = createDecipheriv('aes-128-cbc', key, iv);
  decipher.setAutoPadding(true);
  const plaintext = Buffer.concat([decipher.update(encrypted.subarray(3)), decipher.final()]);
  const value = plaintext.length >= 32 ? plaintext.subarray(32) : plaintext;
  return value.toString('utf8');
}

function mapRawCookieRows(rows: Record<string, unknown>[]): ChromiumCookieRow[] {
  return rows.map(row => ({
    hostKey: String(row.hostKey ?? ''),
    name: String(row.name ?? ''),
    path: String(row.path ?? '/'),
    isSecure: Boolean(row.isSecure),
    isHttpOnly: Boolean(row.isHttpOnly),
    expiresUtc: BigInt(String(row.expiresUtc ?? '0')),
    hasExpires: Boolean(row.hasExpires),
    value: String(row.value ?? ''),
    encryptedValueHex: String(row.encryptedValueHex ?? ''),
    sameSite:
      row.sameSite !== undefined && row.sameSite !== null ? Number(row.sameSite) : undefined,
  }));
}

function electronSameSiteFromChromium(
  sameSite: number | undefined,
): 'unspecified' | 'no_restriction' | 'lax' | 'strict' | undefined {
  switch (sameSite) {
    case 0:
      return 'no_restriction';
    case 1:
      return 'lax';
    case 2:
      return 'strict';
    case -1:
      return 'unspecified';
    default:
      return undefined;
  }
}

function playwrightSameSiteFromChromium(
  sameSite: number | undefined,
): 'None' | 'Lax' | 'Strict' | undefined {
  switch (sameSite) {
    case 0:
      return 'None';
    case 1:
      return 'Lax';
    case 2:
      return 'Strict';
    default:
      return undefined;
  }
}

function readLinuxChromiumCookieRows(cookieDbPath: string): ChromiumCookieRow[] {
  if (!isReasonableChromiumCookieDb(cookieDbPath)) {
    return [];
  }
  const sqlWithSameSite = [
    'SELECT',
    'host_key AS hostKey,',
    'name,',
    'path,',
    'is_secure AS isSecure,',
    'is_httponly AS isHttpOnly,',
    'CAST(expires_utc AS TEXT) AS expiresUtc,',
    'has_expires AS hasExpires,',
    'value,',
    'hex(encrypted_value) AS encryptedValueHex,',
    'samesite AS sameSite',
    'FROM cookies',
    `LIMIT ${MAX_CHROMIUM_COOKIE_ROWS}`,
  ].join(' ');
  const sqlFallback = [
    'SELECT',
    'host_key AS hostKey,',
    'name,',
    'path,',
    'is_secure AS isSecure,',
    'is_httponly AS isHttpOnly,',
    'CAST(expires_utc AS TEXT) AS expiresUtc,',
    'has_expires AS hasExpires,',
    'value,',
    'hex(encrypted_value) AS encryptedValueHex',
    'FROM cookies',
    `LIMIT ${MAX_CHROMIUM_COOKIE_ROWS}`,
  ].join(' ');

  const DatabaseSync = loadDatabaseSyncCtor();
  if (DatabaseSync) {
    try {
      const db = new DatabaseSync(cookieDbPath, { readOnly: true });
      try {
        try {
          const rows = db.prepare(sqlWithSameSite).all() as Record<string, unknown>[];
          return mapRawCookieRows(rows);
        } catch {
          const rows = db.prepare(sqlFallback).all() as Record<string, unknown>[];
          return mapRawCookieRows(rows);
        }
      } finally {
        db.close();
      }
    } catch {
      return [];
    }
  }

  for (const sql of [sqlWithSameSite, sqlFallback]) {
    try {
      const out = execFileSync('sqlite3', ['-json', cookieDbPath, sql], {
        encoding: 'utf8',
        timeout: 5000,
        maxBuffer: 32 * 1024 * 1024,
      }).trim();
      if (!out) {
        return [];
      }
      const rows = JSON.parse(out) as Record<string, unknown>[];
      return Array.isArray(rows) ? mapRawCookieRows(rows) : [];
    } catch {
      // Fall back to query without samesite if column does not exist
    }
  }
  return [];
}

async function primeLinuxChromiumCookiesIntoSession(
  profileSession: Session,
  cookieDbPath: string,
): Promise<void> {
  if (typeof profileSession.cookies?.set !== 'function') {
    return;
  }

  const rows = readLinuxChromiumCookieRows(cookieDbPath);
  for (const row of rows) {
    if (row.hasExpires && isExpiredChromiumCookie(row.expiresUtc)) {
      continue;
    }
    if (!isValidChromiumCookieName(row.name)) {
      writeProtocolSafeDiagnostic(
        `[AutomationRpcServer] Skipping Chromium cookie with invalid name ${JSON.stringify(row.name)}`,
      );
      continue;
    }
    if (!isValidChromiumCookieHost(row.hostKey)) {
      writeProtocolSafeDiagnostic(
        `[AutomationRpcServer] Skipping Chromium cookie with invalid host ${JSON.stringify(row.hostKey)}`,
      );
      continue;
    }

    let value = row.value;
    if (!value) {
      try {
        value = decryptLinuxBasicChromiumCookieValue(row.encryptedValueHex) ?? '';
      } catch (error) {
        writeProtocolSafeDiagnostic(
          `[AutomationRpcServer] Failed to decrypt Chromium cookie ${row.name} for ${row.hostKey}: ${formatUnknownError(error)}`,
        );
        continue;
      }
    }
    if (!value) {
      continue;
    }
    if (Buffer.byteLength(value, 'utf8') > MAX_CHROMIUM_COOKIE_VALUE_BYTES) {
      writeProtocolSafeDiagnostic(
        `[AutomationRpcServer] Skipping oversized Chromium cookie ${row.name} for ${row.hostKey}`,
      );
      continue;
    }

    const isHostPrefix = row.name.startsWith('__Host-');
    const isSecurePrefix = row.name.startsWith('__Secure-');
    const effectiveSecure = row.isSecure || isHostPrefix || isSecurePrefix;
    const effectivePath = isHostPrefix ? '/' : row.path || '/';
    const rawSameSite = electronSameSiteFromChromium(row.sameSite);
    const sameSite =
      rawSameSite === 'no_restriction' && !effectiveSecure ? 'unspecified' : rawSameSite;
    await profileSession.cookies
      .set({
        url: cookieUrlForChromiumRow({
          ...row,
          isSecure: effectiveSecure,
          path: effectivePath,
        }),
        name: row.name,
        value,
        domain: !isHostPrefix && row.hostKey.startsWith('.') ? row.hostKey : undefined,
        path: effectivePath,
        secure: effectiveSecure,
        httpOnly: row.isHttpOnly,
        expirationDate: row.hasExpires ? chromiumUtcToUnixSeconds(row.expiresUtc) : undefined,
        ...(sameSite !== undefined ? { sameSite } : {}),
      })
      .catch(error => {
        writeProtocolSafeDiagnostic(
          `[AutomationRpcServer] Failed to prime Electron cookie jar: ${formatUnknownError(error)}`,
        );
      });
  }

  try {
    await profileSession.cookies.flushStore();
  } catch {
    // Best effort only; the in-memory session jar is enough for verifyLogin.
  }
}

async function primePlaywrightContextCookiesFromManagedProfile(
  context: BrowserContext,
  userDataDir: string,
): Promise<void> {
  if (typeof context.addCookies !== 'function') {
    return;
  }
  const candidatePaths = [
    join(userDataDir, 'Default', 'Network', 'Cookies'),
    join(userDataDir, 'Default', 'Cookies'),
    join(userDataDir, 'Network', 'Cookies'),
    join(userDataDir, 'Cookies'),
  ].filter(p => existsSync(p));
  if (candidatePaths.length === 0) {
    return;
  }
  const mergedRows = new Map<string, ChromiumCookieRow>();
  for (const cookieDbPath of candidatePaths) {
    for (const rawRow of readLinuxChromiumCookieRows(cookieDbPath)) {
      let resolvedValue = rawRow.value;
      if (!resolvedValue && rawRow.encryptedValueHex) {
        try {
          resolvedValue = decryptLinuxBasicChromiumCookieValue(rawRow.encryptedValueHex) ?? '';
        } catch {
          resolvedValue = '';
        }
      }
      const row: ChromiumCookieRow = { ...rawRow, value: resolvedValue };
      const key = `${row.hostKey}\0${row.name}\0${row.path}`;
      const existing = mergedRows.get(key);
      if (
        !existing ||
        (row.value && !existing.value) ||
        (Boolean(row.value) === Boolean(existing.value) && row.expiresUtc >= existing.expiresUtc)
      ) {
        mergedRows.set(key, row);
      }
    }
  }
  const cookiesToAdd: Array<{
    name: string;
    value: string;
    domain?: string;
    path?: string;
    url?: string;
    expires?: number;
    httpOnly?: boolean;
    secure?: boolean;
    sameSite?: 'Strict' | 'Lax' | 'None';
  }> = [];

  for (const row of mergedRows.values()) {
    if (row.hasExpires && isExpiredChromiumCookie(row.expiresUtc)) {
      continue;
    }
    if (!isValidChromiumCookieName(row.name) || !isValidChromiumCookieHost(row.hostKey)) {
      continue;
    }
    const value = row.value;
    if (!value || Buffer.byteLength(value, 'utf8') > MAX_CHROMIUM_COOKIE_VALUE_BYTES) {
      continue;
    }
    const isHostPrefix = row.name.startsWith('__Host-');
    const isSecurePrefix = row.name.startsWith('__Secure-');
    const effectiveSecure = row.isSecure || isHostPrefix || isSecurePrefix;
    const rawSameSite = playwrightSameSiteFromChromium(row.sameSite);
    const sameSite = rawSameSite === 'None' && !effectiveSecure ? undefined : rawSameSite;
    if (isHostPrefix) {
      cookiesToAdd.push({
        name: row.name,
        value,
        url: cookieUrlForChromiumRow({ ...row, isSecure: true, path: '/' }),
        expires: row.hasExpires ? chromiumUtcToUnixSeconds(row.expiresUtc) : -1,
        httpOnly: row.isHttpOnly,
        secure: true,
        ...(sameSite !== undefined ? { sameSite } : {}),
      });
    } else {
      cookiesToAdd.push({
        name: row.name,
        value,
        domain: row.hostKey,
        path: row.path || '/',
        expires: row.hasExpires ? chromiumUtcToUnixSeconds(row.expiresUtc) : -1,
        httpOnly: row.isHttpOnly,
        secure: effectiveSecure,
        ...(sameSite !== undefined ? { sameSite } : {}),
      });
    }
  }

  if (cookiesToAdd.length > 0) {
    try {
      await context.addCookies(cookiesToAdd);
    } catch {
      for (const cookie of cookiesToAdd) {
        await context.addCookies([cookie]).catch(error => {
          writeProtocolSafeDiagnostic(
            `[AutomationRpcServer] Failed to prime Playwright cookie ${cookie.name}: ${formatUnknownError(error)}`,
          );
        });
      }
    }
  }
}

function resolveManagedChromiumCookieDbPath(profilePath: string, managedRoot: string): string {
  const networkDir = resolveManagedExistingDirectoryChild(profilePath, managedRoot, 'Network');
  if (networkDir !== null) {
    tightenPrivateDirectoryPermissions(networkDir);
    const networkCookiePath = validateManagedPath(join(networkDir, 'Cookies'), managedRoot, {
      label: 'Network/Cookies',
      allowMissing: true,
      expected: 'file',
    });
    if (existsSync(networkCookiePath)) {
      tightenPrivateFilePermissions(networkCookiePath);
      return networkCookiePath;
    }
  }

  const cookiePath = validateManagedPath(join(profilePath, 'Cookies'), managedRoot, {
    label: 'Cookies',
    allowMissing: true,
    expected: 'file',
  });
  if (existsSync(cookiePath)) {
    tightenPrivateFilePermissions(cookiePath);
  }
  return cookiePath;
}

function cookieUrlForChromiumRow(row: ChromiumCookieRow): string {
  const host = row.hostKey.replace(/^\./, '');
  const scheme = row.isSecure ? 'https' : 'http';
  const path = row.path.startsWith('/') ? row.path : `/${row.path}`;
  return `${scheme}://${host}${path}`;
}

function isReasonableChromiumCookieDb(cookieDbPath: string): boolean {
  try {
    const metadata = statSync(cookieDbPath);
    if (!metadata.isFile()) {
      return false;
    }
    if (metadata.size > MAX_CHROMIUM_COOKIE_DB_BYTES) {
      writeProtocolSafeDiagnostic(
        `[AutomationRpcServer] Skipping Chromium cookie DB larger than ${MAX_CHROMIUM_COOKIE_DB_BYTES} bytes: ${cookieDbPath}`,
      );
      return false;
    }
    return true;
  } catch {
    return false;
  }
}

function isValidChromiumCookieName(name: string): boolean {
  if (name === '' || Buffer.byteLength(name, 'utf8') > MAX_CHROMIUM_COOKIE_NAME_BYTES) {
    return false;
  }
  return !Array.from(name).some(character => {
    const codePoint = character.codePointAt(0);
    return (
      codePoint === undefined || codePoint <= 0x1f || codePoint === 0x7f || ';='.includes(character)
    );
  });
}

function isValidChromiumCookieHost(hostKey: string): boolean {
  const host = hostKey.replace(/^\./, '');
  if (host === '') {
    return false;
  }

  try {
    const url = new URL(`https://${host}`);
    return url.hostname === host;
  } catch {
    return false;
  }
}

function isExpiredChromiumCookie(expiresUtc: bigint): boolean {
  return chromiumUtcToUnixSeconds(expiresUtc) <= Math.floor(Date.now() / 1000);
}

function chromiumUtcToUnixSeconds(value: bigint): number {
  const unixMicros = value - 11_644_473_600_000_000n;
  if (unixMicros <= 0n) {
    return 0;
  }
  return Number(unixMicros) / 1_000_000;
}

function ensureManagedDirectoryChild(
  parentDir: string,
  managedRoot: string,
  childName: string,
): string {
  const childPath = join(parentDir, childName);
  if (!existsSync(childPath)) {
    mkdirSync(childPath);
  }
  const validatedChildPath = validateManagedPath(childPath, managedRoot, {
    label: `${childName} directory`,
    expected: 'directory',
  });
  tightenPrivateDirectoryPermissions(validatedChildPath);
  return validatedChildPath;
}

function tightenPrivateDirectoryPermissions(path: string): void {
  if (process.platform === 'win32') {
    return;
  }
  chmodSync(path, 0o700);
}

function tightenPrivateFilePermissions(path: string): void {
  if (process.platform === 'win32') {
    return;
  }
  chmodSync(path, 0o600);
}

function resolveManagedExistingDirectoryChild(
  parentDir: string,
  managedRoot: string,
  childName: string,
): string | null {
  const childPath = join(parentDir, childName);
  if (!existsSync(childPath)) {
    return null;
  }

  return validateManagedPath(childPath, managedRoot, {
    label: `${childName} directory`,
    expected: 'directory',
  });
}

function validateManagedPath(
  candidatePath: string,
  managedRoot: string,
  options: {
    label: string;
    expected: 'directory' | 'file';
    allowMissing?: boolean;
  },
): string {
  const realManagedRoot = existsSync(managedRoot)
    ? realpathSync(managedRoot)
    : resolve(managedRoot);
  if (!existsSync(candidatePath)) {
    if (options.allowMissing) {
      const realParentDir = realpathSync(dirname(candidatePath));
      assertPathWithin(
        realManagedRoot,
        join(realParentDir, basename(candidatePath)),
        options.label,
      );
      return candidatePath;
    }
    throw new RpcError(JsonRpcErrorCode.InvalidParams, `${options.label} does not exist`);
  }

  const metadata = lstatSync(candidatePath);
  if (metadata.isSymbolicLink()) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${options.label} must not resolve through a symbolic link`,
    );
  }
  if (options.expected === 'directory' && !metadata.isDirectory()) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${options.label} path must be a directory inside the managed profile`,
    );
  }
  if (options.expected === 'file' && !metadata.isFile()) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${options.label} path must be a file inside the managed profile`,
    );
  }

  const realCandidatePath = realpathSync(candidatePath);
  assertPathWithin(realManagedRoot, realCandidatePath, options.label);
  return candidatePath;
}

function providerUrlFor(provider: ProviderType): string {
  const overrides = process.env[PROVIDER_URL_OVERRIDES_ENV];
  if (overrides !== undefined && overrides.trim() !== '') {
    try {
      const parsed = JSON.parse(overrides) as Partial<Record<ProviderType, unknown>>;
      const override = parsed[provider];
      if (typeof override === 'string' && override.trim() !== '') {
        const approved = validateProviderUrlOverride(provider, override);
        if (approved !== null) {
          return approved;
        }
      }
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      console.error(
        `[AutomationRpcServer] Ignoring invalid ${PROVIDER_URL_OVERRIDES_ENV}: ${reason}`,
      );
    }
  }
  return PROVIDER_URLS[provider];
}

/**
 * Resolve the start URL for a fresh chat, honoring `incognito`
 * (`ah ask --incognito` / `--temporary`). When `incognito` is true and the
 * provider exposes a temporary-chat URL (see {@link TEMPORARY_CHAT_URLS}), that
 * no-memory/no-history URL is used. When the provider has no temporary URL, the
 * flag is accepted but falls back to the normal start URL and a protocol-safe
 * diagnostic (stderr) is emitted — never an error. When `incognito` is false,
 * the normal start URL (respecting any env override) is returned.
 */
function providerStartUrlFor(provider: ProviderType, incognito: boolean): string {
  if (!incognito) {
    return providerUrlFor(provider);
  }
  const temporary = TEMPORARY_CHAT_URLS[provider];
  if (temporary !== undefined) {
    return temporary;
  }
  console.error(
    `[AutomationRpcServer] --incognito requested for provider '${provider}', which has no temporary-chat mode; falling back to the normal chat URL (memory/history are NOT isolated).`,
  );
  return providerUrlFor(provider);
}

function validateProviderUrlOverride(provider: ProviderType, override: string): string | null {
  try {
    const candidate = new URL(override);
    const canonical = new URL(PROVIDER_URLS[provider]);
    if (!['http:', 'https:'].includes(candidate.protocol)) {
      return null;
    }
    if (candidate.origin === canonical.origin) {
      return candidate.toString();
    }
    if (isLoopbackHostname(candidate.hostname)) {
      return candidate.toString();
    }
  } catch {
    return null;
  }

  console.error(
    `[AutomationRpcServer] Ignoring ${PROVIDER_URL_OVERRIDES_ENV} override for ${provider}: origin must match ${new URL(PROVIDER_URLS[provider]).origin} or use loopback`,
  );
  return null;
}

function validateAutomationNavigationUrl(candidateUrl: string): string {
  if (candidateUrl === 'about:blank') {
    return candidateUrl;
  }

  try {
    const parsed = new URL(candidateUrl);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.toString();
    }
  } catch {
    // handled below
  }

  throw new RpcError(
    JsonRpcErrorCode.InvalidParams,
    'navigation URL must use http:, https:, or be about:blank',
  );
}

function validateAutomationFetchUrl(candidateUrl: string): string {
  try {
    const parsed = new URL(candidateUrl);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.toString();
    }
  } catch {
    // handled below
  }

  throw new RpcError(JsonRpcErrorCode.InvalidParams, 'fetch URL must use http: or https:');
}

function isLoopbackHostname(hostname: string): boolean {
  return hostname === '127.0.0.1' || hostname === '::1' || hostname === '[::1]';
}

function isMissingFileError(error: unknown): error is NodeJS.ErrnoException {
  return error instanceof Error && 'code' in error && error.code === 'ENOENT';
}

function isSymlinkOpenError(error: unknown): error is NodeJS.ErrnoException {
  return error instanceof Error && 'code' in error && error.code === 'ELOOP';
}

function resolveAgentBrowserProfilesBaseDir(): string {
  const override = process.env[AGENT_BROWSER_PROFILES_DIR_ENV];
  if (override !== undefined && override.trim() !== '') {
    if (!isAbsolute(override)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `${AGENT_BROWSER_PROFILES_DIR_ENV} must be an absolute path`,
      );
    }
    return resolve(override);
  }

  if (process.platform === 'darwin') {
    return join(
      requiredAbsoluteEnv('HOME'),
      'Library',
      'Application Support',
      'agent-browser-profiles',
    );
  }

  if (process.platform === 'win32') {
    return join(requiredAbsoluteEnv('APPDATA'), 'agent-browser-profiles');
  }

  const xdgDataHome = process.env.XDG_DATA_HOME;
  if (xdgDataHome !== undefined && xdgDataHome.trim() !== '') {
    if (!isAbsolute(xdgDataHome)) {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'XDG_DATA_HOME must be an absolute path');
    }
    return join(resolve(xdgDataHome), 'agent-browser-profiles');
  }

  return join(requiredAbsoluteEnv('HOME'), '.local', 'share', 'agent-browser-profiles');
}

function requiredAbsoluteEnv(name: string): string {
  const value = process.env[name];
  if (value === undefined || value.trim() === '' || !isAbsolute(value)) {
    throw new RpcError(JsonRpcErrorCode.InvalidParams, `${name} must be set to an absolute path`);
  }
  return resolve(value);
}

function assertDirectProfileChild(baseDir: string, profilePath: string): string {
  const relativeProfile = relative(baseDir, profilePath);
  if (
    relativeProfile === '' ||
    relativeProfile.startsWith('..') ||
    isAbsolute(relativeProfile) ||
    /[\\/]/.test(relativeProfile)
  ) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `profilePath must resolve to one profile inside ${AGENT_BROWSER_PROFILES_DIR_ENV}`,
    );
  }
  return relativeProfile;
}

function assertPathWithin(baseDir: string, candidatePath: string, label: string): void {
  const relativePath = relative(baseDir, candidatePath);
  if ((relativePath !== '' && relativePath.startsWith('..')) || isAbsolute(relativePath)) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${label} must stay inside the managed profile directory`,
    );
  }
}

// ============================================================================
// RpcError Class
// ============================================================================

/**
 * Custom error class for RPC errors with code and optional data.
 */
export class RpcError extends Error {
  code: JsonRpcErrorCode | number;
  data?: unknown;

  constructor(code: JsonRpcErrorCode | number, message: string, data?: unknown) {
    super(message);
    this.name = 'RpcError';
    Object.defineProperty(this, 'message', {
      value: message,
      enumerable: true,
      configurable: true,
      writable: true,
    });
    this.code = code;
    this.data = data;

    // Maintain proper prototype chain
    Object.setPrototypeOf(this, RpcError.prototype);
  }
}

// ============================================================================
// Module Exports
// ============================================================================

/**
 * Create and start an AutomationRpcServer instance.
 *
 * This is the main entry point for automation mode.
 */
export async function startAutomationRpcServer(
  options: AutomationRpcServerOptions = {},
): Promise<AutomationRpcServer> {
  const server = new AutomationRpcServer(options);
  await server.start();
  return server;
}
