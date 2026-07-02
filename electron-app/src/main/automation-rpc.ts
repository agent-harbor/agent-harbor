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
import { randomUUID } from 'crypto';
import { existsSync, lstatSync, readFileSync, realpathSync } from 'fs';
import { isAbsolute, join, relative, resolve } from 'path';
import vm from 'node:vm';
import { chromium, type Browser, type Frame, type Page } from 'playwright';
import { type AutomationShell } from './browser-automation/automation-shell';
import {
  ChatServiceAdapter,
  ChatGptAdapter,
  ClaudeAdapter,
  GeminiAdapter,
  GrokAdapter,
  chatStreamEventToJson,
} from './browser-automation/adapters';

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

const AGENT_BROWSER_PROFILES_DIR_ENV = 'AGENT_BROWSER_PROFILES_DIR';
const PROFILE_NAME_PATTERN = /^[a-z0-9][a-z0-9-_]{0,62}$/;
const DEFAULT_BROWSER_VIEWPORT_WIDTH = 1280;
const DEFAULT_BROWSER_VIEWPORT_HEIGHT = 900;
const MAX_BROWSER_VIEWPORT_DIMENSION = 8192;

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
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    patch((globalThis as any).WebGLRenderingContext);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    patch((globalThis as any).WebGL2RenderingContext);
  } catch {
    /* ignore */
  }
  // Real Chrome exposes window.chrome.runtime; automation builds often lack it.
  try {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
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
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    (document as any).hasFocus = () => true;
  } catch {
    /* page may restrict redefinition */
  }
};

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
  };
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
}

interface BrowserAutomationInstance {
  id: string;
  profile: string;
  chromiumProfilePath: string;
  electronSession: Session;
  window: BrowserWindow;
  /** Playwright Page attached over CDP for script-level page operations. */
  page?: Page;
  startedAt: Date;
  timeout: number;
  timeoutHandle?: ReturnType<typeof setTimeout>;
  network: BrowserNetworkEntry[];
  networkStartedAt: number;
  pendingRequests: Map<string, { url: string; method: string; startedAt: number }>;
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

  constructor() {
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
      ['awaitLogin', this.handleAwaitLogin.bind(this)],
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

    // Handle stdin close (parent process died or pipe closed)
    this.readline.on('close', () => {
      if (!this.isShuttingDown) {
        console.error('[AutomationRpcServer] stdin closed, initiating shutdown');
        this.shutdown().catch((err: unknown) => {
          console.error('[AutomationRpcServer] Error during shutdown:', err);
        });
      }
    });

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
    process.stdout.write(JSON.stringify(notification) + '\n');
  }

  /**
   * Write a response to stdout.
   */
  private sendResponse(response: JsonRpcResponse): void {
    process.stdout.write(JSON.stringify(response) + '\n');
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
   * `<profile>/browsers/chromium`, matching the Agent Browser Profile storage
   * layout and Electron's `session.fromPath()` profile model.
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
   * login page, using the *same* `browsers/chromium` profile the automation
   * later drives. The user completes the login in that window; this polls
   * `verifyLogin` until authenticated (or the timeout) and returns — the login
   * cookies are already in the profile, so no cross-browser cookie transfer is
   * needed. This is the spec's "surface the viewport, user logs in, resume"
   * flow done with the real Electron browser.
   *
   * @param params - `{ provider, profilePath, options?: { timeout?, width?, height? } }`
   * @returns `{ status, username? }` once authenticated (or on timeout)
   */
  private async handleAwaitLogin(params: unknown): Promise<{
    status: string;
    username?: string;
  }> {
    const req = params as {
      provider: ProviderType;
      profilePath: string;
      options?: { timeout?: number; width?: number; height?: number };
    };
    if (!req || typeof req.provider !== 'string' || typeof req.profilePath !== 'string') {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'awaitLogin requires { provider, profilePath }',
      );
    }
    if (!(req.provider in PROVIDER_URLS)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `Invalid provider: ${req.provider}. Valid providers: ${Object.keys(PROVIDER_URLS).join(', ')}`,
      );
    }
    // `timeout: 0` means "no expiry" — the login window lives until the user
    // completes login or the session is torn down (the caller closes the RPC /
    // kills the process). This makes the GUI session's lifetime bound to the
    // requesting session rather than an arbitrary clock. Any positive value is a
    // hard cap in seconds. A generous 1h cap is used for window/attach operations
    // that still need *some* bound even in the unbounded-login case.
    const noExpiry = req.options?.timeout === 0;
    const timeoutMs = noExpiry ? 3_600_000 : (req.options?.timeout ?? 600) * 1000;
    const adapter = this.createAdapter(req.provider);
    const startUrl = PROVIDER_URLS[req.provider];

    // Visible window (not offscreen) so the compositor/remote-display shows it.
    const instance = await this.openBrowserAutomationInstance(req.profilePath, {
      headless: false,
      startUrl,
      timeout: timeoutMs,
      width: req.options?.width,
      height: req.options?.height,
    });

    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      // Present as an ordinary browser BEFORE the login page's anti-automation
      // checks run (Google's OAuth "secure browsers" check especially), then reload
      // so the initial navigation is re-fetched with the stealth script in place.
      await page.addInitScript(STEALTH_INIT_SCRIPT);
      await page
        .reload({ waitUntil: 'domcontentloaded', timeout: timeoutMs })
        .catch(() => undefined);
      await page
        .waitForLoadState('domcontentloaded', { timeout: timeoutMs })
        .catch(() => undefined);

      // Google consent interstitial (Gemini) — accept so the user reaches login.
      if (page.url().includes('consent.google.com')) {
        for (const sel of [
          'button[aria-label="Accept all"]',
          'button:has-text("Accept all")',
          'button:has-text("I agree")',
        ]) {
          const btn = await page.$(sel).catch(() => null);
          if (btn) {
            await btn.click().catch(() => undefined);
            await page
              .waitForNavigation({ waitUntil: 'domcontentloaded', timeout: 15000 })
              .catch(() => undefined);
            break;
          }
        }
      }

      const frame = page.mainFrame();
      // With no-expiry, poll until authenticated (or the window/process is torn
      // down); otherwise bound the poll by the deadline.
      const deadline = noExpiry ? Number.POSITIVE_INFINITY : Date.now() + timeoutMs;
      let last = 'unknown';
      // Poll verifyLogin until authenticated or timeout. The window stays visible
      // the whole time so the user can complete any login/2FA steps.
      while (Date.now() < deadline) {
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
          const username = 'username' in status ? status.username : undefined;
          return { status: 'authenticated', username };
        }
        await new Promise(r => setTimeout(r, 3000));
      }
      return { status: 'timeout' };
    } finally {
      // Tear down the login window; cookies persist in the profile on disk.
      try {
        if (!instance.window.isDestroyed()) instance.window.close();
      } catch {
        /* ignore */
      }
      this.browserInstances.delete(instance.id);
    }
  }

  private async openBrowserAutomationInstance(
    profile: string,
    options?: {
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
    const chromiumProfilePath = join(profileRoot, 'browsers', 'chromium');
    const profileSession = electronSession.fromPath(chromiumProfilePath);
    const headless = options?.headless !== false;
    const width = normalizeBrowserViewportDimension(options?.width, DEFAULT_BROWSER_VIEWPORT_WIDTH);
    const height = normalizeBrowserViewportDimension(
      options?.height,
      DEFAULT_BROWSER_VIEWPORT_HEIGHT,
    );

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
    window.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));

    const instance: BrowserAutomationInstance = {
      id: instanceId,
      profile: profileRoot,
      chromiumProfilePath,
      electronSession: profileSession,
      window,
      startedAt: new Date(),
      timeout,
      network: [],
      networkStartedAt: Date.now(),
      pendingRequests: new Map(),
    };

    this.browserInstances.set(instanceId, instance);
    this.attachBrowserInstanceObservers(instance);

    try {
      await this.loadBrowserWindowUrl(
        instance,
        options?.startUrl ?? 'about:blank',
        timeout,
        'sessionOpen navigation timed out',
      );
      instance.timeoutHandle = setTimeout(() => {
        this.closeBrowserInstanceById(instanceId).catch((error: unknown) => {
          console.error(`[AutomationRpcServer] Error closing timed-out browser instance:`, error);
        });
      }, timeout);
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
      const browser = this.createBrowserGlobal(
        instance,
        request.profile,
        recordArtifact,
        request.options?.includeBody === true,
        pushEvent,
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
          setTimeout(() => reject(browserError('TIMEOUT', 'browser script timed out')), timeoutMs);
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
    if (options.includeBody !== undefined && typeof options.includeBody !== 'boolean') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.includeBody must be a boolean');
    }
    if (options.memoryCapBytes !== undefined && typeof options.memoryCapBytes !== 'number') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.memoryCapBytes must be a number');
    }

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
        return;
      }
      // Console messages are copied during a run by installBrowserPageEventBridge;
      // this listener keeps the webContents alive for host-level diagnostics.
      console.debug(`[ah browser console:${normalized}] ${message}`);
    });

    instance.electronSession.setPermissionRequestHandler((_webContents, permission, callback) => {
      console.debug(`[ah browser permissionrequest] ${permission}`);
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
    pushEvent: (event: Omit<BrowserRunEvent, 'ts_ms'>) => void,
  ): Record<string, unknown> {
    const webContents = instance.window.webContents;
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

    webContents.on('console-message', (_event, level, message) => {
      if (message.startsWith('__AH_BROWSER_PAGEERROR__:')) {
        pushEvent({ type: 'pageerror', text: message.slice('__AH_BROWSER_PAGEERROR__:'.length) });
        return;
      }
      pushEvent({ type: 'console', level: String(level), text: message });
    });

    instance.electronSession.setPermissionRequestHandler((_webContents, permission, callback) => {
      pushEvent({ type: 'permissionrequest', text: permission });
      callback(false);
    });

    return Object.freeze({
      goto: async (url: string, opts?: { waitUntil?: string; timeout?: number }) => {
        try {
          await this.loadBrowserWindowUrl(
            instance,
            url,
            opts?.timeout ?? 60000,
            'navigation timed out',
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
        opts?: { fullPage?: boolean; selector?: string; type?: string; quality?: number },
      ) => {
        if (!opts?.selector && webContents.isOffscreen()) {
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
      fetch: async (url: string, init?: RequestInit) => {
        const payload = JSON.stringify({ url, init: init ?? {}, includeBody });
        return runInPage<unknown>(
          `fetch(${payload}.url, ${payload}.init).then(async response => {
            const headers = {};
            response.headers.forEach((value, key) => { headers[key] = value; });
            return { status: response.status, headers, body: await response.text() };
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
        const deadline = Date.now() + (opts?.timeout ?? 60000);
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
        const deadline = Date.now() + (opts?.timeout ?? 60000);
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
      let timeout: ReturnType<typeof setTimeout>;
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
      timeout = setTimeout(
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
  ): Promise<void> {
    let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        instance.window.loadURL(url),
        new Promise<never>((_, reject) => {
          timeoutHandle = setTimeout(
            () => {
              if (!instance.window.isDestroyed()) {
                instance.window.webContents.stop();
              }
              reject(browserError('TIMEOUT', timeoutMessage));
            },
            Math.max(1, timeoutMs),
          );
        }),
      ]);
    } finally {
      if (timeoutHandle) {
        clearTimeout(timeoutHandle);
      }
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

  private async resolveDevToolsEndpoint(): Promise<string> {
    const activePortPath = join(app.getPath('userData'), 'DevToolsActivePort');
    const deadline = Date.now() + 10000;

    while (Date.now() < deadline) {
      if (existsSync(activePortPath)) {
        const [port] = readFileSync(activePortPath, 'utf8').trim().split(/\r?\n/);
        if (/^\d+$/.test(port)) {
          return `http://127.0.0.1:${port}`;
        }
        throw new RpcError(
          JsonRpcErrorCode.SessionError,
          `Invalid DevToolsActivePort file at ${activePortPath}`,
        );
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

      // Determine start URL
      const startUrl = PROVIDER_URLS[request.provider];

      const instance = await this.openBrowserAutomationInstance(profilePath, {
        startUrl,
        timeout: timeoutMs,
        width: request.options?.width,
        height: request.options?.height,
      });
      session.browserInstanceId = instance.id;
      session.window = instance.window;

      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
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
      await page.addInitScript(STEALTH_INIT_SCRIPT);
      // The initial navigation already happened (with webdriver=true → 403s), so
      // reload once to re-fetch the app with the stealth script in place.
      await page
        .reload({ waitUntil: 'domcontentloaded', timeout: timeoutMs })
        .catch(() => undefined);
      await page
        .evaluate(() => {
          document.dispatchEvent(new Event('visibilitychange'));
          window.dispatchEvent(new Event('focus'));
        })
        .catch(() => undefined);

      await page
        .waitForLoadState('domcontentloaded', { timeout: timeoutMs })
        .catch(() => undefined);

      // Handle Google consent page (shown for Gemini/Google services when no
      // CONSENT cookie is set in the profile).
      if (page.url().includes('consent.google.com')) {
        const consentButtons = [
          'button[aria-label="Accept all"]',
          'button:has-text("Accept all")',
          'button:has-text("I agree")',
          'button:has-text("Agree")',
          'form[action*="consent"] button',
        ];
        for (const selector of consentButtons) {
          try {
            const btn = await page.$(selector);
            if (btn) {
              await btn.click();
              await page.waitForNavigation({ waitUntil: 'domcontentloaded', timeout: timeoutMs });
              break;
            }
          } catch {
            // Try next selector.
          }
        }
      }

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
    switch (provider) {
      case 'chatgpt':
        return new ChatGptAdapter();
      case 'claude':
        return new ClaudeAdapter();
      case 'gemini':
        return new GeminiAdapter();
      case 'grok':
        return new GrokAdapter();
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

    if (!instance.window.isDestroyed()) {
      instance.window.close();
    }

    this.browserInstances.delete(instanceId);
    this.sendNotification('browserInstanceClosed', { instanceId });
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

    // Notify about shutdown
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
  return `(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el) throw new Error("selector not found: ${selector.replaceAll('"', '\\"')}");
    return el.outerHTML;
  })()`;
}

function accessibilitySnapshotScript(selector?: string): string {
  return `(() => {
    const root = ${selector ? `document.querySelector(${JSON.stringify(selector)})` : 'document.body || document.documentElement'};
    if (!root) throw new Error("selector not found: ${selector ?? 'document'}");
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
  return provider in PROVIDER_URLS;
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
  if (!PROFILE_NAME_PATTERN.test(profileName)) {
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
export async function startAutomationRpcServer(): Promise<AutomationRpcServer> {
  const server = new AutomationRpcServer();
  await server.start();
  return server;
}
