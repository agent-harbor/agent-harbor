/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * JSON-RPC 2.0 server for Electron automation mode.
 *
 * This module implements an RPC server that allows external processes (such as `ah browser`)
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
  type BrowserWindowConstructorOptions,
  screen as electronScreen,
  session as electronSession,
  type NativeImage,
  type Rectangle,
  type Session,
  type WebContents,
} from 'electron';
import { createInterface, Interface } from 'readline';
import { createDecipheriv, createHmac, randomUUID } from 'crypto';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
// `node:sqlite` is loaded lazily at call time (see loadDatabaseSyncCtor). It is a
// Node.js 22.5+ / 24 stable builtin and did NOT exist in the Node.js runtime
// bundled with Electron 33.x (Node 20), which the app pinned until it moved to
// Electron 41 (Node 24) for PKG-AREQ5. Any Node.js without it (an older
// runtime running the tests, say) still must not fail here: a top-level static
// import would force ESM resolution at module init and crash EVERY launch with
// `ERR_UNKNOWN_BUILTIN_MODULE: node:sqlite` — even though only the Linux
// Chromium-cookie priming path (best-effort, wrapped in try/catch) uses it.
// Keeping the reference behind a runtime lookup means the main GUI, the tests,
// and non-Linux automation flows load on such a runtime, and the Linux cookie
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
import { chromium, type Browser, type BrowserContext, type Frame, type Page } from 'playwright';
import { type AutomationShell } from './browser-automation/automation-shell';
import { chooseManagedSessionStore } from './browser-automation/managed-session-store';
import {
  RemoteViewServer,
  remoteViewPorts,
  type RemoteViewEvent,
} from './browser-automation/remote-view';
import {
  SANDBOX_AH_METHODS,
  SANDBOX_BROWSER_METHODS,
  startSandboxedScript,
  type ScriptSandboxHandle,
} from './browser-automation/script-sandbox';
import { AutomationStdioLink, armShutdownDeadline } from './automation-stdio';
import {
  describeModelWithNotices,
  recordCapabilityObservation,
} from './browser-automation/capability-cache';
import type { CapabilityNotice } from './browser-automation/adapters/types';
import {
  launchRealChromiumContext,
  PAGE_VISIBILITY_SPOOF_SCRIPT,
  STEALTH_INIT_SCRIPT,
} from './real-chromium';
import { SetupBrowserFailure, SetupBrowserSessions } from './setup-browser';
import {
  AttachRequestError,
  AttachedSessionTable,
  LiveTurnDiffer,
  conversationIdOf,
  historyItems,
  validateAttachSessionRequest,
  validateDetachSessionRequest,
  type ObservedTurn,
} from './browser-automation/session-attach';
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
  type LoginStatus,
} from './browser-automation/adapters';
import {
  AccountIdUnavailableError,
  BackfillListingError,
  BackfillNotAuthenticatedError,
  type BackfillContext,
  MAX_REQUEST_SPACING_MS,
  fetchConversationReads,
  listEnvelopePage,
  SyncSession,
  type EnvelopePage,
  type FetchItem,
  type FetchResult,
} from './browser-automation/chat-history/backfill';
import {
  describeSiteModeRefusal,
  isUnrestrictedSitePolicy,
  loadProfileSitePolicy,
  parseSitePolicy,
  parsePersonSignInOption,
  personSignInSitePolicy,
  maxScriptTimeoutMs,
  requestSitePolicy,
  profileRootOfManagedChromiumDir,
  siteModeRefusal,
  SitePolicyError,
  sitePoliciesEqual,
  SITE_MODES_KEY,
  loadProfileSiteModes,
  siteModesAdmitLocalHost,
  agentSitePolicy,
  parseSitePackOption,
  sitePackPolicy,
  type SiteModeRefusal,
  type SitePackScope,
  type SitePolicy,
} from './browser-automation/site-modes';
import {
  pageFetchScript,
  validatePageFetchInit,
  type PageFetchRequest,
} from './browser-automation/page-fetch';
import {
  DAEMON_PORTS_ENV,
  namesDaemonPort,
  parseDaemonPorts,
  refusesDaemonPort,
} from './browser-automation/daemon-ports';
import {
  EgressProxy,
  daemonHostedSessionNetwork,
  hostInterfaceAddresses,
  systemResolver,
  type EgressPolicy,
  type EgressRefusal,
  type SessionNetwork,
} from './browser-automation/egress-proxy';
import {
  AGENT_WEBRTC_IP_HANDLING_POLICY,
  TunnelTickets,
  sessionTunnelRefusal,
} from './browser-automation/side-channels';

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
  /**
   * The profile's browser could not be launched, attached to, or could not
   * load the provider's page within the request's timeout. `data` is
   * `{ stage: 'launch' | 'attach' | 'page-load', timeoutMs }`
   * (specs/Encrypted-Chat-History-Database.md §6.5 "Reasons").
   */
  BrowserUnavailable = -32006,
  /**
   * A chat-history sync session could not establish a valid provider
   * account id. `data` is `{ check, provider }`, `check` naming the failed
   * check (`AccountIdCheck` in chat-history/backfill.ts;
   * specs/Chat-History-Sync-State.md §4.1.1, §4.1.2). Equal to
   * `ACCOUNT_ID_UNAVAILABLE_CODE`, which the error carries.
   */
  AccountIdUnavailable = -32007,
  /**
   * The profile's per-site modes (BRW-AREQ3) refuse what the request would
   * do: open a site an agent may not load (`data.refusal` names the request
   * and the rule), or drive the profile through an engine that cannot
   * enforce the modes (`data.reason: 'engine-cannot-enforce'`). `data.code`
   * is always `SITE_MODE_REFUSED`, the code `ah browser` scripts see.
   */
  SiteModeRefused = -32008,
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
export type ProviderType = 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'copilot' | 'cursor';

/** Provider URL mappings. */
export const PROVIDER_URLS: Record<ProviderType, string> = {
  chatgpt: 'https://chatgpt.com',
  claude: 'https://claude.ai',
  gemini: 'https://gemini.google.com',
  grok: 'https://x.com/i/grok',
  copilot: 'https://copilot.microsoft.com',
  cursor: 'https://cursor.com',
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
  // Observed 2026-12-02: `/new?incognito` opens an incognito chat ("You're
  // incognito … Incognito sessions stay out of your history and search").
  claude: 'https://claude.ai/new?incognito',
};

const AGENT_BROWSER_PROFILES_DIR_ENV = 'AGENT_BROWSER_PROFILES_DIR';
const PROVIDER_URL_OVERRIDES_ENV = 'AH_AUTOMATION_PROVIDER_URL_OVERRIDES';
// Owned by `PROFILE_NAME_PATTERN` in crates/agent-browser-profiles/src/lib.rs
// (the grammar `ah browser-profiles create` accepts, email names included); a
// test there keeps this copy identical.
const PROFILE_NAME_PATTERN = /^[a-z0-9][a-z0-9-_@.]{0,62}$/;
const DEFAULT_BROWSER_VIEWPORT_WIDTH = 1280;
const DEFAULT_BROWSER_VIEWPORT_HEIGHT = 900;
const MAX_BROWSER_VIEWPORT_DIMENSION = 8192;
const MAX_AUTOMATION_SESSION_TIMEOUT_MS = 300_000;
// Browser operations use the caller's exact script deadline. Give their typed
// timeout errors a short window to settle before the temporary window closes
// or the generic script watchdog fires. The RPC client has a larger transport
// grace around this worker call.
const SCRIPT_COMPLETION_GRACE_MS = 250;
// How long a site pack's run may take, past its script, to end what the run
// left running (`endSitePackRun`) before its windows are destroyed instead.
// The script watchdog fires at the timeout plus SCRIPT_COMPLETION_GRACE_MS,
// and the CLI waits 2 s past the timeout (`ELECTRON_WORKER_TIMEOUT_GRACE` in
// `crates/ah-cli/src/browser.rs`), so the teardown ends inside the run's
// timeout as the CLI sees it.
const SITE_PACK_TEARDOWN_BUDGET_MS = 1_500;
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

/**
 * Prepare an `ah ask` / login page: the stealth init script plus the Page
 * Visibility override (these windows are offscreen or hidden), then reload and
 * accept Google's consent interstitial. Never used for a forwarding-setup
 * window, which must be able to prove it is visible (`setup-browser.ts`).
 */
async function preparePageForProviderChecks(page: Page, timeoutMs: number): Promise<void> {
  await page.addInitScript(STEALTH_INIT_SCRIPT);
  await page.addInitScript(PAGE_VISIBILITY_SPOOF_SCRIPT);
  await page.reload({ waitUntil: 'domcontentloaded', timeout: timeoutMs }).catch(() => undefined);
  await page.waitForLoadState('domcontentloaded', { timeout: timeoutMs }).catch(() => undefined);
  await acceptGoogleConsentIfPresent(page, timeoutMs);
}

/**
 * Request parameters for starting a new automation session.
 */
/** How often an attached conversation's page is polled for changes. */
const ATTACH_OBSERVE_INTERVAL_MS = 1500;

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
/**
 * Wrap a page-side expression so `executeJavaScript` returns its settled
 * value. The wrapper is a native async function, whose `await` resolves any
 * thenable: on Zone.js pages (Angular) `window.Promise` is replaced by
 * `ZoneAwarePromise`, which Electron does not recognise as a promise and
 * would serialise as `{ __zone_symbol__state, __zone_symbol__value }`.
 */
export function awaitInPageRealm(expression: string): string {
  return `(async () => await (${expression}\n))()`;
}

/** Show and focus a window, stealing focus from other apps where supported. */
function bringWindowToFront(window: BrowserWindow): void {
  try {
    if (typeof window.show === 'function') window.show();
    if (typeof window.focus === 'function') window.focus();
    if (typeof app.focus === 'function') app.focus({ steal: true });
  } catch (error) {
    console.error('[AutomationRpcServer] Could not bring the window to the front:', error);
  }
}

/** `browser.screenshot(name)`'s file name: a bare name gets `.png`. */
export function screenshotArtifactName(name: string, keepName: boolean): string {
  if (keepName || /\.[A-Za-z0-9]{1,5}$/.test(name)) return name;
  return `${name}.png`;
}

/** Per-call cap on the bytes `browser.setInputFiles` reads and sends to the page. */
export const MAX_INPUT_FILES_BYTES = 50 * 1024 * 1024;

interface InputFilePayload {
  name: string;
  mimeType: string;
  base64: string;
}

const INPUT_FILE_MIME_TYPES: Record<string, string> = {
  '.pdf': 'application/pdf',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.txt': 'text/plain',
  '.csv': 'text/csv',
  '.json': 'application/json',
  '.zip': 'application/zip',
  '.doc': 'application/msword',
  '.docx': 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  '.xls': 'application/vnd.ms-excel',
  '.xlsx': 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
};

/**
 * Read the files `browser.setInputFiles` attaches. Paths must be absolute
 * (the automation host's working directory is not the caller's) and name
 * regular files; together they stay under {@link MAX_INPUT_FILES_BYTES}.
 */
export async function readInputFiles(paths: string[]): Promise<InputFilePayload[]> {
  const { readFile, stat: statFile } = await import('fs/promises');
  const { basename, extname, isAbsolute } = await import('path');
  const files: InputFilePayload[] = [];
  let total = 0;
  for (const path of paths) {
    if (typeof path !== 'string' || !isAbsolute(path)) {
      throw browserError('EVAL_ERROR', `setInputFiles needs absolute file paths: ${String(path)}`);
    }
    const info = await statFile(path).catch(() => null);
    if (!info?.isFile()) {
      throw browserError('EVAL_ERROR', `setInputFiles: not a readable file: ${path}`);
    }
    total += info.size;
    if (total > MAX_INPUT_FILES_BYTES) {
      throw browserError(
        'EVAL_ERROR',
        `setInputFiles: files exceed the ${MAX_INPUT_FILES_BYTES}-byte cap per call`,
      );
    }
    files.push({
      name: basename(path),
      mimeType: INPUT_FILE_MIME_TYPES[extname(path).toLowerCase()] ?? 'application/octet-stream',
      base64: (await readFile(path)).toString('base64'),
    });
  }
  return files;
}

/**
 * Page script for `browser.setInputFiles`: replace the input's files through
 * a `DataTransfer` and fire `input` and `change`, as a person's file choice
 * does. Evaluates to false when no `<input type=file>` matches.
 */
export function setInputFilesScript(selector: string, files: InputFilePayload[]): string {
  return `(() => {
    const input = document.querySelector(${JSON.stringify(selector)});
    if (!input || input.tagName !== "INPUT" || input.type !== "file") return false;
    const transfer = new DataTransfer();
    for (const file of ${JSON.stringify(files)}) {
      const bytes = Uint8Array.from(atob(file.base64), c => c.charCodeAt(0));
      transfer.items.add(new File([bytes], file.name, { type: file.mimeType }));
    }
    input.files = transfer.files;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
    return true;
  })()`;
}

/**
 * Page script for `browser.selectOption`: select the options whose value (or,
 * failing that, visible label) is wanted, then fire `input` and `change`.
 * Evaluates to `{ selected, missing }` (the selected option values, and the
 * wanted entries no option matched), or null when no `<select>` matches.
 */
export function selectOptionScript(selector: string, wanted: string[]): string {
  return `(() => {
    const select = document.querySelector(${JSON.stringify(selector)});
    if (!select || select.tagName !== "SELECT") return null;
    const wanted = ${JSON.stringify(wanted)};
    const options = Array.from(select.options);
    const matches = wanted
      .map(w => options.find(o => o.value === w) ?? options.find(o => o.label.trim() === w))
      .filter(Boolean);
    const missing = wanted.filter(w => !options.some(o => o.value === w || o.label.trim() === w));
    if (missing.length > 0) return { selected: [], missing };
    if (!select.multiple && matches.length > 1) matches.length = 1;
    for (const option of options) option.selected = matches.includes(option);
    select.dispatchEvent(new Event("input", { bubbles: true }));
    select.dispatchEvent(new Event("change", { bubbles: true }));
    return { selected: options.filter(o => o.selected).map(o => o.value), missing };
  })()`;
}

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
    /**
     * The profile's normalized per-site modes (BRW-AREQ3), as `ah browser`
     * sends them: `{ default, sites: [{ site, mode }] }`. Absent: no site is
     * restricted. See `browser-automation/site-modes.ts`.
     */
    siteModes?: unknown;
    /**
     * Keep the window (and its page) open until the host shuts down instead
     * of closing it `timeout` after it opened. `ah browser instance new`
     * sets it: a durable instance serves many commands on one page, and the
     * person may take minutes to sign in (Browser-Command.md § Instance
     * Lifecycle). The result then confirms it with `keep_open: true`, so an
     * `ah` talking to an older host that would close the page can tell.
     */
    keepOpen?: boolean;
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
    /**
     * Host-to-CLI requests the calling `ah` answers during this run
     * (`requestHumanAttention`). A script's `ah.requestHumanAttention`
     * fails at once with HANDOFF_UNAVAILABLE when the CLI did not list it.
     */
    hostRequests?: string[];
    /**
     * `refused`: `browser.setInputFiles` fails with FILE_INPUT_REFUSED. The
     * daemon's browser host for an agent session runs outside the session's
     * sandbox, so a path its script named would be read with the daemon's
     * rights (`specs/Browser-Automation/Browser-Command.md` § "From inside a
     * sandbox"). Absent: `allowed`.
     */
    fileInputs?: 'allowed' | 'refused';
    /**
     * `ah browser real-sites sign-in` only
     * (`specs/Browser-Automation/Browser-Command.md` § The real-site suite,
     * Consoles): while this run's `ah.requestHumanAttention` waits on the
     * person, requests the instance's own windows send to `site` (an
     * explicit `read-only` rule of the profile's site modes) follow `agent`,
     * so the sign-in form the person submits through the remote view may
     * post. Before and after the handoff, for every other request of the
     * run, for requests no window of the instance owns and for every other
     * instance, the profile's configured modes apply unchanged. Nothing is
     * written to the profile: the widening lives in this run's memory only
     * ({@link personSignInSitePolicy}).
     *
     * Only the sign-in's own `ah` process sends it, over the stdio link to
     * the Electron host it launched itself; `ah browser run-script` has no
     * flag for it, a script cannot set run options, and the durable
     * instance host refuses an eval that carries it.
     */
    personSignIn?: { site: string };
    /**
     * A site pack's run (`ah browser run-script --pack`, specs/Extensions.md
     * § "Site packs", SITE-AREQ3): every request, navigation and
     * `goto`/`fetch` of the run is confined to the pack's declared domains,
     * on top of the profile's modes ({@link sitePackPolicy}); `cookies()`
     * and `network()` answer only for those domains; and a page left on
     * another site by an earlier command is sent to `about:blank` before
     * the script runs.
     */
    sitePack?: SitePackScope;
    /**
     * With `sitePack` only: a script of the real-site suite's own (`ah
     * browser run-script --pack-after`) that judges the page the pack's
     * script leaves. It runs once the pack's script has ended, however it
     * ended, unless the run timed out: in a sandbox of its own, with the same
     * confinement, before the run's end sends the page to `about:blank`
     * ({@link AutomationRpcServer.endSitePackRun}). Its result or error is the
     * run's `site_pack_after` event; it never changes the run's own result.
     */
    sitePackAfter?: string;
  };
}

interface BrowserRunArtifact {
  name: string;
  path: string;
  mime: string;
  bytes: number;
  body_base64: string;
}

/**
 * The largest captcha image `ah.solveCaptcha` sends to the solver, as base64
 * (about 768 KiB of image).
 */
const CAPTCHA_IMAGE_MAX_BASE64_CHARS = 1024 * 1024;

/**
 * The shortest `site_key` `ah.solveCaptcha` accepts. Real widget keys are 20
 * to 40 characters; a short one would be found in a frame URL by chance.
 */
const CAPTCHA_SITE_KEY_MIN_CHARS = 8;

/**
 * The isolated world `ah.solveCaptcha` reads the page in, so neither page
 * script nor the run's own `browser.evaluate` (the main world) can replace
 * the DOM methods the probes call
 * (https://www.electronjs.org/docs/latest/api/web-contents#contentsexecutejavascriptinisolatedworldworldid-scripts-usergesture).
 * The DOM itself is shared, so the probes bind what goes to the solver to
 * what the page holds, not to who put it there.
 */
const CAPTCHA_PROBE_WORLD_ID = 1999;

/** The host of `url`, or `''` when it has none (`about:blank`). */
export function captchaPageSite(url: string): string {
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return '';
  }
}

/**
 * Whether `siteKey` is on the page: the URL of the page or of one of its
 * frames carries it (the widget frames of the common captcha services name
 * their key in their URL), or an attribute of an element of the top-level
 * document has it as its whole value (a `data-site-key` attribute and the like).
 */
export async function captchaSiteKeyOnPage(
  webContents: WebContents,
  siteKey: string,
): Promise<boolean> {
  const frames = webContents.mainFrame?.framesInSubtree ?? [];
  for (const url of [webContents.getURL(), ...frames.map(frame => frame.url)]) {
    let decoded = url;
    try {
      decoded = decodeURIComponent(url);
    } catch {
      // A malformed escape: the raw URL is checked.
    }
    if (url.includes(siteKey) || decoded.includes(siteKey)) return true;
  }
  try {
    const found = await webContents.executeJavaScriptInIsolatedWorld(CAPTCHA_PROBE_WORLD_ID, [
      {
        code: `((key) => {
          let seen = 0;
          for (const element of document.querySelectorAll('*')) {
            if (++seen > 50000) return false;
            for (const attribute of element.attributes) {
              if (attribute.value === key) return true;
            }
          }
          return false;
        })(${JSON.stringify(siteKey)})`,
      },
    ]);
    return found === true;
  } catch {
    return false;
  }
}

/**
 * The image of the `<img>` or `<canvas>` element `selector` names in the
 * top-level document, as PNG base64, read by this host (never taken from
 * the script). A cross-origin image the page may not read, a missing or
 * unloaded element, or an image above {@link CAPTCHA_IMAGE_MAX_BASE64_CHARS}
 * is an `error`.
 */
export async function captchaImageFromPage(
  webContents: WebContents,
  selector: string,
): Promise<{ data: string } | { error: string }> {
  let read: unknown;
  try {
    read = await webContents.executeJavaScriptInIsolatedWorld(CAPTCHA_PROBE_WORLD_ID, [
      {
        code: `((selector) => {
          let element;
          try { element = document.querySelector(selector); } catch { return { error: 'the selector is not valid' }; }
          if (element === null) return { error: 'no element matches the selector' };
          let canvas;
          if (element instanceof HTMLCanvasElement) {
            canvas = element;
          } else if (element instanceof HTMLImageElement) {
            if (!element.complete || element.naturalWidth === 0) return { error: 'the image has not loaded' };
            canvas = document.createElement('canvas');
            canvas.width = element.naturalWidth;
            canvas.height = element.naturalHeight;
            canvas.getContext('2d').drawImage(element, 0, 0);
          } else {
            return { error: 'the element is not an img or a canvas' };
          }
          try {
            return { data: canvas.toDataURL('image/png').split(',')[1] ?? '' };
          } catch {
            return { error: 'the page may not read the image (cross-origin)' };
          }
        })(${JSON.stringify(selector)})`,
      },
    ]);
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
  if (typeof read !== 'object' || read === null) return { error: 'the page gave no image' };
  const result = read as { data?: unknown; error?: unknown };
  if (typeof result.error === 'string') return { error: result.error };
  if (typeof result.data !== 'string' || result.data === '') {
    return { error: 'the page gave no image' };
  }
  if (result.data.length > CAPTCHA_IMAGE_MAX_BASE64_CHARS) {
    return { error: 'the image is too large' };
  }
  return { data: result.data };
}

interface BrowserRunEvent {
  type: string;
  ts_ms: number;
  level?: string;
  text?: string;
  url?: string;
  /** `site_mode_refused` of a site pack's run: `outside-pack-domains`. */
  reason?: string;
  /** `site_mode_refused` of a site pack's run: the pack. */
  pack?: string;
  /** `site_pack_after`: what `options.sitePackAfter` returned. */
  result?: unknown;
  /** `site_pack_after`: why `options.sitePackAfter` failed. */
  error?: unknown;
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
    /** For `SITE_MODE_REFUSED`: the refused request and the mode that refused it. */
    refusal?: SiteModeRefusal;
  };
}

type BrowserErrorCode =
  | 'TIMEOUT'
  | 'NAVIGATION_FAILED'
  | 'SELECTOR_NOT_FOUND'
  | 'EVAL_ERROR'
  | 'PROFILE_NOT_READY'
  | 'PROFILE_BUSY'
  | 'SITE_MODE_REFUSED'
  | 'HANDOFF_DECLINED'
  | 'HANDOFF_TIMEOUT'
  | 'HANDOFF_CANCELLED'
  | 'HANDOFF_UNAVAILABLE'
  | 'INVALID_ARGUMENT'
  | 'FILE_INPUT_REFUSED'
  | 'NETWORK_REFUSED'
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
  /**
   * Capabilities the request asked for that the account did not offer, and
   * what was used instead (e.g. ChatGPT "Pro" → "Extra High"). Absent when
   * everything requested was used. The same notices are recorded in the
   * profile's `capabilities.json` (capability-cache.ts).
   */
  notices?: CapabilityNotice[];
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

/** The handoffs a script run has open, closed when the run ends. */
interface RunHandoffs {
  views: Set<RemoteViewServer>;
  requestIds: Set<string>;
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
  /** The profile's per-site modes (BRW-AREQ3); `undefined` restricts nothing. */
  sitePolicy?: SitePolicy;
  /**
   * Set only while a sign-in run's handoff waits on the person
   * (`options.personSignIn` of `sessionEvalScript`): the policy for the
   * requests this instance's own windows send in that time. Cleared when
   * the handoff settles and again when the run ends.
   */
  personSignInPolicy?: SitePolicy;
  /**
   * Set only while a site pack's script runs (`options.sitePack` of
   * `sessionEvalScript`): the profile's modes confined to the pack's
   * declared domains ({@link sitePackPolicy}). It decides every request of
   * the instance and every check of its calls in that time, and is cleared
   * when the run ends, however it ends.
   */
  sitePackPolicy?: SitePolicy;
  /**
   * Set only while a site pack's script runs: the origins inside the pack's
   * domains that the run's requests reached, and the scopes of the service
   * workers that registered or ran in that time. Only a document of one of
   * these origins can have registered a service worker during the run, so
   * the run's teardown unregisters the service workers of each
   * ({@link AutomationRpcServer.endSitePackRun}).
   */
  sitePackRunOrigins?: Set<string>;
  /**
   * Set from the start of a `sessionEvalScript` run on this instance to its
   * end, however it ends. One run at a time: a run's per-instance state
   * (its site pack's confinement, its sign-in widening, its event sink and
   * refusals) is cleared when it ends, which would end another run's too.
   */
  scriptRunActive?: boolean;
  /**
   * Refused top-level navigations (link clicks, form submissions, redirects,
   * script-driven location changes) not yet reported to the script. The next
   * `browser.*` call rejects with the first of them, or the run ends with it.
   */
  unreportedSiteModeRefusals: SiteModeRefusal[];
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
  /**
   * Chat-history sync host sessions, one per `(provider, profilePath)`: the
   * page and paced queue every `listConversationEnvelopes` and
   * `fetchConversations` request of a sweep shares
   * (`specs/Chat-History-Sync-State.md` §5 "One host per sweep").
   */
  private syncSessions: Map<string, Promise<ChatHistorySyncHost>> = new Map();
  /**
   * The daemon's listener ports, refused on every local address when the
   * daemon hosts this browser for an agent session
   * (`browser-automation/daemon-ports.ts`); empty otherwise.
   */
  private readonly daemonPorts: ReadonlySet<number> = parseDaemonPorts(
    process.env[DAEMON_PORTS_ENV],
  );
  /**
   * The agent session's network when the daemon hosts this browser for one
   * (`browser-automation/egress-proxy.ts`), `null` otherwise: then every
   * profile session goes through its own {@link EgressProxy}.
   */
  private readonly sessionNetwork: SessionNetwork | null = daemonHostedSessionNetwork(process.env);
  /** Each profile session's egress proxy, installed once (`ensureEgressProxy`). */
  private readonly egressProxies = new Map<Session, Promise<EgressProxy>>();
  /**
   * Each profile session's tunnel tickets (`browser-automation/side-channels.ts`):
   * issued by the session's request gate, read by its egress proxy.
   */
  private readonly tunnelTickets = new Map<Session, TunnelTickets>();
  /** This host's DevTools port, once read (`devToolsPort`). */
  private knownDevToolsPort: number | null = null;
  /** The ports of the egress proxies, which no proxy admits. */
  private readonly egressProxyPorts = new Set<number>();
  private cdpBrowser: Browser | null = null;
  private readline: Interface | null = null;
  private isShuttingDown = false;
  private methods: Map<string, RpcMethodHandler>;
  private readonly stdio: AutomationStdioLink;
  private readonly exitProcess: (code: number) => void;
  private readonly shutdownDeadlineMs: number;
  /**
   * Forwarding-setup windows (`setup-browser.ts`), in their own table: no
   * other method, `sessionEvalScript` in particular, sees them.
   */
  private readonly setupBrowsers: SetupBrowserSessions;
  /**
   * Requests this host made of the CLI (`requestHumanAttention`), by id,
   * awaiting the CLI's JSON-RPC response on stdin.
   */
  private readonly hostRequests = new Map<
    string,
    { resolve: (result: unknown) => void; reject: (error: unknown) => void }
  >();
  private hostRequestSeq = 0;
  /**
   * Conversations attached for live observation (`attachSession`,
   * `specs/Cloud-Session-Event-Capture.md`): one hidden page and one
   * observer per `(profile, conversation URL)`.
   */
  private readonly attachedSessions = new AttachedSessionTable<{
    instanceId: string;
    timer: ReturnType<typeof setInterval> | null;
  }>();

  constructor(options: AutomationRpcServerOptions = {}) {
    this.stdio = options.stdio ?? new AutomationStdioLink();
    this.exitProcess = options.exit ?? defaultAutomationExit;
    this.shutdownDeadlineMs = options.shutdownDeadlineMs ?? DEFAULT_SHUTDOWN_DEADLINE_MS;
    this.setupBrowsers = new SetupBrowserSessions({
      notify: (method, params) => this.sendNotification(method, params),
      // The displays' work areas for the on-screen check (read at action
      // time, after the app is ready).
      screen: electronScreen,
    });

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
      ['attachSession', this.handleAttachSession.bind(this)],
      ['detachSession', this.handleDetachSession.bind(this)],
      ['listConversationEnvelopes', this.handleListConversationEnvelopes.bind(this)],
      ['fetchConversations', this.handleFetchConversations.bind(this)],
      ['setupBrowserOpen', params => this.runSetupCall(() => this.setupBrowsers.open(params))],
      ['setupBrowserAct', params => this.runSetupCall(() => this.setupBrowsers.act(params))],
      ['setupBrowserClose', params => this.runSetupCall(() => this.setupBrowsers.close(params))],
    ]);

    if (typeof app.on === 'function') {
      // No page of this host sends WebRTC UDP: no STUN, no TURN over UDP, no
      // UDP to a peer, in any frame or realm, whatever the profile's modes or
      // a site pack's domains (`browser-automation/side-channels.ts`). Its
      // TCP goes through the session's proxy when the session has one
      // (`ensureEgressProxy`), which opens no tunnel a web request did not.
      // Every webContents: the automation host is its own process, which
      // hosts no person's Agent Harbor window.
      // https://www.electronjs.org/docs/latest/api/web-contents#contentssetwebrtciphandlingpolicypolicy
      app.on('web-contents-created', (_event, contents) => {
        contents.setWebRTCIPHandlingPolicy?.(AGENT_WEBRTC_IP_HANDLING_POLICY);
      });
    }
  }

  /** This host's DevTools (remote-debugging) port, once it is known. */
  private devToolsPort(): number | null {
    if (this.knownDevToolsPort === null) {
      try {
        this.knownDevToolsPort = readFreshDevToolsActivePort(
          join(app.getPath('userData'), 'DevToolsActivePort'),
          AUTOMATION_PROCESS_STARTED_AT_MS,
        );
      } catch {
        this.knownDevToolsPort = null;
      }
    }
    return this.knownDevToolsPort;
  }

  /**
   * What the egress proxy of the profile at `profileRoot` admits
   * (`browser-automation/egress-proxy.ts`): the session's network; local
   * addresses only for a host an operator-written `siteModes.sites` entry
   * of the profile names itself, with a mode other than `operator-only`
   * (`siteModesAdmitLocalHost`; a malformed block names none: such a
   * profile is refused anyway); never the daemon's ports,
   * this host's DevTools port, an egress proxy or an open remote view.
   */
  private egressPolicy(profileRoot: string): EgressPolicy {
    let siteModes: SitePolicy | undefined;
    try {
      siteModes = loadProfileSiteModes(profileRoot);
    } catch {
      siteModes = undefined;
    }
    return {
      // A person's own `ah browser` keeps the machine's network; its proxy
      // is there for the tunnel check only (`ensureEgressProxy`).
      network: this.sessionNetwork ?? 'host',
      allowsLocal: host => siteModesAdmitLocalHost(siteModes, host),
      forbiddenLocalPorts: () => {
        const ports = new Set<number>([
          ...this.daemonPorts,
          ...remoteViewPorts(),
          ...this.egressProxyPorts,
        ]);
        const devTools = this.devToolsPort();
        if (devTools !== null) ports.add(devTools);
        return ports;
      },
      hostAddresses: () => hostInterfaceAddresses(),
    };
  }

  /**
   * The instance whose site pack's script runs on `profileSession`, if any.
   * A destroyed window still counts until its run ends: the run's policy
   * outlives the page that started it (`handleSessionEvalScript`). The hold
   * ends with the run (its `finally`), or when the instance is closed and
   * leaves `browserInstances`, which takes the run's pages with it.
   */
  private sitePackRunHolding(profileSession: Session): BrowserAutomationInstance | undefined {
    for (const candidate of this.browserInstances.values()) {
      if (candidate.electronSession === profileSession && candidate.sitePackPolicy !== undefined) {
        return candidate;
      }
    }
    return undefined;
  }

  /**
   * Refuse to open another instance on `profileSession` while a site pack's
   * script runs on it (`PROFILE_BUSY`). The session's tunnel tickets and
   * its egress proxy are the session's, not an instance's: another
   * instance's admitted requests would issue tickets the pack's pages could
   * use, and the pack's confinement of the proxy's tunnels would break that
   * instance's HTTPS (`browser-automation/side-channels.ts`). Called again
   * after the last await of `openBrowserAutomationInstance`, so no instance
   * registers on the session once a run has claimed it.
   */
  private refuseWhileSitePackRuns(profileSession: Session): void {
    const holder = this.sitePackRunHolding(profileSession);
    if (holder === undefined) return;
    throw new RpcError(
      JsonRpcErrorCode.SessionError,
      `PROFILE_BUSY: site pack ${holder.sitePackPolicy?.pack?.name ?? ''} is running a script ` +
        `in this profile's browser (instance ${holder.id}); a pack's run has the profile's ` +
        `browser session to itself. Open the instance once the run ends`,
      { code: 'PROFILE_BUSY' },
    );
  }

  /** The tunnel tickets of `profileSession` (`browser-automation/side-channels.ts`). */
  private ticketsFor(profileSession: Session): TunnelTickets {
    let tickets = this.tunnelTickets.get(profileSession);
    if (tickets === undefined) {
      tickets = new TunnelTickets();
      this.tunnelTickets.set(profileSession, tickets);
    }
    return tickets;
  }

  /**
   * Route `profileSession` through its own egress proxy, once. Awaited
   * before the session's first window exists (or, for a site pack's run,
   * before the pack's script starts), so nothing of an agent-driven
   * instance leaves around it.
   *
   * - When the daemon hosts this browser for an agent session: always, for
   *   every request (the session's network, `egress-proxy.ts`).
   * - Otherwise (a person's `ah browser`): only when `sideChannelGate`, i.e.
   *   the instance has site modes to escape or runs a site pack, and only
   *   for HTTPS, which is how Chromium proxies a WebRTC peer connection's TCP
   *   (`browser-automation/side-channels.ts`). Plain HTTP keeps connecting
   *   directly (a WebSocket may tunnel through the proxy; its request gate
   *   issued it a ticket); the proxy admits every destination the machine
   *   reaches, but no tunnel a web request did not open.
   *
   * `proxyRules` without a scheme prefix names the proxy for every URL
   * scheme (WebSockets included), `https=` for HTTPS only; `<-loopback>`
   * removes Chromium's implicit bypass of `localhost` and loopback literals,
   * which would otherwise connect to this machine directly.
   * https://www.electronjs.org/docs/latest/api/session#sessetproxyconfig
   * https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md#Implicit-bypass-rules
   * https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md#Proxy-rules
   */
  private async ensureEgressProxy(
    profileSession: Session,
    profileRoot: string,
    sideChannelGate = false,
  ): Promise<void> {
    if (this.sessionNetwork === null && !sideChannelGate) return;
    let pending = this.egressProxies.get(profileSession);
    if (pending === undefined) {
      const tickets = this.ticketsFor(profileSession);
      pending = (async () => {
        const proxy = new EgressProxy({
          policy: this.egressPolicy(profileRoot),
          // Outside a running site pack's domains no tunnel opens, ticket
          // or not (`browser-automation/side-channels.ts`).
          admitsTunnel: (host, port) =>
            sessionTunnelRefusal(
              tickets,
              this.sitePackRunHolding(profileSession)?.sitePackPolicy,
              host,
              port,
            ),
          resolve: systemResolver,
          onRefused: refusal => this.recordEgressRefusal(profileSession, refusal),
        });
        const port = await proxy.start();
        this.egressProxyPorts.add(port);
        try {
          await profileSession.setProxy({
            mode: 'fixed_servers',
            proxyRules:
              this.sessionNetwork !== null
                ? `http://127.0.0.1:${port}`
                : `https=http://127.0.0.1:${port}`,
            proxyBypassRules: '<-loopback>',
          });
        } catch (error) {
          proxy.stop();
          this.egressProxyPorts.delete(port);
          throw error;
        }
        return proxy;
      })();
      this.egressProxies.set(profileSession, pending);
      pending.catch(() => this.egressProxies.delete(profileSession));
    }
    await pending;
  }

  /** Log a destination the egress proxy refused and add it to the runs' events. */
  private recordEgressRefusal(profileSession: Session, refusal: EgressRefusal): void {
    const text = `refused ${refusal.url}: ${refusal.reason}`;
    writeProtocolSafeDiagnostic(`[ah browser network] ${text}`);
    for (const instance of this.browserInstances.values()) {
      if (instance.electronSession === profileSession) {
        instance.runEventSink?.({ type: 'network_refused', url: refusal.url, text });
      }
    }
  }

  /**
   * Why the egress proxy of `profileSession` would refuse `url`, or `null`
   * (also outside a daemon-hosted host, and for `about:blank`). Checked
   * before `browser.goto`, `browser.fetch` and a start URL, so the script
   * learns `NETWORK_REFUSED` instead of a navigation error; the proxy
   * decides every request anyway.
   */
  private async egressRefusal(profileSession: Session, url: string): Promise<string | null> {
    if (this.sessionNetwork === null || url === 'about:blank') return null;
    const proxy = await this.egressProxies.get(profileSession)?.catch(() => undefined);
    if (proxy === undefined) return 'the egress proxy is not running';
    const refusal = await proxy.check(url);
    return refusal === null ? null : `refused ${refusal.url}: ${refusal.reason}`;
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
    // `siteModes: 'profile-metadata'`: this host reads every profile's site
    // modes from its metadata.json and enforces them on every agent-driven
    // session (openBrowserAutomationInstance); the CLI refuses to drive a
    // restricted profile through a host that does not say so.
    this.sendNotification('ready', { pid: process.pid, siteModes: 'profile-metadata' });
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

      // The CLI's answer to one of this host's own requests.
      if (this.settleHostRequest(parsed)) {
        return;
      }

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
   * Send the CLI a JSON-RPC request and resolve with its result (or reject
   * with an Error carrying the CLI's `data.code`). Used for the requests a
   * running script makes of the CLI (`ah.requestHumanAttention`); the CLI
   * answers on stdin, which {@link settleHostRequest} routes back here.
   */
  private sendHostRequest(id: string, method: string, params: unknown): Promise<unknown> {
    return new Promise<unknown>((resolve, reject) => {
      this.hostRequests.set(id, { resolve, reject });
      this.stdio.writeLine(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    });
  }

  /** Reject every host request still waiting (the run or the link ended). */
  private rejectHostRequests(ids: Iterable<string>, error: Error): void {
    for (const id of ids) {
      const pending = this.hostRequests.get(id);
      if (pending !== undefined) {
        this.hostRequests.delete(id);
        pending.reject(error);
      }
    }
  }

  /**
   * If `parsed` is a JSON-RPC response to one of {@link sendHostRequest}'s
   * requests, settle it and return true.
   */
  private settleHostRequest(parsed: unknown): boolean {
    if (typeof parsed !== 'object' || parsed === null) return false;
    const obj = parsed as Record<string, unknown>;
    if ('method' in obj || typeof obj.id !== 'string') return false;
    const pending = this.hostRequests.get(obj.id);
    if (pending === undefined) return false;
    this.hostRequests.delete(obj.id);
    if (obj.error !== undefined && obj.error !== null) {
      const err = obj.error as { message?: unknown; data?: { code?: unknown; handoff?: unknown } };
      const error = new Error(
        typeof err.message === 'string' ? err.message : 'the CLI refused the request',
      ) as Error & { code?: unknown; handoff?: unknown };
      error.code = typeof err.data?.code === 'string' ? err.data.code : 'INTERNAL';
      if (err.data?.handoff !== undefined) error.handoff = err.data.handoff;
      pending.reject(error);
    } else {
      pending.resolve(obj.result);
    }
    return true;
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
   * Run a forwarding-setup call and map its failure to a JSON-RPC error whose
   * `data.browserError` names the kind (the CLI maps it to `BrowserError`).
   * The messages are fixed text; parameters are never logged or echoed.
   */
  private async runSetupCall<T>(call: () => Promise<T>): Promise<T> {
    try {
      return await call();
    } catch (error) {
      if (error instanceof SetupBrowserFailure) {
        const code =
          error.kind === 'invalid-params'
            ? JsonRpcErrorCode.InvalidParams
            : error.kind === 'session-not-found'
              ? JsonRpcErrorCode.SessionNotFound
              : error.kind === 'site-mode-refused'
                ? JsonRpcErrorCode.SiteModeRefused
                : JsonRpcErrorCode.SessionError;
        throw new RpcError(code, error.message, {
          browserError: error.kind,
          ...(error.kind === 'site-mode-refused' ? { code: 'SITE_MODE_REFUSED' } : {}),
        });
      }
      throw new RpcError(JsonRpcErrorCode.SessionError, 'the setup window failed', {
        browserError: 'navigation',
      });
    }
  }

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
   *
   * Returns the bare instance id, or, when the caller sent
   * `options.siteModes` or `options.keepOpen`, `{ instance_id }` with
   * `site_modes_enforced: true` and/or `keep_open: true` so `ah browser` can
   * refuse to drive a restricted profile through a host that would silently
   * ignore the modes, and can tell a host that would close a durable
   * instance's page on the session timeout.
   */
  private async handleSessionOpen(
    params: unknown,
  ): Promise<string | { instance_id: string; site_modes_enforced?: true; keep_open?: true }> {
    const request = this.validateSessionOpenRequest(params);
    const keepOpen = request.options?.keepOpen === true;

    try {
      const instance = await this.openBrowserAutomationInstance(request.profile, {
        closeOnTimeout: !keepOpen,
        headless: request.options?.headless,
        startUrl: request.options?.startUrl,
        timeout: request.options?.timeout,
        width: request.options?.width,
        height: request.options?.height,
        sitePolicy: request.sitePolicy,
      });
      if (keepOpen && request.options?.headless === false) {
        // A durable headed window is there for the person (to sign in, say):
        // bring it to the front, since the automation host was started in
        // the background and macOS would otherwise leave it behind.
        bringWindowToFront(instance.window);
      }
      const siteModesEnforced =
        request.sitePolicy !== undefined || instance.sitePolicy !== undefined;
      if (!siteModesEnforced && !keepOpen) {
        return instance.id;
      }
      return {
        instance_id: instance.id,
        ...(siteModesEnforced ? { site_modes_enforced: true as const } : {}),
        ...(keepOpen ? { keep_open: true as const } : {}),
      };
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
    // The person drives this window (they sign in, possibly through sites an
    // agent may not use), so the profile's site modes do not bind it
    // (specs/Browser-Automation/Browser-Command.md § Site modes, "Which paths
    // are bound"). The headless re-verify against the automation profile
    // (carryAndVerifyAutomationProfile) is agent-driven and is bound.
    const instance = await this.openBrowserAutomationInstance(loginProfilePath, {
      driver: 'person',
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

    await primeLinuxChromiumCookiesIntoSession(automationSession, [loginCookieDbPath]);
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
      const launched = await this.launchRealChromium(
        options.engine,
        startUrl,
        timeoutMs,
        resolveAgentBrowserProfilePath(req.profilePath),
      );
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

      await this.requireAuthenticated(adapter, frame, req.provider, req.profilePath);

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

      await this.requireAuthenticated(adapter, frame, req.provider, req.profilePath);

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
   * `attachSession`: open (or reuse) a hidden, profile-bound page on an
   * existing conversation, verify its login, answer the rendered history
   * after `cursor`, and start streaming `observeSessionEvents` notifications
   * of what changes (`specs/Cloud-Session-Event-Capture.md` § Electron/CDP
   * Attach & Live Observation Protocol).
   *
   * A signed-out profile is `-32003` with `data.code: "login_required"` and
   * the handoff a person signs in through (`awaitLogin`, whose CDP remote
   * view the CLI opens); no page is left open behind it.
   */
  private async handleAttachSession(params: unknown): Promise<{
    automationSessionId: string;
    resolvedUrl: string;
    conversationId: string;
    reused: boolean;
    initialHistory: ReturnType<typeof historyItems>;
  }> {
    let req: ReturnType<typeof validateAttachSessionRequest>;
    try {
      req = validateAttachSessionRequest(params, isValidProvider);
    } catch (e) {
      if (e instanceof AttachRequestError) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, e.message);
      }
      throw e;
    }
    const provider = req.service as ProviderType;
    const profilePath = resolveAgentBrowserProfilePath(req.profilePath);
    const adapter = this.createAdapter(provider);
    const conversationId = conversationIdOf(req.targetUrlOrId);
    const resolvedUrl = adapter.conversationUrl(conversationId);
    const timeoutMs = Math.max(15000, (req.timeout ?? 120) * 1000);

    const existing = this.attachedSessions.find(profilePath, resolvedUrl);
    if (existing) {
      const instance = this.browserInstances.get(existing.handle.instanceId);
      const turns = instance ? await this.observedTurns(adapter, instance, timeoutMs) : [];
      return {
        automationSessionId: existing.automationSessionId,
        resolvedUrl,
        conversationId,
        reused: true,
        initialHistory: historyItems(turns, req.cursor),
      };
    }

    const instance = await this.openBrowserAutomationInstance(profilePath, {
      closeOnTimeout: false,
      headless: true,
      startUrl: resolvedUrl,
      timeout: timeoutMs,
      width: 1600,
      height: 1000,
    });
    let attached = false;
    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      this.defeatBackgroundThrottling(instance, page);
      await preparePageForProviderChecks(page, timeoutMs);
      const frame = page.mainFrame();
      const loginStatus = await this.pollLoginStatus(adapter, frame);
      if (loginStatus.status !== 'authenticated') {
        throw new RpcError(
          JsonRpcErrorCode.AuthenticationFailed,
          `Not authenticated with ${provider}. ${signInAdvice(provider, profileNameOf(profilePath))}`,
          {
            code: 'login_required',
            provider,
            loginStatus,
            handoff: {
              kind: 'cdp_remote_view',
              method: 'awaitLogin',
              params: { provider, profilePath: req.profilePath },
            },
          },
        );
      }
      await adapter.openConversation(frame, conversationId);
      await page.waitForLoadState('networkidle', { timeout: 20000 }).catch(() => undefined);
      const turns = await this.observedTurns(adapter, instance, timeoutMs);
      const automationSessionId = `attach-${randomUUID()}`;
      const handle = {
        instanceId: instance.id,
        timer: null as ReturnType<typeof setInterval> | null,
      };
      this.attachedSessions.add({ automationSessionId, profilePath, resolvedUrl, handle });
      handle.timer = this.startSessionObserver(
        automationSessionId,
        adapter,
        instance.id,
        turns,
        timeoutMs,
      );
      attached = true;
      return {
        automationSessionId,
        resolvedUrl,
        conversationId,
        reused: false,
        initialHistory: historyItems(turns, req.cursor),
      };
    } finally {
      if (!attached) {
        await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
      }
    }
  }

  /** The conversation turns an attached page renders now. */
  private async observedTurns(
    adapter: ChatServiceAdapter,
    instance: BrowserAutomationInstance,
    timeoutMs: number,
  ): Promise<ObservedTurn[]> {
    const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
    const messages = await adapter.enumerateMessages(page.mainFrame());
    return messages.map(message => ({
      role:
        message.role === 'user' ? 'user' : message.role === 'assistant' ? 'assistant' : 'system',
      content: message.content,
    }));
  }

  /**
   * Poll an attached page's turns and notify what changed. The DOM-observer
   * fallback of the spec: a site adapter with structured network frames
   * replaces it per provider (CACP-M3/M4). A failing poll is reported once
   * as a `failed` event (`OBSERVER_ERROR`) and polling goes on, so the CLI
   * can report degraded fidelity instead of a silent gap.
   */
  private startSessionObserver(
    automationSessionId: string,
    adapter: ChatServiceAdapter,
    instanceId: string,
    initial: ObservedTurn[],
    timeoutMs: number,
  ): ReturnType<typeof setInterval> {
    const differ = new LiveTurnDiffer(initial);
    let busy = false;
    let failing = false;
    const timer = setInterval(() => {
      if (busy) return;
      const instance = this.browserInstances.get(instanceId);
      if (!instance || !this.attachedSessions.get(automationSessionId)) {
        clearInterval(timer);
        return;
      }
      busy = true;
      this.observedTurns(adapter, instance, timeoutMs)
        .then(turns => {
          failing = false;
          for (const event of differ.next(turns)) {
            this.sendNotification('observeSessionEvents', { automationSessionId, event });
          }
        })
        .catch((error: unknown) => {
          if (failing) return;
          failing = true;
          this.sendNotification('observeSessionEvents', {
            automationSessionId,
            event: {
              id: `observer-error:${Date.now()}`,
              turnIndex: -1,
              event: 'failed',
              code: 'OBSERVER_ERROR',
              error: formatUnknownError(error),
            },
          });
        })
        .finally(() => {
          busy = false;
        });
    }, ATTACH_OBSERVE_INTERVAL_MS);
    return timer;
  }

  /**
   * `detachSession`: stop observing; close the hidden page when asked. The
   * remote conversation is never closed, deleted or cancelled.
   */
  private async handleDetachSession(params: unknown): Promise<{
    automationSessionId: string;
    detached: boolean;
    pageClosed: boolean;
    remoteSessionClosed: false;
  }> {
    let req: ReturnType<typeof validateDetachSessionRequest>;
    try {
      req = validateDetachSessionRequest(params);
    } catch (e) {
      if (e instanceof AttachRequestError) {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, e.message);
      }
      throw e;
    }
    const session = this.attachedSessions.remove(req.automationSessionId);
    if (!session) {
      return {
        automationSessionId: req.automationSessionId,
        detached: false,
        pageClosed: false,
        remoteSessionClosed: false,
      };
    }
    if (session.handle.timer) clearInterval(session.handle.timer);
    let pageClosed = false;
    if (req.closePage) {
      await this.closeBrowserInstanceById(session.handle.instanceId).catch(() => undefined);
      pageClosed = true;
    }
    return {
      automationSessionId: req.automationSessionId,
      detached: true,
      pageClosed,
      remoteSessionClosed: false,
    };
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
   * Poll `verifyLogin` until it reports `authenticated`, reports
   * `not_authenticated` twice in a row, or 20 seconds pass, and return the
   * last status. The backfill re-runs it when a listing fails or comes back
   * empty (`settleListing` in chat-history/backfill.ts).
   */
  private async pollLoginStatus(adapter: ChatServiceAdapter, frame: Frame): Promise<LoginStatus> {
    let loginStatus: LoginStatus = await adapter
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
    return loginStatus;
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
    profilePath: string,
  ): Promise<{ status: 'authenticated'; username?: string }> {
    const loginStatus = await this.pollLoginStatus(adapter, frame);
    if (loginStatus.status !== 'authenticated') {
      throw new RpcError(
        JsonRpcErrorCode.AuthenticationFailed,
        `Not authenticated with ${provider}. ${signInAdvice(provider, profileNameOf(profilePath))} (url=${frame.url()}, status=${loginStatus.status})`,
        { provider, loginStatus },
      );
    }
    return {
      status: 'authenticated',
      username: 'username' in loginStatus ? loginStatus.username : undefined,
    };
  }

  /**
   * The JSON-RPC error of a failed sync call. The CLI decides the sweep
   * outcome from the code (specs/Encrypted-Chat-History-Database.md §6.5):
   * -32003 for a signed-out page, -32007 for a session without a valid
   * provider account id (with the failed check), -32603 for a failed listing.
   */
  private backfillRpcError(
    e: unknown,
    provider: ProviderType,
    frame: Frame,
    profilePath: string,
  ): unknown {
    if (e instanceof AccountIdUnavailableError) {
      return new RpcError(JsonRpcErrorCode.AccountIdUnavailable, e.message, e.data);
    }
    if (e instanceof BackfillNotAuthenticatedError) {
      return new RpcError(
        JsonRpcErrorCode.AuthenticationFailed,
        `${e.message}. ${signInAdvice(provider, profileNameOf(profilePath))} (url=${frame.url()})`,
        { provider, loginStatus: { status: e.loginStatus }, listing: e.listing },
      );
    }
    if (e instanceof BackfillListingError) {
      return new RpcError(JsonRpcErrorCode.InternalError, `${e.message} (url=${frame.url()})`, {
        provider,
        loginStatus: { status: e.loginStatus },
      });
    }
    return e;
  }

  /**
   * The sync host session of `(provider, profilePath)`, opened on its first
   * request: one browser instance and page, checked signed in once, and one
   * paced queue for every request of the sweep
   * (`specs/Chat-History-Sync-State.md` §5 "One host per sweep"). A session
   * whose browser instance went away is opened again.
   */
  private async syncSessionFor(
    req: { provider: ProviderType; profilePath: string } & SyncPacingParams,
    timeoutMs: number,
  ): Promise<ChatHistorySyncHost> {
    const key = `${req.provider}\u0000${req.profilePath}`;
    const existing = this.syncSessions.get(key);
    if (existing) {
      const host = await existing.catch(() => undefined);
      if (host && this.browserInstances.has(host.instanceId)) return host;
      this.syncSessions.delete(key);
    }
    const created = this.openSyncSession(req, timeoutMs);
    this.syncSessions.set(key, created);
    try {
      return await created;
    } catch (e) {
      this.syncSessions.delete(key);
      throw e;
    }
  }

  /**
   * Open the profile's browser at the provider's page for a backfill: launch
   * the window, load the page, attach Playwright. A failure in any of these
   * stages answers `-32006 BrowserUnavailable` with the stage and the
   * timeout (specs/Encrypted-Chat-History-Database.md §6.5 "Reasons"), so
   * the CLI tells a browser that cannot start from a signed-out page by the
   * code.
   */
  private async openBackfillPage(
    req: { provider: ProviderType; profilePath: string },
    timeoutMs: number,
  ): Promise<{ instance: BrowserAutomationInstance; page: Page }> {
    let stage: BrowserStage = 'launch';
    let instance: BrowserAutomationInstance;
    try {
      instance = await this.openBrowserAutomationInstance(req.profilePath, {
        closeOnTimeout: false,
        headless: true,
        startUrl: providerUrlFor(req.provider),
        timeout: timeoutMs,
        width: 1600,
        height: 1000,
        onNavigate: () => {
          stage = 'page-load';
        },
      });
    } catch (e) {
      throw browserUnavailableError(e, stage, req.provider, timeoutMs);
    }
    try {
      const page = await this.attachPlaywrightToBrowserInstance(instance, timeoutMs);
      this.defeatBackgroundThrottling(instance, page);
      await preparePageForProviderChecks(page, timeoutMs);
      return { instance, page };
    } catch (e) {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
      throw browserUnavailableError(e, 'attach', req.provider, timeoutMs);
    }
  }

  private async openSyncSession(
    req: { provider: ProviderType; profilePath: string } & SyncPacingParams,
    timeoutMs: number,
  ): Promise<ChatHistorySyncHost> {
    const adapter = this.createAdapter(req.provider);
    const { instance, page } = await this.openBackfillPage(req, timeoutMs);
    try {
      const frame = page.mainFrame();
      const authInfo = await this.requireAuthenticated(
        adapter,
        frame,
        req.provider,
        req.profilePath,
      );
      const ctx: BackfillContext = {
        frame,
        page,
        adapter,
        checkLogin: () => this.pollLoginStatus(adapter, frame),
        log: line => this.stdio.writeDiagnostic(line),
        requestSpacingMs: req.requestSpacingMs,
        throttledEarlier: req.throttledEarlier,
      };
      const session = new SyncSession(ctx, req.provider);
      // Grok's email label when its session reports none (§4.1.2); the
      // other providers' labels come from the session or the page.
      session.loginEmail = emailInLoginLabel(authInfo.username);
      return { instanceId: instance.id, session };
    } catch (e) {
      await this.closeBrowserInstanceById(instance.id).catch(() => undefined);
      throw e;
    }
  }

  /** The time budget of one sync request (§6.6): no wait may cross `deadlineMs`. */
  private static syncRequestBudget(timeoutSecs: number | undefined): {
    timeoutMs: number;
    deadlineMs: number;
  } {
    const startedAt = Date.now();
    const timeoutMs = Math.max(30000, (timeoutSecs ?? 600) * 1000);
    return {
      timeoutMs,
      deadlineMs: startedAt + timeoutMs - Math.min(45_000, Math.floor(timeoutMs / 3)),
    };
  }

  /**
   * One page of one conversation listing (`listConversationEnvelopes`,
   * `specs/Chat-History-Sync-State.md` §5.7). The first request of a sweep
   * (no `context`) also returns the contexts to list.
   */
  private async handleListConversationEnvelopes(
    params: unknown,
  ): Promise<{ provider: string } & EnvelopePage> {
    const req = this.validateListConversationEnvelopesRequest(params);
    const { timeoutMs, deadlineMs } = AutomationRpcServer.syncRequestBudget(req.timeout);
    const host = await this.syncSessionFor(req, timeoutMs);
    host.session.beginRequest({ deadlineMs, throttledEarlier: req.throttledEarlier });
    try {
      const page = await listEnvelopePage(host.session, {
        context: req.context,
        archived: req.archived,
        pageCursor: req.pageCursor,
      });
      return { provider: req.provider, ...page };
    } catch (e) {
      throw this.backfillRpcError(e, req.provider, host.session.ctx.frame, req.profilePath);
    }
  }

  /**
   * Read the requested conversations (`fetchConversations`,
   * `specs/Chat-History-Sync-State.md` §5.5, §5.7); lists nothing. Answers
   * only once every read finished or failed.
   */
  private async handleFetchConversations(
    params: unknown,
  ): Promise<{ provider: string } & FetchResult> {
    const req = this.validateFetchConversationsRequest(params);
    const { timeoutMs, deadlineMs } = AutomationRpcServer.syncRequestBudget(req.timeout);
    const host = await this.syncSessionFor(req, timeoutMs);
    host.session.beginRequest({ deadlineMs, throttledEarlier: req.throttledEarlier });
    try {
      return { provider: req.provider, ...(await fetchConversationReads(host.session, req.items)) };
    } catch (e) {
      throw this.backfillRpcError(e, req.provider, host.session.ctx.frame, req.profilePath);
    }
  }

  /** `requestSpacingMs` and `throttledEarlier` of a backfill or sync request (§6.6). */
  private validatePacingParams(obj: Record<string, unknown>): SyncPacingParams {
    let requestSpacingMs: number | undefined;
    if (obj.requestSpacingMs !== undefined) {
      if (
        typeof obj.requestSpacingMs !== 'number' ||
        !Number.isInteger(obj.requestSpacingMs) ||
        obj.requestSpacingMs < 0 ||
        obj.requestSpacingMs > MAX_REQUEST_SPACING_MS
      ) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          `requestSpacingMs must be an integer from 0 to ${MAX_REQUEST_SPACING_MS}`,
        );
      }
      requestSpacingMs = obj.requestSpacingMs;
    }
    let throttledEarlier: boolean | undefined;
    if (obj.throttledEarlier !== undefined) {
      if (typeof obj.throttledEarlier !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'throttledEarlier must be a boolean');
      }
      throttledEarlier = obj.throttledEarlier;
    }
    return { requestSpacingMs, throttledEarlier };
  }

  /** An optional non-empty string param of at most 4096 characters. */
  private static optionalStringParam(
    obj: Record<string, unknown>,
    name: string,
  ): string | undefined {
    const value = obj[name];
    if (value === undefined) return undefined;
    if (typeof value !== 'string' || value === '' || value.length > 4096) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `${name} must be a non-empty string of at most 4096 characters`,
      );
    }
    return value;
  }

  private validateListConversationEnvelopesRequest(params: unknown): {
    provider: ProviderType;
    profilePath: string;
    timeout?: number;
    context?: string;
    archived?: boolean;
    pageCursor?: string;
  } & SyncPacingParams {
    const base = this.validateThreadsRequest(params, 'listConversationEnvelopes', false);
    const obj = params as Record<string, unknown>;
    const context = AutomationRpcServer.optionalStringParam(obj, 'context');
    const pageCursor = AutomationRpcServer.optionalStringParam(obj, 'pageCursor');
    if (obj.archived !== undefined && typeof obj.archived !== 'boolean') {
      throw new RpcError(JsonRpcErrorCode.InvalidParams, 'archived must be a boolean');
    }
    // ChatGPT pages by offset: the cursor is the offset the host handed out.
    if (base.provider === 'chatgpt' && pageCursor !== undefined && !/^\d{1,9}$/.test(pageCursor)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'pageCursor must be a cursor returned by a previous listConversationEnvelopes',
      );
    }
    return {
      ...base,
      ...this.validatePacingParams(obj),
      context,
      archived: obj.archived as boolean | undefined,
      pageCursor,
    };
  }

  private validateFetchConversationsRequest(params: unknown): {
    provider: ProviderType;
    profilePath: string;
    timeout?: number;
    items: FetchItem[];
  } & SyncPacingParams {
    const base = this.validateThreadsRequest(params, 'fetchConversations', false);
    const obj = params as Record<string, unknown>;
    const isId = (v: unknown): v is string =>
      typeof v === 'string' && v.trim() !== '' && v.length <= 4096;
    if (!Array.isArray(obj.items) || obj.items.length === 0 || obj.items.length > 1000) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'items must be an array of 1 to 1000 conversations',
      );
    }
    const items: FetchItem[] = obj.items.map((raw: unknown) => {
      const item = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
      if (
        !isId(item.id) ||
        (item.accountContext !== undefined && !isId(item.accountContext)) ||
        (item.otherContexts !== undefined &&
          (!Array.isArray(item.otherContexts) || !item.otherContexts.every(isId)))
      ) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'each item needs a non-empty id, and accountContext / otherContexts must be non-empty strings',
        );
      }
      return {
        id: item.id,
        accountContext: item.accountContext as string | undefined,
        otherContexts: item.otherContexts as string[] | undefined,
      };
    });
    return { ...base, ...this.validatePacingParams(obj), items };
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
      /** Called when the window starts loading `startUrl` (the `page-load` stage). */
      onNavigate?: () => void;
      headless?: boolean;
      startUrl?: string;
      timeout?: number;
      width?: number;
      height?: number;
      /**
       * The normalized per-site modes the caller sent (`sessionOpen`'s
       * `options.siteModes`). The host enforces the modes it reads from the
       * profile itself; a sent policy must match them.
       */
      sitePolicy?: SitePolicy;
      /**
       * Who drives the window. `agent` (the default) binds the instance to
       * the profile's site modes; `person` is for a window the person
       * drives themselves (the `awaitLogin` sign-in window), which the modes
       * do not restrict. A new caller that says nothing is bound.
       */
      driver?: 'agent' | 'person';
    },
  ): Promise<BrowserAutomationInstance> {
    const instanceId = randomUUID();
    const timeout = options?.timeout ?? 60000;
    const profileRoot = resolveAgentBrowserProfilePath(profile);
    // The choke point for site modes (BRW-AREQ3): every Electron window the
    // host opens on an Agent Browser Profile is opened here, so the policy is
    // read from the profile's own metadata.json here, before anything is
    // primed or loaded, and no caller can open a profile's pages without it.
    const sitePolicy =
      options?.driver === 'person'
        ? undefined
        : agentSitePolicyForProfile(profileRoot, options?.sitePolicy);
    const chromiumProfilePath = ensureManagedChromiumProfilePath(profileRoot);
    const electronSessionProfilePath = resolveElectronSessionProfilePath(chromiumProfilePath);
    const usesManagedDefaultSession =
      resolve(app.getPath('userData')) === resolve(electronSessionProfilePath);
    const profileSession = usesManagedDefaultSession
      ? electronSession.defaultSession
      : electronSession.fromPath(electronSessionProfilePath);
    // Nothing is primed into, or routed for, a session a site pack's run
    // has to itself.
    this.refuseWhileSitePackRuns(profileSession);
    // A daemon-hosted browser's network is the agent session's
    // (`browser-automation/egress-proxy.ts`), and a profile with site modes
    // gets the side-channel gate (`browser-automation/side-channels.ts`):
    // in place before any window.
    await this.ensureEgressProxy(
      profileSession,
      profileRoot,
      sitePolicy !== undefined && !isUnrestrictedSitePolicy(sitePolicy),
    );
    const defaultProfilePath = resolveManagedExistingDirectoryChild(
      chromiumProfilePath,
      chromiumProfilePath,
      'Default',
    );
    // The `Default` profile's store (when it is not the session's own) first,
    // then the session's own store, so the session's cookies win; one flush.
    const primeCookieDbPaths: string[] = [];
    if (
      defaultProfilePath !== null &&
      resolve(defaultProfilePath) !== resolve(electronSessionProfilePath)
    ) {
      primeCookieDbPaths.push(
        resolveManagedChromiumCookieDbPath(defaultProfilePath, chromiumProfilePath),
      );
    }
    primeCookieDbPaths.push(
      resolveManagedChromiumCookieDbPath(electronSessionProfilePath, chromiumProfilePath),
    );
    await primeLinuxChromiumCookiesIntoSession(profileSession, primeCookieDbPaths);
    const headless = options?.headless !== false;
    const width = normalizeBrowserViewportDimension(options?.width, DEFAULT_BROWSER_VIEWPORT_WIDTH);
    const height = normalizeBrowserViewportDimension(
      options?.height,
      DEFAULT_BROWSER_VIEWPORT_HEIGHT,
    );
    const startUrl = validateAutomationNavigationUrl(options?.startUrl ?? 'about:blank');
    // Refuse a start URL the site modes forbid before any window exists, so
    // no request is made to the site.
    const startRefusal = siteModeRefusal(sitePolicy, startUrl, 'GET');
    if (startRefusal !== null) {
      throw siteModeRpcError(startRefusal);
    }
    const startNetworkRefusal = await this.egressRefusal(profileSession, startUrl);
    if (startNetworkRefusal !== null) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `NETWORK_REFUSED: ${startNetworkRefusal}`,
        {
          code: 'NETWORK_REFUSED',
        },
      );
    }
    // Checked again after the last await: a pack's run may have claimed the
    // session meanwhile. From here to `browserInstances.set` nothing awaits,
    // so the run's own check (`handleSessionEvalScript`) sees this instance.
    this.refuseWhileSitePackRuns(profileSession);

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
      sitePolicy,
      unreportedSiteModeRefusals: [],
    };

    // The gates are on the window before anything loads in it.
    installSiteModeNavigationGate(instance, window.webContents);
    if (this.sessionNetwork !== null) installDaemonHostedSchemeGate(instance, window.webContents);
    window.webContents.setWindowOpenHandler(details => {
      if (this.sessionNetwork !== null && refuseDaemonHostedScheme(instance, details.url)) {
        return { action: 'deny' };
      }
      // A popup to a site the modes refuse is never created (its own
      // service worker could otherwise answer it; see
      // installSiteModeNavigationGate).
      if (refuseSiteModeNavigation(instance, details.url, true)) {
        return { action: 'deny' };
      }
      const popupOptions: BrowserWindowConstructorOptions = {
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
      };
      return {
        action: 'allow',
        overrideBrowserWindowOptions: popupOptions,
        // The popup's window is built here, synchronously, so its navigation
        // gate is on its webContents before control returns to Chromium and
        // before the opener's script can navigate it (`window.open('about:blank')`
        // followed by `popup.location = …` in the same task), without
        // depending on when Electron emits `did-create-window` relative to
        // the popup's first navigation. `options` carries the popup's own
        // `webContents` (the "guest"), which the window must adopt; Electron
        // refuses any other. Without a guest (a link opened in a new window
        // by the browser process, OpenURLFromTab) nothing has loaded yet and
        // the window loads `details.url`, which the check above allowed.
        // https://www.electronjs.org/docs/latest/api/structures/window-open-handler-response
        // `options` already holds `popupOptions` (Electron merges
        // `overrideBrowserWindowOptions` over the page's window features)
        // plus what Electron adds itself: since Electron 41.10.4 a popup opened
        // by a sandboxed frame carries the opener's sandbox flags as
        // `webPreferences.openerSandboxFlags`. `popupOptions` is spread again
        // so the page's features cannot override it, and the two
        // `webPreferences` are merged so Electron's additions survive.
        // https://github.com/electron/electron/blob/v41.10.7/lib/browser/guest-window-manager.ts
        createWindow: (options: BrowserWindowConstructorOptions) => {
          const guest = (options as { webContents?: WebContents }).webContents;
          const childWindow = new BrowserWindow({
            ...options,
            ...popupOptions,
            webPreferences: { ...options.webPreferences, ...popupOptions.webPreferences },
            webContents: guest,
          } as BrowserWindowConstructorOptions);
          installSiteModeNavigationGate(instance, childWindow.webContents);
          if (this.sessionNetwork !== null) {
            installDaemonHostedSchemeGate(instance, childWindow.webContents);
          }
          childWindow.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
          instance.childWindows.push(childWindow);
          if (guest === undefined) {
            void childWindow.loadURL(details.url).catch(() => undefined);
          }
          return childWindow.webContents;
        },
      };
    });

    this.browserInstances.set(instanceId, instance);
    this.attachBrowserInstanceObservers(instance);

    try {
      options?.onNavigate?.();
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
  private validateSessionOpenRequest(
    params: unknown,
  ): SessionOpenRequest & { sitePolicy?: SitePolicy } {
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
      if (options.keepOpen !== undefined && typeof options.keepOpen !== 'boolean') {
        throw new RpcError(JsonRpcErrorCode.InvalidParams, 'options.keepOpen must be a boolean');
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

    const request = params as SessionOpenRequest & { sitePolicy?: SitePolicy };
    const rawSiteModes = (obj.options as Record<string, unknown> | undefined)?.siteModes;
    if (rawSiteModes !== undefined) {
      try {
        request.sitePolicy = parseSitePolicy(rawSiteModes);
      } catch (error) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          `options.siteModes: ${error instanceof SitePolicyError ? error.message : String(error)}`,
        );
      }
    }
    return request;
  }

  private async handleSessionEvalScript(params: unknown): Promise<SessionEvalScriptResponse> {
    const request = this.validateSessionEvalScriptRequest(params);
    const instanceId = request.instance_id ?? request.instanceId;
    if (this.setupBrowsers.has(instanceId)) {
      // A forwarding-setup window runs no caller-supplied script.
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'sessionEvalScript does not run scripts in a forwarding-setup window',
      );
    }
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

    // One run at a time on an instance (`scriptRunActive`). Checked here and
    // claimed below with no await in between.
    if (instance.scriptRunActive === true) {
      return {
        result: null,
        artifacts: [],
        events: [],
        error: {
          code: 'PROFILE_BUSY',
          message:
            `another script is running in browser instance ${instanceId}; ` +
            'one script runs on an instance at a time. Run it once that one ends',
        },
      };
    }

    // A sign-in run's widening is checked against this instance's own
    // policy before anything runs: only a read-only site the profile names
    // can be widened, and only for this run's handoffs.
    let signInPolicy: SitePolicy | undefined;
    if (request.options.personSignIn !== undefined) {
      try {
        signInPolicy = personSignInSitePolicy(
          instance.sitePolicy,
          request.options.personSignIn.site,
        );
      } catch (error) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          `options.${error instanceof Error ? error.message : String(error)}`,
        );
      }
    }

    const startedAt = Date.now();
    const events: BrowserRunEvent[] = [];
    const artifacts: BrowserRunArtifact[] = [];
    let artifactBytes = 0;
    const timeoutMs = request.options?.timeoutMs ?? 60000;
    const memoryBaselineBytes = process.memoryUsage().rss;
    let scriptWatchdog: ReturnType<typeof setTimeout> | undefined;
    let sandbox: ScriptSandboxHandle | undefined;
    // The sandbox of `options.sitePackAfter`, once the pack's script ended.
    let afterSandbox: ScriptSandboxHandle | undefined;
    // Set while a site pack's run watches the session's service workers.
    let stopWatchingServiceWorkers: (() => void) | undefined;
    // Set when the run ends (its `finally`): a setup step the watchdog
    // outran must not go on to start anything once it resolves.
    let runEnded = false;
    const runHandoffs: RunHandoffs = { views: new Set(), requestIds: new Set() };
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

    instance.scriptRunActive = true;
    try {
      // The watchdog starts with the run, before any of its setup awaits, so
      // a renderer that hangs in the setup (leaving sites outside a pack,
      // installing the page event bridge) ends the run with TIMEOUT, and the
      // run's hold on the instance and its profile's session is released.
      const watchdog = new Promise<never>((_, reject) => {
        scriptWatchdog = setTimeout(
          () => reject(browserError('TIMEOUT', 'browser script timed out')),
          timeoutMs + SCRIPT_COMPLETION_GRACE_MS,
        );
      });
      const scriptDeadlineMs = Date.now() + timeoutMs;
      // After each setup await: stop if the watchdog already ended the run.
      const stillRunning = (): void => {
        if (runEnded) throw browserError('TIMEOUT', 'browser script timed out');
      };
      const run = async (): Promise<unknown> => {
        if (request.options.sitePack !== undefined) {
          // The run has the profile's session to itself: another instance on
          // it (agent- or person-driven) would issue tunnel tickets the pack's
          // pages could use, and the pack's tunnel confinement would break
          // that instance's HTTPS (`browser-automation/side-channels.ts`).
          // Checked and claimed in one synchronous step, so no instance opens
          // in between (`refuseWhileSitePackRuns`).
          const sharing = [...this.browserInstances.values()].filter(
            candidate =>
              candidate !== instance &&
              candidate.electronSession === instance.electronSession &&
              !candidate.window.isDestroyed(),
          );
          if (sharing.length > 0) {
            throw browserError(
              'PROFILE_BUSY',
              `site pack ${request.options.sitePack.name} cannot run while another browser ` +
                `instance shares this profile's browser session ` +
                `(${sharing.map(candidate => candidate.id).join(', ')}); close it first`,
            );
          }
          // Confined before anything of the run happens, and the page is
          // taken off a site outside the pack's domains (an earlier command on
          // a durable instance may have left it there), so the pack's script
          // cannot read it.
          instance.sitePackPolicy = sitePackPolicy(instance.sitePolicy, request.options.sitePack);
          instance.sitePackRunOrigins = new Set();
          stopWatchingServiceWorkers = watchServiceWorkerScopes(
            instance.electronSession,
            instance.sitePackRunOrigins,
            scope => withinSitePack(instance, scope),
          );
          // No tunnel outlives the confinement's start: a host the profile
          // allowed before the run is not one for the pack's pages, and a peer
          // connection of the pack's pages opens none
          // (`browser-automation/side-channels.ts`).
          this.ticketsFor(instance.electronSession).clear();
          await this.ensureEgressProxy(instance.electronSession, instance.profile, true);
          stillRunning();
          await this.leaveSitesOutsidePack(instance);
          stillRunning();
        }
        enforceMemoryGrowthCap(memoryBaselineBytes, request.options?.memoryCapBytes);
        await this.installBrowserPageEventBridge(instance);
        stillRunning();
        instance.runEventSink = pushEvent;
        const browser = this.createBrowserGlobal(
          instance,
          request.profile,
          recordArtifact,
          request.options?.includeBody === true,
          scriptDeadlineMs,
          request.options?.fileInputs === 'refused',
        );
        const ah = this.createAhGlobal(
          instance,
          request.options.hostRequests ?? [],
          pushEvent,
          runHandoffs,
          signInPolicy,
        );
        // The script runs in a fresh sandboxed renderer process, never in this
        // one (`browser-automation/script-sandbox.ts`): only JSON data crosses,
        // and each call reaches one of the allowlisted methods below.
        sandbox = startSandboxedScript(
          {
            script: request.script,
            profile: browser.profile as { name: string; root: string },
            memoryCapBytes: request.options?.memoryCapBytes,
          },
          {
            call: (namespace, method, args) =>
              namespace === 'browser'
                ? callSandboxedBrowserMethod(browser, method, args)
                : callSandboxedAhMethod(ah, method, args),
            console: (level, text) => pushEvent({ type: 'console', level, text }),
            hasHandoff: () => ah.hasHandoff(),
          },
        );
        const afterScript = request.options.sitePackAfter;
        if (afterScript === undefined) return await sandbox.result;
        // The page the pack's script leaves is judged here, inside the run:
        // its end sends the page to `about:blank` (`endSitePackRun`).
        const packOutcome = await sandbox.result.then(
          value => ({ value }),
          (error: unknown) => ({ error }),
        );
        stillRunning();
        sandbox.dispose();
        afterSandbox = startSandboxedScript(
          {
            script: afterScript,
            profile: browser.profile as { name: string; root: string },
            memoryCapBytes: request.options?.memoryCapBytes,
          },
          {
            // The suite's judgement only reads the page: it has no `ah`.
            call: (namespace, method, args) =>
              namespace === 'browser'
                ? callSandboxedBrowserMethod(browser, method, args)
                : Promise.reject(
                    browserError('INVALID_ARGUMENT', 'the `ah` global is not available here'),
                  ),
            console: () => undefined,
            hasHandoff: () => false,
          },
        );
        try {
          pushEvent({ type: 'site_pack_after', result: (await afterSandbox.result) ?? null });
        } catch (error) {
          pushEvent({ type: 'site_pack_after', error: mapBrowserError(error) });
        }
        stillRunning();
        if ('error' in packOutcome) throw packOutcome.error;
        return packOutcome.value;
      };
      const running = run();
      // A setup step the watchdog outran may still reject later.
      running.catch(() => undefined);
      const result = await Promise.race([running, watchdog]);
      enforceMemoryGrowthCap(memoryBaselineBytes, request.options?.memoryCapBytes);
      // A refused navigation the script never observed (it returned before
      // its next browser call) still ends the run with the refusal.
      throwUnreportedSiteModeRefusal(instance);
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
      runEnded = true;
      // The sandbox renderer goes with the run, whether it finished, threw
      // or is still running (watchdog): nothing of the script outlives it.
      sandbox?.dispose();
      afterSandbox?.dispose();
      // A handoff the script left behind (it timed out or threw while the
      // person worked) ends with the run: its view closes, and its request
      // to the CLI is rejected here (the CLI withdraws the inbox request).
      for (const view of runHandoffs.views) view.stop();
      this.rejectHostRequests(
        runHandoffs.requestIds,
        browserError('HANDOFF_CANCELLED', 'the script run ended'),
      );
      // Refusals belong to the run that caused them.
      instance.unreportedSiteModeRefusals = [];
      if (scriptWatchdog !== undefined) {
        clearTimeout(scriptWatchdog);
      }
      // A site pack's confinement lasts until what its run started has
      // ended: its pages, their timers and workers, and the service workers
      // it registered would otherwise go on under the profile's own modes.
      if (instance.sitePackPolicy !== undefined) {
        stopWatchingServiceWorkers?.();
        await this.endSitePackRun(instance);
      }
      // A sign-in's widening never outlives its run, however the run ended,
      // nor does a site pack's confinement.
      instance.personSignInPolicy = undefined;
      instance.sitePackPolicy = undefined;
      instance.sitePackRunOrigins = undefined;
      instance.scriptRunActive = false;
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

    if (
      options.fileInputs !== undefined &&
      options.fileInputs !== 'allowed' &&
      options.fileInputs !== 'refused'
    ) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        "options.fileInputs must be 'allowed' or 'refused'",
      );
    }
    if (
      options.hostRequests !== undefined &&
      (!Array.isArray(options.hostRequests) ||
        !options.hostRequests.every(method => typeof method === 'string'))
    ) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        'options.hostRequests must be an array of strings',
      );
    }

    let personSignIn: { site: string } | undefined;
    try {
      personSignIn = parsePersonSignInOption(
        options.personSignIn,
        (options.hostRequests as string[] | undefined) ?? [],
      );
    } catch (error) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `options.${error instanceof Error ? error.message : String(error)}`,
      );
    }
    // A sign-in run may last longer than any other script, so a person who
    // arrives late can still sign in; every other run keeps the general
    // limit (site-modes.ts, maxScriptTimeoutMs).
    validateFiniteIntegerRange(
      options.timeoutMs,
      'options.timeoutMs',
      1,
      maxScriptTimeoutMs(personSignIn !== undefined),
    );

    let sitePack: SitePackScope | undefined;
    try {
      sitePack = parseSitePackOption(options.sitePack, personSignIn !== undefined);
    } catch (error) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `options.${error instanceof Error ? error.message : String(error)}`,
      );
    }
    const sitePackAfter = options.sitePackAfter;
    if (sitePackAfter !== undefined) {
      if (sitePack === undefined) {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.sitePackAfter is accepted only with options.sitePack',
        );
      }
      if (typeof sitePackAfter !== 'string' || sitePackAfter.trim() === '') {
        throw new RpcError(
          JsonRpcErrorCode.InvalidParams,
          'options.sitePackAfter must be a non-empty string',
        );
      }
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
        hostRequests: (options.hostRequests as string[] | undefined) ?? [],
        fileInputs: options.fileInputs === 'refused' ? 'refused' : 'allowed',
        ...(personSignIn !== undefined ? { personSignIn } : {}),
        ...(sitePack !== undefined ? { sitePack } : {}),
        ...(typeof sitePackAfter === 'string' ? { sitePackAfter } : {}),
      },
    };
  }

  private attachBrowserInstanceObservers(instance: BrowserAutomationInstance): void {
    // Since Electron 35 the details are on the event object and `level` is a
    // string ('debug' | 'info' | 'warning' | 'error'); the positional
    // arguments are deprecated (removed in 47).
    // https://www.electronjs.org/docs/latest/breaking-changes#deprecated-level-message-line-and-sourceid-arguments-in-console-message-event-on-webcontents
    instance.window.webContents.on('console-message', event => {
      const { level: normalized, message } = event;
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
    // Site modes (BRW-AREQ3) are enforced here, at the session's network
    // layer, so they hold for every way a request can start: browser.goto,
    // link clicks, form submissions, redirects (each hop is a new
    // onBeforeRequest), window.open popups (they share this session),
    // subresources, fetch/XHR, beacons and WebSockets. A cancelled request
    // never leaves the browser. Navigations a service worker would answer
    // never reach this layer; installSiteModeNavigationGate refuses those. Electron keeps one onBeforeRequest listener
    // per session, so this one also feeds the network log.
    // https://www.electronjs.org/docs/latest/api/web-request#webrequestonbeforerequestfilter-listener
    // A daemon-hosted browser decides every scheme here, so a request for
    // anything but the web's own schemes (`file:`, `chrome:`, …) is refused
    // (refuseDaemonHostedScheme).
    // https://www.electronjs.org/docs/latest/api/web-request#webrequestonbeforerequestfilter-listener
    const enforcedFilter = {
      urls:
        this.sessionNetwork !== null ? ['<all_urls>'] : [...filter.urls, 'ws://*/*', 'wss://*/*'],
    };
    const decideRequest = (
      details: Electron.OnBeforeRequestListenerDetails,
      callback: (response: Electron.CallbackResponse) => void,
    ): void => {
      // Decided for the session, not for this instance: the listener is the
      // session's only one, and other instances (agent- or person-driven)
      // may share the session (sessionRequestSiteModeRefusal).
      const refused = this.sessionRequestSiteModeRefusal(instance.electronSession, details);
      if (refused !== null) {
        recordSiteModeRefusal(
          refused.owner,
          refused.refusal,
          details.resourceType === 'mainFrame' && refused.ownsWebContents,
        );
        callback({ cancel: true });
        return;
      }
      // Admitted: its connection may be a tunnel through the session's
      // proxy (`browser-automation/side-channels.ts`).
      this.ticketsFor(instance.electronSession).issue(details.url);
      // A running pack's run remembers where its requests went: a document
      // it loaded there may register a service worker (`endSitePackRun`).
      recordSitePackRunOrigin(
        this.sitePackRunHolding(instance.electronSession)?.sitePackRunOrigins,
        details.url,
      );
      if (details.url.startsWith('ws:') || details.url.startsWith('wss:')) {
        // WebSockets are only policed; the network log keeps to HTTP(S).
        callback({});
        return;
      }
      instance.pendingRequests.set(details.id.toString(), {
        url: details.url,
        method: details.method,
        startedAt: Date.now(),
      });
      callback({});
    };
    instance.electronSession.webRequest.onBeforeRequest(enforcedFilter, (details, callback) => {
      if (this.sessionNetwork !== null && !/^(?:https?|wss?):/i.test(details.url)) {
        callback({ cancel: refuseDaemonHostedScheme(instance, details.url) });
        return;
      }
      // A browser the daemon hosts for an agent session never reaches the
      // daemon's own ports (`browser-automation/daemon-ports.ts`). Only a
      // request naming one of them waits for the name's resolution.
      if (!namesDaemonPort(details.url, this.daemonPorts)) {
        decideRequest(details, callback);
        return;
      }
      const session = instance.electronSession;
      void refusesDaemonPort(details.url, this.daemonPorts, async host => {
        const resolved = await session.resolveHost(host);
        return resolved.endpoints.map(endpoint => endpoint.address);
      })
        .catch(() => true)
        .then(refused => {
          if (!refused) {
            decideRequest(details, callback);
            return;
          }
          const text = `refused ${details.method} ${details.url}: the daemon's own port`;
          writeProtocolSafeDiagnostic(`[ah browser daemon-port] ${text}`);
          instance.runEventSink?.({ type: 'daemon_port_refused', url: details.url, text });
          callback({ cancel: true });
        });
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

  /**
   * The site-mode decision for one request of an Electron session.
   *
   * Electron keeps a single `onBeforeRequest` listener per session, and
   * every instance opened on the same profile shares that session, so the
   * decision cannot be the installing instance's alone. A request is decided
   * by the instance whose window (or popup) sent it: an agent-driven one's
   * policy applies, a person-driven one's window is not restricted. A request
   * no live window owns (a service worker's, or one Electron reports without
   * its webContents) is decided by the policy of the session's most recent
   * live agent-driven instance, so a worker cannot carry an agent's request
   * past the modes while a person's window is also open.
   * https://www.electronjs.org/docs/latest/api/web-request#webrequestonbeforerequestfilter-listener
   */
  private sessionRequestSiteModeRefusal(
    session: Session,
    details: { url: string; method: string; webContentsId?: number },
  ): {
    owner: BrowserAutomationInstance;
    refusal: SiteModeRefusal;
    ownsWebContents: boolean;
  } | null {
    const live = [...this.browserInstances.values()].filter(
      candidate => candidate.electronSession === session,
    );
    const owner =
      details.webContentsId === undefined
        ? undefined
        : live.find(candidate => instanceOwnsWebContents(candidate, details.webContentsId!));
    // A request no window owns is decided by a running site pack's policy
    // first, whichever instance it runs on: a worker the pack's page
    // registered must not escape the pack's domains because another
    // agent-driven instance on the profile was opened after it.
    const decider =
      owner ??
      live.filter(candidate => candidate.sitePackPolicy !== undefined).at(-1) ??
      live.filter(candidate => candidate.sitePolicy !== undefined).at(-1);
    if (decider === undefined) return null;
    const refusal = siteModeRefusal(
      requestSitePolicy(decider, owner !== undefined),
      details.url,
      details.method,
    );
    return refusal === null
      ? null
      : { owner: decider, refusal, ownsWebContents: owner !== undefined };
  }

  /**
   * End what a site pack's run left running, before its policy is cleared
   * (`specs/Browser-Automation/Browser-Command.md` § "Site packs",
   * "Confinement in the host"): the instance's popups are destroyed, its
   * window is sent to `about:blank`, which ends the page's timers, its
   * dedicated and shared workers and its pending requests, and the service
   * workers of every origin the run reached are unregistered.
   *
   * The pages get {@link SITE_PACK_TEARDOWN_BUDGET_MS}; a page that does not
   * reach `about:blank` by then (a hung renderer) has its window destroyed.
   * The service workers are always unregistered before this returns, so the
   * policy is never cleared while one of the run's workers can still start.
   */
  private async endSitePackRun(instance: BrowserAutomationInstance): Promise<void> {
    for (const child of instance.childWindows) {
      // `destroy`, not `close`: a page's `beforeunload` cannot keep it.
      if (!child.isDestroyed()) child.destroy();
    }
    instance.childWindows = [];
    const window = instance.window;
    const blankPage = async (): Promise<void> => {
      if (window.isDestroyed()) return;
      const contents = window.webContents;
      // A `beforeunload` handler of the page cannot keep it either.
      // https://www.electronjs.org/docs/latest/api/web-contents#event-will-prevent-unload
      const allowUnload = (event: Electron.Event): void => event.preventDefault();
      contents.on('will-prevent-unload', allowUnload);
      try {
        contents.stop();
        await window.loadURL('about:blank').catch(() => undefined);
      } finally {
        if (!contents.isDestroyed()) contents.off('will-prevent-unload', allowUnload);
      }
    };
    let budget: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      blankPage(),
      new Promise<void>(resolve => {
        budget = setTimeout(resolve, SITE_PACK_TEARDOWN_BUDGET_MS);
      }),
    ]);
    clearTimeout(budget);
    if (!window.isDestroyed() && window.webContents.getURL() !== 'about:blank') {
      writeProtocolSafeDiagnostic(
        `[ah browser site-pack] instance ${instance.id}: the page did not leave the run's ` +
          'site in time; its window is destroyed',
      );
      window.destroy();
    }
    // Electron has no call that unregisters one registration; clearing an
    // origin's `serviceworkers` storage unregisters and stops all of its
    // service workers, those still installing included.
    // https://www.electronjs.org/docs/latest/api/session#sesclearstoragedataoptions
    for (const origin of instance.sitePackRunOrigins ?? []) {
      await instance.electronSession
        .clearStorageData({ origin, storages: ['serviceworkers'] })
        .catch((error: unknown) =>
          writeProtocolSafeDiagnostic(
            `[ah browser site-pack] instance ${instance.id}: unregistering the service ` +
              `workers of ${origin} failed: ${error instanceof Error ? error.message : String(error)}`,
          ),
        );
    }
  }

  /**
   * Send the instance's window, and close its popups, when they show a
   * network page outside a site pack's domains, before the pack's script
   * runs (`options.sitePack`).
   */
  private async leaveSitesOutsidePack(instance: BrowserAutomationInstance): Promise<void> {
    for (const child of instance.childWindows) {
      if (!child.isDestroyed() && !withinSitePack(instance, child.webContents.getURL())) {
        child.close();
      }
    }
    instance.childWindows = instance.childWindows.filter(w => !w.isDestroyed());
    if (instance.window.isDestroyed()) return;
    const current = instance.window.webContents.getURL();
    if (!withinSitePack(instance, current)) {
      instance.window.webContents.stop();
      await instance.window.webContents.loadURL('about:blank').catch(() => undefined);
    }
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

  /**
   * The `ah` global of a script run: `ah.requestHumanAttention(opts)` hands
   * the live page to a person and resolves when they are done
   * (`specs/Browser-Automation/README.md` § "`requestHumanAttention` (host
   * bridge)"); `ah.reportHandoffOutcome(completed, detail?)` tells Agent
   * Harbor whether the flow completed after the last handoff.
   */
  private createAhGlobal(
    instance: BrowserAutomationInstance,
    hostRequests: string[],
    pushEvent: (event: Omit<BrowserRunEvent, 'ts_ms'>) => void,
    runHandoffs: RunHandoffs,
    signInPolicy?: SitePolicy,
  ): SandboxAhApi {
    let lastHandoffId: string | undefined;
    const requestHumanAttention = async (opts: unknown): Promise<unknown> => {
      if (!hostRequests.includes('requestHumanAttention')) {
        throw browserError(
          'HANDOFF_UNAVAILABLE',
          'ah.requestHumanAttention needs `ah browser run-script` from this Agent Harbor ' +
            'version (the calling CLI does not answer handoff requests)',
        );
      }
      if (typeof opts !== 'object' || opts === null || Array.isArray(opts)) {
        throw browserError(
          'INVALID_ARGUMENT',
          'ah.requestHumanAttention(opts): opts must be an object',
        );
      }
      const options = opts as Record<string, unknown>;
      if (typeof options.title !== 'string' || options.title.trim() === '') {
        throw browserError(
          'INVALID_ARGUMENT',
          'ah.requestHumanAttention(opts): opts.title is required',
        );
      }
      const webContents = instance.window.webContents;
      if (webContents.isDestroyed()) {
        throw browserError('PROFILE_NOT_READY', 'the page is gone');
      }
      const handoffId = `hra-${randomUUID()}`;
      const view = new RemoteViewServer({
        webContents,
        title: options.title,
        onEvent: (event: RemoteViewEvent) => {
          this.sendNotification('handoffEvent', { handoffId, event });
        },
      });
      runHandoffs.views.add(view);
      let visualHandoffUrl: string;
      try {
        visualHandoffUrl = await view.start();
      } catch (error) {
        view.stop();
        runHandoffs.views.delete(view);
        throw browserError(
          'HANDOFF_UNAVAILABLE',
          `could not start the remote view: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
      lastHandoffId = handoffId;
      pushEvent({ type: 'handoff_requested', text: `${String(options.kind)}: ${options.title}` });
      this.hostRequestSeq += 1;
      const requestId = `host-${this.hostRequestSeq}`;
      runHandoffs.requestIds.add(requestId);
      try {
        // Only the spec's option names travel; the CLI validates them.
        const allowed = [
          'kind',
          'title',
          'body',
          'body_format',
          'expect_response',
          'response_schema',
          'urgency',
          'expires_in_secs',
        ];
        const params: Record<string, unknown> = {};
        for (const key of allowed) {
          if (options[key] !== undefined) params[key] = options[key];
        }
        // A sign-in run (`options.personSignIn`): the person drives the
        // page from here until the request settles, and only now may the
        // site's sign-in form post (sessionRequestSiteModeRefusal).
        if (signInPolicy !== undefined) instance.personSignInPolicy = signInPolicy;
        const result = (await this.sendHostRequest(requestId, 'requestHumanAttention', {
          ...params,
          handoffId,
          visualHandoffUrl,
          pageUrl: webContents.getURL(),
        })) as { response?: unknown } | null;
        pushEvent({ type: 'handoff_resumed', text: handoffId });
        return options.expect_response === true ? (result?.response ?? null) : undefined;
      } catch (error) {
        const code = (error as { code?: unknown }).code;
        throw browserError(
          typeof code === 'string' && code.startsWith('HANDOFF_')
            ? (code as BrowserErrorCode)
            : code === 'INVALID_ARGUMENT'
              ? 'INVALID_ARGUMENT'
              : 'HANDOFF_UNAVAILABLE',
          error instanceof Error ? error.message : String(error),
        );
      } finally {
        if (signInPolicy !== undefined) instance.personSignInPolicy = undefined;
        runHandoffs.requestIds.delete(requestId);
        view.stop();
        runHandoffs.views.delete(view);
      }
    };
    const reportHandoffOutcome = (completed: unknown, detail?: unknown): void => {
      if (typeof completed !== 'boolean') {
        throw browserError(
          'INVALID_ARGUMENT',
          'ah.reportHandoffOutcome(completed): completed must be a boolean',
        );
      }
      if (lastHandoffId === undefined) {
        throw browserError('INVALID_ARGUMENT', 'ah.reportHandoffOutcome: no handoff in this run');
      }
      this.sendNotification('handoffOutcome', {
        handoffId: lastHandoffId,
        completed,
        detail: typeof detail === 'string' ? detail.slice(0, 500) : undefined,
      });
    };
    /**
     * `ah.solveCaptcha(opts)`: have the captcha on the page solved
     * (`specs/Browser-Automation/Browser-Command.md` § "Solving a captcha",
     * BRW-AREQ3). The calling `ah` decides, outside every sandbox, whether a
     * solver provider may solve it (a provider is configured, the session
     * holds the captcha capability, the site's mode allows it and the
     * monthly cap is not spent) and answers with the provider's solution;
     * otherwise, or when the calling `ah` answers no captcha requests, the
     * page goes to the person exactly as `ah.requestHumanAttention` with
     * kind `captcha` hands it over, and this resolves once they are done.
     * Resolves `{ via: 'solver', solution }` or `{ via: 'person', reason }`.
     *
     * What reaches the solver is bound to the page, not to what the script
     * says: the page URL is the top-level page's, a token captcha's
     * `site_key` must appear on the page ({@link captchaSiteKeyOnPage}), an
     * image captcha's image is read by this host from the page element the
     * script names ({@link captchaImageFromPage}), and a solution is handed
     * back only while the top-level page is still on the site it was asked
     * for (`page_changed` otherwise).
     */
    const solveCaptcha = async (opts: unknown): Promise<unknown> => {
      if (typeof opts !== 'object' || opts === null || Array.isArray(opts)) {
        throw browserError('INVALID_ARGUMENT', 'ah.solveCaptcha(opts): opts must be an object');
      }
      const options = opts as Record<string, unknown>;
      const type = options.type ?? 'token';
      if (type !== 'token' && type !== 'image') {
        throw browserError(
          'INVALID_ARGUMENT',
          "ah.solveCaptcha(opts): opts.type must be 'token' or 'image'",
        );
      }
      if (options.image_base64 !== undefined) {
        throw browserError(
          'INVALID_ARGUMENT',
          'ah.solveCaptcha(opts): the host reads the image from the page; pass opts.image_selector',
        );
      }
      const limits: Array<[string, number, number]> = [
        ['site_key', CAPTCHA_SITE_KEY_MIN_CHARS, 512],
        ['action', 1, 128],
        ['title', 0, 500],
        ['image_selector', 1, 500],
      ];
      for (const [key, min, max] of limits) {
        const value = options[key];
        if (
          value !== undefined &&
          (typeof value !== 'string' || value.length < min || value.length > max)
        ) {
          throw browserError(
            'INVALID_ARGUMENT',
            `ah.solveCaptcha(opts): opts.${key} must be a string of ${min} to ${max} characters`,
          );
        }
      }
      if (type === 'token' && typeof options.site_key !== 'string') {
        throw browserError(
          'INVALID_ARGUMENT',
          "ah.solveCaptcha(opts): a 'token' captcha needs opts.site_key",
        );
      }
      if (type === 'image' && typeof options.image_selector !== 'string') {
        throw browserError(
          'INVALID_ARGUMENT',
          "ah.solveCaptcha(opts): an 'image' captcha needs opts.image_selector",
        );
      }
      let reason = 'solver_unavailable';
      let message = 'the calling ah does not run captcha solvers';
      const handToPerson = async (): Promise<unknown> => {
        pushEvent({ type: 'captcha_handoff', text: reason });
        await requestHumanAttention({
          kind: 'captcha',
          title:
            typeof options.title === 'string' && options.title.trim() !== ''
              ? options.title
              : 'Solve the captcha on this page',
          body: `No captcha solver was used: ${message}`,
          expires_in_secs: options.expires_in_secs,
        });
        return { via: 'person', reason };
      };
      if (!hostRequests.includes('solveCaptcha')) return handToPerson();
      const webContents = instance.window.webContents;
      if (webContents.isDestroyed()) {
        throw browserError('PROFILE_NOT_READY', 'the page is gone');
      }
      const pageUrl = webContents.getURL();
      const askedSite = captchaPageSite(pageUrl);
      let imageBase64: string | undefined;
      if (type === 'token') {
        if (!(await captchaSiteKeyOnPage(webContents, options.site_key as string))) {
          reason = 'site_key_not_on_page';
          message = 'the site key the script names is not on the page';
          return handToPerson();
        }
      } else {
        const image = await captchaImageFromPage(webContents, options.image_selector as string);
        if ('error' in image) {
          reason = 'image_not_on_page';
          message = `the captcha image could not be read from the page: ${image.error}`;
          return handToPerson();
        }
        imageBase64 = image.data;
      }
      this.hostRequestSeq += 1;
      const requestId = `host-${this.hostRequestSeq}`;
      runHandoffs.requestIds.add(requestId);
      let answer: { solved?: unknown; solution?: unknown; reason?: unknown; message?: unknown };
      try {
        answer = ((await this.sendHostRequest(requestId, 'solveCaptcha', {
          type,
          site_key: options.site_key,
          action: options.action,
          image_base64: imageBase64,
          pageUrl,
        })) ?? {}) as typeof answer;
      } catch (error) {
        answer = {
          solved: false,
          reason: 'solver_failed',
          message: error instanceof Error ? error.message : String(error),
        };
      } finally {
        runHandoffs.requestIds.delete(requestId);
      }
      if (answer.solved === true && typeof answer.solution === 'string') {
        // The solution is for the page it was asked for: a page that went
        // elsewhere meanwhile gets none (the cost is already counted).
        const nowSite = webContents.isDestroyed() ? '' : captchaPageSite(webContents.getURL());
        if (askedSite === '' || nowSite !== askedSite) {
          reason = 'page_changed';
          message = 'the page left the site the captcha was solved for';
          return handToPerson();
        }
        pushEvent({ type: 'captcha_solved', text: 'solver' });
        return { via: 'solver', solution: answer.solution };
      }
      if (typeof answer.reason === 'string') reason = answer.reason;
      if (typeof answer.message === 'string') message = answer.message;
      return handToPerson();
    };
    return Object.freeze({
      requestHumanAttention,
      reportHandoffOutcome,
      solveCaptcha,
      hasHandoff: () => lastHandoffId !== undefined,
    });
  }

  private createBrowserGlobal(
    instance: BrowserAutomationInstance,
    profile: { name?: string; root?: string },
    recordArtifact: (name: string, body: Buffer, mimeType?: string) => { path: string },
    includeBody: boolean,
    scriptDeadlineMs: number,
    refuseFileInputs = false,
  ): Record<string, unknown> {
    const webContents = instance.window.webContents;
    const operationDeadline = (timeoutMs: number | undefined): number =>
      Math.min(Date.now() + (timeoutMs ?? 60000), scriptDeadlineMs);
    const operationTimeout = (timeoutMs: number | undefined): number =>
      Math.max(1, operationDeadline(timeoutMs) - Date.now());
    const runInPage = async <T>(script: string): Promise<T> => {
      let value: T;
      try {
        value = (await webContents.executeJavaScript(awaitInPageRealm(script), true)) as T;
      } catch (error) {
        throwUnreportedSiteModeRefusal(instance);
        throw browserError(
          errorCodeFromMessage(error, 'EVAL_ERROR'),
          error instanceof Error ? error.message : String(error),
        );
      }
      // Polling helpers (waitFor, waitForText) run through here, so a
      // navigation refused while they wait is reported within one poll.
      throwUnreportedSiteModeRefusal(instance);
      return value;
    };

    return reportSiteModeRefusals(instance, {
      goto: async (url: string, opts?: { waitUntil?: string; timeout?: number }) => {
        try {
          const approvedUrl = validateAutomationNavigationUrl(url);
          // Checked before loadURL so a refused site receives no request at all.
          assertAgentSiteModePermits(instance, approvedUrl, 'GET');
          const networkRefusal = await this.egressRefusal(instance.electronSession, approvedUrl);
          if (networkRefusal !== null) throw browserError('NETWORK_REFUSED', networkRefusal);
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
          if (isSiteModeRefusedError(error) || isNetworkRefusedError(error)) throw error;
          // A redirect into a refused site cancels the load; report the
          // refusal rather than a generic navigation failure.
          throwUnreportedSiteModeRefusal(instance);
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
          /** Internal (`ah browser screenshot`): use `name` exactly as given. */
          keepName?: boolean;
        },
      ) => {
        const preferPlaywright = opts?.preferPlaywright === true;
        // The artifact is PNG; give a bare name its extension.
        name = screenshotArtifactName(name, opts?.keepName === true);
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
        return runInPage<unknown>(source);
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
          return await popup.webContents.executeJavaScript(awaitInPageRealm(source), true);
        } catch (error) {
          throw browserError(
            errorCodeFromMessage(error, 'EVAL_ERROR'),
            error instanceof Error ? error.message : String(error),
          );
        }
      },
      fetch: async (url: string, init?: unknown) => {
        const approvedUrl = validateAutomationFetchUrl(url);
        // The site modes are checked against the very init the page sends: a
        // validated, null-prototype copy, handed to the page as JSON data
        // (`browser-automation/page-fetch.ts`).
        let request: PageFetchRequest;
        try {
          request = validatePageFetchInit(init);
        } catch (error) {
          throw browserError(
            'INVALID_ARGUMENT',
            error instanceof Error ? error.message : String(error),
          );
        }
        for (const method of request.methods) {
          assertAgentSiteModePermits(instance, approvedUrl, method);
        }
        const networkRefusal = await this.egressRefusal(instance.electronSession, approvedUrl);
        if (networkRefusal !== null) throw browserError('NETWORK_REFUSED', networkRefusal);
        return runInPage<unknown>(pageFetchScript(approvedUrl, request, includeBody));
      },
      network: async () =>
        instance.network
          .filter(entry => withinSitePack(instance, entry.url))
          .map(entry => ({ ...entry })),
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
      selectOption: async (selector: string, values: string | string[]) => {
        const wanted = (Array.isArray(values) ? values : [values]).map(String);
        const outcome = await runInPage<{ selected: string[]; missing: string[] } | null>(
          selectOptionScript(selector, wanted),
        );
        if (outcome === null) {
          throw browserError('SELECTOR_NOT_FOUND', `select element not found: ${selector}`);
        }
        if (outcome.missing.length > 0) {
          throw browserError(
            'SELECTOR_NOT_FOUND',
            `no option with value or label ${JSON.stringify(outcome.missing)} in ${selector}`,
          );
        }
        return outcome.selected;
      },
      setInputFiles: async (selector: string, paths: string | string[]) => {
        if (refuseFileInputs) {
          throw browserError(
            'FILE_INPUT_REFUSED',
            'browser.setInputFiles is not available to a run the daemon hosts for an agent ' +
              'session: the host reads files outside the session sandbox',
          );
        }
        const files = await readInputFiles(Array.isArray(paths) ? paths : [paths]);
        const ok = await runInPage<boolean>(setInputFilesScript(selector, files));
        if (!ok) {
          throw browserError('SELECTOR_NOT_FOUND', `file input not found: ${selector}`);
        }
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
        const cookies = await instance.electronSession.cookies.get(domain ? { domain } : {});
        // A site pack's run sees the login of its own domains only.
        return cookies.filter(cookie =>
          withinSitePack(instance, `https://${(cookie.domain ?? '').replace(/^\./, '')}/`),
        );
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
    /** The Agent Browser Profile the request names, whose site modes bind this launch. */
    profilePath: string,
  ): Promise<{ context: BrowserContext; page: Page }> {
    // Every real-Chromium launch of a profile is agent-driven and passes
    // here; that browser cannot enforce site modes (BRW-AREQ3), so a
    // restricted profile is refused before it starts.
    refuseRealChromiumForRestrictedProfile(directive.userDataDir, profilePath);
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

    // The shared real-Chromium launcher (`real-chromium.ts`): the same browser
    // arguments, `--enable-automation` stripped, and never a debugging port.
    const context = await launchRealChromiumContext({
      executablePath: directive.executablePath,
      userDataDir: directive.userDataDir,
      headless: !headed,
      timeoutMs,
      viewport: { width: DEFAULT_BROWSER_VIEWPORT_WIDTH, height: DEFAULT_BROWSER_VIEWPORT_HEIGHT },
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
        const launched = await this.launchRealChromium(
          engineDirective,
          startUrl,
          timeoutMs,
          profilePath,
        );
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

      // Identify the account behind the profile (its plan decides which
      // capabilities exist) and record it with the profile. Best-effort and
      // bounded: it never delays or fails the request by more than a few seconds.
      const account = await Promise.race([
        adapter.detectAccount(frame).catch(() => null),
        new Promise<null>(r => setTimeout(() => r(null), 5000)),
      ]);
      if (account) {
        recordCapabilityObservation(profilePath, request.provider, { account });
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
      let notices: CapabilityNotice[] = [];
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
            notices = event.notices ?? [];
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

      // Record what this run learned about the account's capabilities: the
      // ones found missing go on cooldown, the requested one that worked is
      // cleared. Then name the fallback where `ah ask` prints the model, so a
      // user of any `ah` release sees it ("Extra High (Pro unavailable …)").
      const requested = useDeepResearch ? 'deep-research' : request.options?.thinkingLevel;
      recordCapabilityObservation(profilePath, request.provider, {
        unavailable: notices,
        available: requested && !notices.some(n => n.capability === requested) ? [requested] : [],
      });
      const profileName = profileNameOf(profilePath);
      notices = notices.map(n => ({ ...n, message: `${n.message} (profile ${profileName})` }));
      if (notices.length > 0) {
        model = describeModelWithNotices(model, notices);
      }

      return {
        sessionId,
        content,
        model,
        durationMs,
        conversationId,
        ...(notices.length > 0 ? { notices } : {}),
      };
    } catch (error) {
      // A capability the account cannot use, with nothing to fall back to:
      // record it (cooldown) and name the profile in the message.
      if (ChatError.isChatError(error) && error.code === 'CapabilityUnavailable') {
        const notice = error.details?.notice as CapabilityNotice | undefined;
        if (notice) {
          recordCapabilityObservation(profilePath, request.provider, { unavailable: [notice] });
        }
        error.message = `${error.message} (profile ${profileNameOf(profilePath)})`;
      }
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

    // Attached conversations: stop their observers (their pages close with
    // every other browser instance below; the remote conversations are left
    // as they are).
    for (const attached of this.attachedSessions.all()) {
      if (attached.handle.timer) clearInterval(attached.handle.timer);
      this.attachedSessions.remove(attached.automationSessionId);
    }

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

    // Close the forwarding-setup windows: a setup window never outlives the
    // command that drives it.
    await this.setupBrowsers.closeAll().catch((error: unknown) => {
      console.error('[AutomationRpcServer] Error closing setup windows:', error);
    });

    // The sync sessions' browser instances are closed with the others below.
    this.syncSessions.clear();

    for (const pending of this.egressProxies.values()) {
      void pending.then(proxy => proxy.stop()).catch(() => undefined);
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
  // `toBitmap()`: Electron 36 deprecated its alias `getBitmap()`; both return a copy.
  // https://www.electronjs.org/docs/latest/breaking-changes#deprecated-nativeimagegetbitmap
  const bitmap = image.toBitmap();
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

/**
 * Whether `url` is inside the domains of the site pack whose script runs on
 * the instance: always when no pack runs, never for a network URL outside
 * the pack's declared domains. A URL without a network host (`about:blank`,
 * `data:`) is inside.
 */
function withinSitePack(instance: BrowserAutomationInstance, url: string): boolean {
  const policy = instance.sitePackPolicy;
  if (policy?.pack === undefined) return true;
  // A declared domain the profile makes operator-only is refused too, but it
  // is inside the pack; only a host no declared domain covers is outside.
  return siteModeRefusal(policy, url, 'GET')?.reason !== 'outside-pack-domains';
}

/**
 * Add the origin of an admitted request `url` to a running site pack's
 * `origins`, when it is a web origin (`endSitePackRun`).
 */
function recordSitePackRunOrigin(origins: Set<string> | undefined, url: string): void {
  if (origins === undefined) return;
  try {
    const parsed = new URL(url);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') origins.add(parsed.origin);
  } catch {
    // Not a URL this run can have a document at.
  }
}

/**
 * Record in `origins` the origin of every service worker of `session` whose
 * scope is `inside` (the running pack's domains) and that registers or
 * starts until the returned function is called. A worker started from the
 * disk cache sends no request the run's listener sees.
 * https://www.electronjs.org/docs/latest/api/service-workers
 */
function watchServiceWorkerScopes(
  session: Session,
  origins: Set<string>,
  inside: (scope: string) => boolean,
): () => void {
  const workers = session.serviceWorkers;
  const record = (scope: string): void => {
    if (inside(scope)) recordSitePackRunOrigin(origins, scope);
  };
  const onRegistered = (_event: Electron.Event, details: { scope: string }): void =>
    record(details.scope);
  const onRunning = (details: Electron.Event<{ versionId: number }>): void => {
    try {
      record(workers.getInfoFromVersionID(details.versionId).scope);
    } catch {
      // The version is already gone.
    }
  };
  workers.on('registration-completed', onRegistered);
  workers.on('running-status-changed', onRunning);
  return () => {
    workers.off('registration-completed', onRegistered);
    workers.off('running-status-changed', onRunning);
  };
}

/** The `SITE_MODE_REFUSED` error the script sees for a refused request. */
function siteModeRefusedError(
  refusal: SiteModeRefusal,
): Error & { code: BrowserErrorCode; refusal: SiteModeRefusal } {
  const error = browserError('SITE_MODE_REFUSED', describeSiteModeRefusal(refusal)) as Error & {
    code: BrowserErrorCode;
    refusal: SiteModeRefusal;
  };
  error.refusal = refusal;
  return error;
}

function isNetworkRefusedError(error: unknown): boolean {
  return (
    typeof error === 'object' &&
    error !== null &&
    (error as { code?: unknown }).code === 'NETWORK_REFUSED'
  );
}

/**
 * Whether a daemon-hosted browser refuses `url` for its scheme, recording the
 * refusal when it does. Only the web's own schemes load: `http:`, `https:`,
 * `ws:`, `wss:`, `data:`, `blob:` and the `about:blank`/`about:srcdoc`
 * documents. `file:` would read the daemon's files outside the session's
 * sandbox; `chrome:`, `devtools:`, `chrome-devtools:`, `view-source:` and
 * `chrome-extension:` are the browser's own pages.
 */
function refuseDaemonHostedScheme(instance: BrowserAutomationInstance, url: string): boolean {
  if (url === 'about:blank' || url === 'about:srcdoc' || url === '') return false;
  if (/^(?:https?|wss?|data|blob):/i.test(url)) return false;
  const text = `refused ${url.slice(0, 200)}: a daemon-hosted browser loads only web URLs`;
  writeProtocolSafeDiagnostic(`[ah browser network] ${text}`);
  instance.runEventSink?.({ type: 'network_refused', url: url.slice(0, 2000), text });
  return true;
}

/** Refuse navigations of `contents` to a scheme {@link refuseDaemonHostedScheme} refuses. */
function installDaemonHostedSchemeGate(
  instance: BrowserAutomationInstance,
  contents: WebContents,
): void {
  contents.on('will-frame-navigate', details => {
    if (refuseDaemonHostedScheme(instance, details.url)) details.preventDefault();
  });
  contents.on('will-redirect', details => {
    if (refuseDaemonHostedScheme(instance, details.url)) details.preventDefault();
  });
}

function isSiteModeRefusedError(error: unknown): boolean {
  return (
    typeof error === 'object' &&
    error !== null &&
    (error as { code?: unknown }).code === 'SITE_MODE_REFUSED'
  );
}

/**
 * Log a refusal, add it to the run's `events[]` and, for a top-level
 * navigation, queue it for the script (see throwUnreportedSiteModeRefusal).
 */
function recordSiteModeRefusal(
  instance: BrowserAutomationInstance,
  refusal: SiteModeRefusal,
  topLevel: boolean,
): void {
  const text = describeSiteModeRefusal(refusal);
  writeProtocolSafeDiagnostic(`[ah browser site-mode] ${text}`);
  instance.runEventSink?.({
    type: 'site_mode_refused',
    url: refusal.url,
    text,
    ...(refusal.reason !== undefined ? { reason: refusal.reason, pack: refusal.pack } : {}),
  });
  if (topLevel) {
    instance.unreportedSiteModeRefusals.push(refusal);
  }
}

/**
 * Whether the site modes refuse a navigation to `url`, recording the refusal
 * when they do. A navigation's method is not known at this layer, so this
 * checks a `GET`: it refuses operator-only sites; a non-safe request to a
 * read-only site is refused by the network-layer check.
 */
function refuseSiteModeNavigation(
  instance: BrowserAutomationInstance,
  url: string,
  topLevel: boolean,
): boolean {
  const refusal = siteModeRefusal(agentSitePolicy(instance), url, 'GET');
  if (refusal === null) return false;
  recordSiteModeRefusal(instance, refusal, topLevel);
  return true;
}

/**
 * Refuse navigations into sites the modes forbid before Chromium starts them.
 *
 * `webRequest.onBeforeRequest` alone is not enough: a navigation into an
 * origin whose service worker is registered in this (persistent) profile is
 * answered by that worker before the request reaches the network layer, so
 * an operator-only site the operator browsed with this profile would load
 * from its worker without the network check ever running. Electron's
 * navigation events are emitted from a navigation throttle, which runs for
 * every renderer-initiated navigation of any frame (links, form submissions,
 * script-driven location changes, iframes) and for every redirect, whatever
 * then answers the request.
 * https://www.electronjs.org/docs/latest/api/web-contents#event-will-frame-navigate
 * https://www.electronjs.org/docs/latest/api/web-contents#event-will-redirect
 * Browser-initiated loads (`goto`, the start URL) are checked before
 * `loadURL`; popups are checked in the window-open handler, and their gate is
 * installed in its `createWindow`, before the popup can navigate.
 *
 * The throttle only reports navigations of a webContents that already has
 * its JavaScript object. As a second line, a navigation that commits on a
 * refused site anyway (`did-frame-navigate`, emitted at commit for every
 * frame, whatever answered it) is recorded as a refusal and its frame is sent
 * back to `about:blank` before an agent call can read it.
 * https://www.electronjs.org/docs/latest/api/web-contents#event-did-frame-navigate
 */
function installSiteModeNavigationGate(
  instance: BrowserAutomationInstance,
  contents: WebContents,
): void {
  // Installed whatever the profile's modes: a site pack's run (which
  // confines even a profile that restricts nothing) may start on this
  // window later, and with no policy in force every check below allows.
  contents.on('will-frame-navigate', details => {
    if (refuseSiteModeNavigation(instance, details.url, details.isMainFrame)) {
      details.preventDefault();
    }
  });
  contents.on('will-redirect', details => {
    if (refuseSiteModeNavigation(instance, details.url, details.isMainFrame)) {
      details.preventDefault();
    }
  });
  // Electron emits it for committed documents only, not error pages (a
  // request the network layer cancelled commits an error page and reports
  // `did-fail-load`), so a refusal already recorded is not recorded twice.
  contents.on(
    'did-frame-navigate',
    (_event, url, _code, _status, isMainFrame, frameProcessId, frameRoutingId) => {
      if (!refuseSiteModeNavigation(instance, url, isMainFrame)) return;
      if (isMainFrame) {
        contents.stop();
        void contents.loadURL('about:blank').catch(() => undefined);
        return;
      }
      // `Location.replace` is unforgeable, so page script cannot keep the
      // frame on the site (https://html.spec.whatwg.org/multipage/nav-history-apis.html#the-location-interface).
      const frame = contents.mainFrame.framesInSubtree.find(
        candidate =>
          candidate.processId === frameProcessId && candidate.routingId === frameRoutingId,
      );
      void frame?.executeJavaScript("location.replace('about:blank')").catch(() => undefined);
    },
  );
  // The webContents may have navigated before this ran.
  const current = contents.getURL();
  if (current !== '' && refuseSiteModeNavigation(instance, current, true)) {
    contents.stop();
    void contents.loadURL('about:blank').catch(() => undefined);
  }
}

/**
 * The per-site modes an agent-driven instance on the profile at
 * `profileRoot` is bound to: the policy read from the profile's
 * `metadata.json` (`undefined` when it restricts nothing). A malformed block
 * refuses the profile (fail closed); a policy the caller sent
 * (`sessionOpen`'s `options.siteModes`) must be the same as the profile's,
 * so a caller and the host never disagree about what is enforced.
 */
function agentSitePolicyForProfile(
  profileRoot: string,
  sent: SitePolicy | undefined,
): SitePolicy | undefined {
  let policy: SitePolicy | undefined;
  try {
    policy = loadProfileSitePolicy(profileRoot);
  } catch (error) {
    throw new RpcError(
      JsonRpcErrorCode.InvalidParams,
      `${error instanceof Error ? error.message : String(error)}; agent-driven sessions will not open this profile until it is fixed`,
    );
  }
  if (sent !== undefined && !isUnrestrictedSitePolicy(sent)) {
    if (policy === undefined || !sitePoliciesEqual(policy, sent)) {
      throw new RpcError(
        JsonRpcErrorCode.InvalidParams,
        `options.${SITE_MODES_KEY} does not match the ${SITE_MODES_KEY} of the profile's metadata.json`,
      );
    }
  }
  return policy;
}

/**
 * The site modes of the profile whose managed Chromium directory is
 * `userDataDir` (`<profile>/browsers/chromium`) or whose root is
 * `profilePath`, for a real-Chromium (Playwright) launch, which cannot
 * enforce them: such a launch is refused when either profile restricts any
 * site (`SITE_MODE_REFUSED`, `reason: 'engine-cannot-enforce'`), as the
 * `local` and `playwright` backends of `ah browser` refuse it.
 */
function refuseRealChromiumForRestrictedProfile(
  userDataDir: string,
  profilePath: string | undefined,
): void {
  const roots = [profileRootOfManagedChromiumDir(userDataDir), profilePath].filter(
    (root): root is string => root !== undefined && root !== null,
  );
  for (const root of roots) {
    if (agentSitePolicyForProfile(root, undefined) !== undefined) {
      throw new RpcError(
        JsonRpcErrorCode.SiteModeRefused,
        `SITE_MODE_REFUSED: the browser profile at ${root} restricts sites (${SITE_MODES_KEY}), which only the Electron automation browser enforces; the real-Chromium engine cannot drive it`,
        { code: 'SITE_MODE_REFUSED', reason: 'engine-cannot-enforce' },
      );
    }
  }
}

/** Whether `webContentsId` is the instance's window or one of its popups. */
function instanceOwnsWebContents(
  instance: BrowserAutomationInstance,
  webContentsId: number,
): boolean {
  const ids = [instance.window, ...instance.childWindows]
    .filter(window => !window.isDestroyed())
    .map(window => window.webContents.id);
  return ids.includes(webContentsId);
}

/** The JSON-RPC error for a request the site modes refuse before any page exists. */
function siteModeRpcError(refusal: SiteModeRefusal): RpcError {
  return new RpcError(
    JsonRpcErrorCode.SiteModeRefused,
    `SITE_MODE_REFUSED: ${describeSiteModeRefusal(refusal)}`,
    { code: 'SITE_MODE_REFUSED', refusal },
  );
}

/**
 * Throw `SITE_MODE_REFUSED` when the policy an agent-driven instance follows
 * ({@link agentSitePolicy}) forbids `method` on `url`, before any request is
 * made (`browser.goto`, `browser.fetch`). A site pack's run also records a
 * refusal of a host outside the pack's domains as a `site_mode_refused`
 * event, so it is audited like the refusals the network layer and the
 * navigation gate make (SITE-AREQ3). Other pre-checked refusals add no event:
 * no request was made, and the profile's site modes report in `events[]`
 * only what those layers refused.
 */
function assertAgentSiteModePermits(
  instance: BrowserAutomationInstance,
  url: string,
  method: string,
): void {
  const refusal = siteModeRefusal(agentSitePolicy(instance), url, method);
  if (refusal === null) return;
  if (refusal.reason === 'outside-pack-domains') {
    const text = describeSiteModeRefusal(refusal);
    writeProtocolSafeDiagnostic(`[ah browser site-pack] ${text}`);
    instance.runEventSink?.({
      type: 'site_mode_refused',
      url: refusal.url,
      text,
      reason: refusal.reason,
      pack: refusal.pack,
    });
  }
  throw siteModeRefusedError(refusal);
}

/**
 * Report a refused top-level navigation the script has not seen yet. The
 * first one becomes the error; later ones are already in `events[]`.
 */
function throwUnreportedSiteModeRefusal(instance: BrowserAutomationInstance): void {
  const [refusal] = instance.unreportedSiteModeRefusals;
  if (refusal !== undefined) {
    instance.unreportedSiteModeRefusals = [];
    throw siteModeRefusedError(refusal);
  }
}

/**
 * Wrap every method of the `browser` global so a navigation refused by the
 * site modes outside a `goto` (a clicked link or submit button, a redirect,
 * page script) rejects the call during or after which it happened, instead
 * of passing unnoticed. A refusal that predates the call rejects it before it
 * runs; one that happens while it runs replaces its result or error.
 */
function reportSiteModeRefusals<T extends Record<string, unknown>>(
  instance: BrowserAutomationInstance,
  api: T,
): Readonly<T> {
  const wrapped: Record<string, unknown> = {};
  for (const [name, member] of Object.entries(api)) {
    if (typeof member !== 'function') {
      wrapped[name] = member;
      continue;
    }
    const method = member as (...args: unknown[]) => unknown;
    wrapped[name] = SYNC_BROWSER_METHODS.has(name)
      ? (...args: unknown[]): unknown => {
          throwUnreportedSiteModeRefusal(instance);
          const out = method(...args);
          throwUnreportedSiteModeRefusal(instance);
          return out;
        }
      : // Asynchronous, so a refusal is always a rejection the script can
        // `.catch()`, never a synchronous throw.
        async (...args: unknown[]): Promise<unknown> => {
          throwUnreportedSiteModeRefusal(instance);
          let value: unknown;
          try {
            value = await method(...args);
          } catch (error) {
            if (!isSiteModeRefusedError(error)) throwUnreportedSiteModeRefusal(instance);
            throw error;
          }
          throwUnreportedSiteModeRefusal(instance);
          return value;
        };
  }
  return Object.freeze(wrapped) as Readonly<T>;
}

/** The `browser` global's synchronous methods; every other one returns a promise. */
const SYNC_BROWSER_METHODS = new Set(['clearNetwork']);

function mapBrowserError(error: unknown): {
  code: BrowserErrorCode;
  message: string;
  refusal?: SiteModeRefusal;
} {
  if (isSiteModeRefusedError(error)) {
    return {
      code: 'SITE_MODE_REFUSED',
      message: error instanceof Error ? error.message : String(error),
      refusal: (error as { refusal?: SiteModeRefusal }).refusal,
    };
  }
  if (typeof error === 'object' && error !== null && 'code' in error) {
    const code = (error as { code?: unknown }).code;
    if (
      code === 'TIMEOUT' ||
      code === 'NAVIGATION_FAILED' ||
      code === 'SELECTOR_NOT_FOUND' ||
      code === 'EVAL_ERROR' ||
      code === 'PROFILE_NOT_READY' ||
      code === 'PROFILE_BUSY' ||
      code === 'HANDOFF_DECLINED' ||
      code === 'HANDOFF_TIMEOUT' ||
      code === 'HANDOFF_CANCELLED' ||
      code === 'HANDOFF_UNAVAILABLE' ||
      code === 'INVALID_ARGUMENT' ||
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

/** The `ah` global's host side, as the script sandbox calls it. */
interface SandboxAhApi {
  requestHumanAttention(opts: unknown): Promise<unknown>;
  reportHandoffOutcome(completed: unknown, detail?: unknown): void;
  solveCaptcha(opts: unknown): Promise<unknown>;
  /** Whether a handoff's remote view started in this run. */
  hasHandoff(): boolean;
}

/**
 * Arguments as the sandbox sends them: JSON, where an omitted argument the
 * script passed as `undefined` arrives as `null`. The host methods treat a
 * missing option as `undefined`, so a top-level `null` is read as that.
 */
function sandboxArgs(args: unknown[]): unknown[] {
  return args.map(arg => (arg === null ? undefined : arg));
}

/**
 * Run one allowlisted `browser.<method>` for a sandboxed script. `artifact`
 * bodies arrive as `{ text }` or `{ base64 }` (the sandbox has no Buffer of
 * this realm to send).
 */
function callSandboxedBrowserMethod(
  browser: Readonly<Record<string, unknown>>,
  method: string,
  rawArgs: unknown[],
): unknown {
  if (!Object.prototype.hasOwnProperty.call(SANDBOX_BROWSER_METHODS, method)) {
    throw browserError('INVALID_ARGUMENT', `browser.${method} is not part of the script API`);
  }
  const member = browser[method];
  if (typeof member !== 'function') {
    throw browserError('INVALID_ARGUMENT', `browser.${method} is not available`);
  }
  const args = sandboxArgs(rawArgs);
  if (method === 'artifact') {
    const [name, body, mimeType] = args as [unknown, unknown, unknown];
    const encoded = (typeof body === 'object' && body !== null ? body : {}) as {
      text?: unknown;
      base64?: unknown;
    };
    let bytes: Buffer;
    if (typeof encoded.base64 === 'string') bytes = Buffer.from(encoded.base64, 'base64');
    else if (typeof encoded.text === 'string') bytes = Buffer.from(encoded.text);
    else throw browserError('INVALID_ARGUMENT', 'browser.artifact: body must be a string or bytes');
    return (member as (...a: unknown[]) => unknown)(
      String(name),
      bytes,
      typeof mimeType === 'string' ? mimeType : undefined,
    );
  }
  if (method === 'evaluate' || method === 'evaluatePopup') {
    // The sandbox sends a function argument as its source text; only data
    // reaches the host.
    const valid =
      method === 'evaluate'
        ? args.length === 1 && typeof args[0] === 'string'
        : (args.length === 1 && typeof args[0] === 'string') ||
          (args.length === 2 && typeof args[0] === 'number' && typeof args[1] === 'string');
    if (!valid) {
      throw browserError('INVALID_ARGUMENT', `browser.${method}: malformed arguments`);
    }
  }
  return (member as (...a: unknown[]) => unknown)(...args);
}

/** Run one allowlisted `ah.<method>` for a sandboxed script. */
function callSandboxedAhMethod(ah: SandboxAhApi, method: string, rawArgs: unknown[]): unknown {
  if (!Object.prototype.hasOwnProperty.call(SANDBOX_AH_METHODS, method)) {
    throw browserError('INVALID_ARGUMENT', `ah.${method} is not part of the script API`);
  }
  const args = sandboxArgs(rawArgs);
  if (method === 'requestHumanAttention') return ah.requestHumanAttention(args[0]);
  if (method === 'solveCaptcha') return ah.solveCaptcha(args[0]);
  return ah.reportHandoffOutcome(args[0], args[1]);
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
 * Electron input event modifier type, taken from Electron's own typings: since
 * Electron 36 they spell the modifiers in lower case (`iskeypad`, `capslock`),
 * so a hand-written copy in the old camelCase no longer type-checks.
 * @see https://www.electronjs.org/docs/latest/api/structures/input-event
 */
type InputModifier = NonNullable<Electron.InputEvent['modifiers']>[number];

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

  // The rule lives in browser-automation/managed-session-store.ts so the
  // browser voice backend resolves the same store without Electron.
  const defaultCookieCount = readSqliteCookieRowCount(
    resolveManagedChromiumCookieDbPath(defaultProfilePath, chromiumProfilePath),
  );
  // The root store is read only when Default/ could win.
  const rootCookieCount =
    defaultCookieCount !== null && defaultCookieCount > 0
      ? readSqliteCookieRowCount(
          resolveManagedChromiumCookieDbPath(chromiumProfilePath, chromiumProfilePath),
        )
      : null;
  return chooseManagedSessionStore(defaultCookieCount, rootCookieCount) === 'default'
    ? defaultProfilePath
    : chromiumProfilePath;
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

/**
 * Prime the Electron session jar from one or more Linux Chromium cookie
 * stores, in order, and flush the session's persistent store once at the end.
 *
 * `startSession` primes from two stores when the `Default` profile is not the
 * Electron session's own store; flushing after each would write the session
 * store twice for one prime, so the flush belongs to the whole prime rather
 * than to each source store.
 */
async function primeLinuxChromiumCookiesIntoSession(
  profileSession: Session,
  cookieDbPaths: readonly string[],
): Promise<void> {
  if (typeof profileSession.cookies?.set !== 'function') {
    return;
  }

  for (const cookieDbPath of cookieDbPaths) {
    await setLinuxChromiumCookiesFromStore(profileSession, cookieDbPath);
  }

  try {
    await profileSession.cookies.flushStore();
  } catch {
    // Best effort only; the in-memory session jar is enough for verifyLogin.
  }
}

/** Set the usable cookies of one Linux Chromium cookie store into the session jar, without flushing. */
async function setLinuxChromiumCookiesFromStore(
  profileSession: Session,
  cookieDbPath: string,
): Promise<void> {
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

/** The pacing parameters of a backfill or sync request (§6.6). */
interface SyncPacingParams {
  requestSpacingMs?: number;
  throttledEarlier?: boolean;
}

/** One chat-history sync host session (see `AutomationRpcServer.syncSessions`). */
interface ChatHistorySyncHost {
  instanceId: string;
  session: SyncSession;
}

/**
 * The email in a login check's username, lowercased. It may be a bare email
 * or a label that contains one (Gemini: "Alex Example (alex.example@example.test)").
 */
function emailInLoginLabel(username: string | undefined): string | undefined {
  return username?.match(/[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}/)?.[0]?.toLowerCase();
}

/** The managed profile name of a request's `profilePath` (its last component). */
function profileNameOf(profilePath: string): string {
  return basename(resolve(profilePath));
}

/** `value` quoted for a POSIX shell when it needs it (as the CLI's `shell_quote`). */
function shellQuote(value: string): string {
  if (value !== '' && /^[A-Za-z0-9@._\-/:+=]+$/.test(value)) return value;
  return `"${value.replace(/[\\"$`]/g, c => `\\${c}`)}"`;
}

/**
 * The advice of a signed-out answer: the command that signs the swept profile
 * in again, naming it (`ah desktop login-session` and `ah browser-profiles
 * import-cookies` default to the `default` profile). `ah desktop login-session`
 * runs only on Linux; elsewhere the advice is the interactive import
 * (specs/CLI/chat-history.md, "The sign-in remedy";
 * issues/2026-10-22-backfill-sign-in-advice-omits-the-profile-and-signs-in-the-default-profile.org).
 */
export function signInAdvice(
  provider: string,
  profileName: string,
  platform: NodeJS.Platform = process.platform,
): string {
  const profile = shellQuote(profileName);
  if (platform === 'linux') {
    return `Run 'ah desktop login-session --service ${provider} --profile ${profile}' to sign in.`;
  }
  return `Run 'ah browser-profiles import-cookies --profile ${profile}' to import a signed-in session from a browser.`;
}

/** Where opening a backfill browser was when it failed (-32006 `stage`). */
type BrowserStage = 'launch' | 'attach' | 'page-load';

/**
 * The `-32006 BrowserUnavailable` answer for a failure while opening the
 * profile's browser at `stage`. A request error the host raised itself
 * (`InvalidParams`, such as an invalid profile path) is kept as it is.
 */
function browserUnavailableError(
  e: unknown,
  stage: BrowserStage,
  provider: string,
  timeoutMs: number,
): unknown {
  // A request the host refused itself (an invalid profile path, a malformed
  // or refusing siteModes block) is kept as it is: retrying cannot help.
  if (
    e instanceof RpcError &&
    (e.code === JsonRpcErrorCode.InvalidParams || e.code === JsonRpcErrorCode.SiteModeRefused)
  ) {
    return e;
  }
  const cause = e instanceof Error ? e.message : String(e);
  return new RpcError(
    JsonRpcErrorCode.BrowserUnavailable,
    `The ${provider} browser could not be ${
      stage === 'launch' ? 'started' : stage === 'attach' ? 'attached to' : 'loaded'
    } within ${Math.ceil(timeoutMs / 1000)}s (${stage}): ${cause}`,
    { stage, timeoutMs, provider },
  );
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

/**
 * The errors a failed sync request raises, mapped to the JSON-RPC answer
 * by `backfillRpcError`; exported so the host's tests can raise them.
 */
export { AccountIdUnavailableError, BackfillNotAuthenticatedError, BackfillListingError };
