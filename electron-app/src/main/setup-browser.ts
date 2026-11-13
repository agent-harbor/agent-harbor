/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The forwarding-setup window: the automation-host side of
 * `ElectronSetupBrowser` (`crates/ah-cli/src/credentials/setup_browser.rs`),
 * specified in `specs/Email-Login-Link-Forwarding.md` § 4, "Visible-window
 * browser backend".
 *
 * A setup session is ONE headed real Chromium window on the operator's
 * display, in which a Tier-1 forwarding playbook drives the mail provider's
 * settings pages while the operator watches and completes sign-in and step-up
 * prompts. The guarantees this module keeps:
 *
 * - **Always headed.** `headless: false` is the constant {@link SETUP_HEADLESS};
 *   `setupBrowserOpen` takes no headless, offscreen or browser-argument field
 *   and rejects a request that carries one.
 * - **No debugging port.** Playwright drives the browser over its pipe
 *   (`launchRealChromiumContext` refuses `--remote-debugging-port`).
 * - **Visibility proven.** {@link SetupBrowserSessions.open} returns
 *   {@link VisibilityEvidence} read from CDP `Browser.getWindowForTarget` and
 *   `document.visibilityState` after `bringToFront()`, without the Page
 *   Visibility override (restoring the window once if a check fails).
 * - **No cookie priming, no storage reads.** Nothing here imports cookies,
 *   calls `context.cookies()` / `storageState()`, evaluates `document.cookie`,
 *   takes screenshots, dumps HTML or captures network traffic. The action set
 *   is closed: `goto`, `fill`, `check`, `select`, `click`, `waitFor`, `query`,
 *   `snapshot`, `bringToFront`, `verifyVisible`, and for the Tier-2 setup
 *   agent (Email-Login-Link-Forwarding.md § 5, "Tools") `outline` (CDP
 *   `Accessibility.getFullAXTree`, element references), `readText`, `refAct`
 *   (click, Enter, check, uncheck, select or fill on a reference) and
 *   `findText` (the gate's harness-only text search). The page functions they
 *   run are fixed constants of this module, never caller-supplied script, and
 *   they run in an isolated world of the page (CDP `Page.createIsolatedWorld`)
 *   on the referenced node itself: nothing page script can see or move
 *   addresses the node, and a click or Enter is refused when its trusted
 *   event does not land on it.
 * - **Scoped reads.** `snapshot` returns the URL and the headings; `query`
 *   returns the role, accessible name, capped text and form state of the
 *   elements one locator matches, and only on a settings or dialog origin.
 * - **Navigation allowlist.** `goto` loads only the session's settings
 *   origins. A popup a settings page opens becomes the active page until it
 *   closes or the next `goto`, which closes it.
 * - **No secrets in logs.** Parameters (the inbound address travels in
 *   `fill` / `select`) are never logged, and failures carry fixed messages,
 *   never Playwright's, which can quote a typed value.
 * - **On a screen, and really headed (M23 part B, "Visible-window
 *   hardening").** The evidence carries the window's bounds, every display's
 *   work area (Electron `screen.getAllDisplays()`), the page's screen, the
 *   placement (`compositor` under Wayland, where a client cannot position its
 *   window), and CDP `Browser.getVersion`'s `product` and `userAgent`. A
 *   window off every screen is moved back once (state `normal`, then bounds
 *   centred on the primary work area); a headless browser is never repaired.
 *   Before launch the host refuses an inherited environment variable whose
 *   value asks for `--headless` (or `--remote-debugging-port`), naming the
 *   variable and never its value, and a headless-only executable. The CLI
 *   recomputes every verdict from the raw numbers and strings.
 * - **Site modes bind the agent's origins.** With `--browser-profile`, the
 *   window runs in that Agent Browser Profile, whose per-site modes
 *   (BRW-AREQ3, `siteModes` in its `metadata.json`) bind every agent-driven
 *   use of it. The playbook (or setup agent) only loads the settings origins
 *   and only acts on the settings and dialog origins, so
 *   {@link siteModeRefusalForSetup} refuses the session before the browser
 *   starts unless each of them, and the start URL, is an `agent` site there:
 *   `read-only` is refused too, because the playbook writes settings. Pages
 *   the person reaches while signing in are the person's, not the agent's,
 *   and are not restricted (specs/Browser-Automation/Browser-Command.md
 *   § Site modes, "Which paths are bound").
 * - **One test seam.** `placeWindow` moves the window, and only on a session
 *   whose settings origins are all loopback (a hermetic mock); a production
 *   session refuses it.
 *
 * The sessions live in their own table, which the other RPC methods (notably
 * `sessionEvalScript`) never see.
 *
 * @module setup-browser
 */

import { randomUUID } from 'crypto';
import { readdirSync, readFileSync, statSync } from 'fs';
import { basename, isAbsolute } from 'path';
import type { BrowserContext, CDPSession, Locator, Page } from 'playwright';
import {
  loadProfileSitePolicy,
  profileRootOfManagedChromiumDir,
  siteModeForUrl,
} from './browser-automation/site-modes';
import {
  launchRealChromiumContext,
  STEALTH_INIT_SCRIPT,
  type RealChromiumLaunch,
} from './real-chromium';

/** The setup window is always headed (module documentation). */
export const SETUP_HEADLESS = false as const;

/** The most text one {@link ElementInfo} carries, in UTF-8 bytes. */
export const MAX_ELEMENT_TEXT_BYTES = 2048;
/** The most elements one `query` reports. */
export const MAX_QUERY_ELEMENTS = 200;
/** The most headings one snapshot reports, and their longest text. */
const MAX_HEADINGS = 32;
const MAX_HEADING_CHARS = 256;
/** The longest accessible name or label a locator may carry. */
const MAX_LOCATOR_TEXT = 256;
/** How deeply a locator's `within` may nest. */
const MAX_LOCATOR_DEPTH = 4;
/** The longest value `fill` / `select` may carry. */
const MAX_VALUE_CHARS = 1024;
const DEFAULT_TIMEOUT_MS = 60_000;
/** How long a click waits for a navigation or popup to start. */
const SETTLE_MS = 500;
const POLL_MS = 200;
/** The smallest window that counts as visible. */
const MIN_VISIBLE_WIDTH = 400;
const MIN_VISIBLE_HEIGHT = 300;
/** The largest coordinate or size `placeWindow` accepts. */
const MAX_PLACE_COORDINATE = 100_000;
/**
 * Executables that only ever run headless (Chrome for Testing's headless shell
 * and Chromium's old `headless_shell`).
 */
const HEADLESS_ONLY_EXECUTABLES = ['chrome-headless-shell', 'headless_shell'];
/** The marker Chromium's headless mode puts in its product and user agent. */
const HEADLESS_MARKER = 'HeadlessChrome';

/**
 * The ARIA roles a locator may name (mirrors `LOCATOR_ROLES` in
 * `crates/ah-credentials/src/forwarding_setup/html.rs`).
 */
export const SETUP_LOCATOR_ROLES = [
  'button',
  'link',
  'textbox',
  'radio',
  'checkbox',
  'combobox',
  'option',
  'region',
  'heading',
  'dialog',
  'row',
  'cell',
  'listitem',
  'group',
  'switch',
  'list',
] as const;
type SetupRole = (typeof SETUP_LOCATOR_ROLES)[number];

/** The actions `setupBrowserAct` performs; nothing else is answered. */
export const SETUP_ACTIONS = [
  'goto',
  'fill',
  'check',
  'select',
  'click',
  'press',
  'waitFor',
  'query',
  'snapshot',
  'bringToFront',
  'verifyVisible',
  'placeWindow',
  'outline',
  'readText',
  'refAct',
  'findText',
] as const;
export type SetupAction = (typeof SETUP_ACTIONS)[number];

const OPEN_KEYS = new Set([
  'executablePath',
  'userDataDir',
  'settingsOrigins',
  'dialogOrigins',
  'startUrl',
  'timeoutMs',
]);
/** Fields a hidden or argument-injected launch would need; named in the refusal. */
const HIDING_KEYS = new Set(['headless', 'headed', 'offscreen', 'args', 'ignoreDefaultArgs']);
const ACT_KEYS = new Set([
  'sessionId',
  'action',
  'url',
  'locator',
  'value',
  'key',
  'bounds',
  'timeoutMs',
  'ref',
  'refAction',
  'needle',
]);

/**
 * Tier 2 (Email-Login-Link-Forwarding.md § 5, "Tools"): the bounds of an
 * accessibility outline, mirroring `crates/ah-credentials/src/forwarding_setup/outline.rs`.
 */
export const MAX_OUTLINE_ELEMENTS = 400;
export const MAX_OUTLINE_BYTES = 48 * 1024;
export const MAX_OUTLINE_NAME_CHARS = 120;
export const MAX_OUTLINE_OPTIONS = 50;
export const MAX_READ_TEXT_BYTES = 2048;
export const MAX_FOUND_TEXTS = 50;
const MAX_NEEDLE_CHARS = 256;
/** The roles an outline lists (landmarks, record containers, headings, controls). */
export const OUTLINE_ROLES = [
  'button',
  'link',
  'textbox',
  'searchbox',
  'checkbox',
  'radio',
  'combobox',
  'listbox',
  'switch',
  'menuitem',
  'menuitemcheckbox',
  'menuitemradio',
  'tab',
  'spinbutton',
  'slider',
  'heading',
  'main',
  'navigation',
  'region',
  'form',
  'banner',
  'contentinfo',
  'complementary',
  'search',
  'dialog',
  'alertdialog',
  'row',
  'listitem',
  'group',
] as const;
/** Roles whose DOM node the outline reads form details of. */
const FORM_DETAIL_ROLES = new Set(['textbox', 'searchbox', 'combobox', 'listbox', 'spinbutton']);
/** Record containers, named by their text when they have no accessible name. */
const RECORD_ROLES = new Set(['row', 'listitem', 'group']);
/** The actions `refAct` performs on a referenced element. */
export const SETUP_REF_ACTIONS = ['click', 'press', 'check', 'uncheck', 'select', 'fill'] as const;
export type SetupRefAction = (typeof SETUP_REF_ACTIONS)[number];
/**
 * The keys `press` sends. Enter alone: Outlook on the web's rule pickers add
 * a typed value with it, and nothing else the playbooks do needs a key.
 */
export const SETUP_PRESS_KEYS = ['Enter'] as const;
export type SetupPressKey = (typeof SETUP_PRESS_KEYS)[number];

/** Why a setup call failed; the host maps it to a JSON-RPC error. */
export type SetupBrowserErrorKind =
  | 'invalid-params'
  | 'session-not-found'
  | 'not-found'
  | 'ambiguous'
  | 'wrong-element'
  | 'refused'
  | 'navigation'
  | 'window-closed'
  | 'too-many'
  | 'window-not-visible'
  | 'stale-reference'
  | 'site-mode-refused';

/** A failed setup call. Its message is fixed text: never a parameter value. */
export class SetupBrowserFailure extends Error {
  readonly kind: SetupBrowserErrorKind;

  constructor(kind: SetupBrowserErrorKind, message: string) {
    super(message);
    this.name = 'SetupBrowserFailure';
    this.kind = kind;
    Object.setPrototypeOf(this, SetupBrowserFailure.prototype);
  }
}

/** A locator as it travels from the CLI (`Locator::wire` in Rust). */
export interface WireLocator {
  role?: SetupRole;
  name?: string;
  label?: string;
  within?: WireLocator;
}

/** A rectangle in device-independent pixels. */
export interface WindowRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** What a setup window proved about itself (raw data; the CLI decides). */
export interface VisibilityEvidence {
  headed: boolean;
  windowState: string;
  width: number;
  height: number;
  visibilityState: string;
  restoreAttempted: boolean;
  bounds: WindowRect | null;
  workAreas: WindowRect[];
  pageScreen: WindowRect | null;
  placement: 'global' | 'compositor';
  moved: boolean;
  onScreen: boolean;
  product: string | null;
  userAgent: string | null;
}

/** The displays, as Electron's `screen` module reports them. */
export interface ScreenSource {
  getAllDisplays(): Array<{ workArea: { x: number; y: number; width: number; height: number } }>;
  getPrimaryDisplay(): { workArea: { x: number; y: number; width: number; height: number } };
}

/** The active page as the CLI may see it. */
export interface SetupPageSnapshot {
  url: string;
  headings: string[];
}

/** One option of a select. */
export interface SetupElementOption {
  value: string;
  label: string;
  selected: boolean;
}

/** What `query` reports for one matched element. */
export interface SetupElementInfo {
  role: string;
  name: string;
  text: string;
  textTruncated: boolean;
  value: string | null;
  checked: boolean | null;
  disabled: boolean;
  options: SetupElementOption[];
}

/** A validated `setupBrowserOpen` request. */
export interface SetupOpenRequest {
  executablePath: string;
  userDataDir: string;
  settingsOrigins: string[];
  dialogOrigins: string[];
  startUrl: string;
  timeoutMs: number;
}

/** A validated `setupBrowserAct` request. */
export interface SetupActRequest {
  sessionId: string;
  action: SetupAction;
  url?: string;
  locator?: WireLocator;
  value?: string;
  key?: SetupPressKey;
  bounds?: WindowRect;
  timeoutMs: number;
  /** Tier 2: the element reference (`e<N>`) of the latest outline. */
  ref?: string;
  /** Tier 2: what `refAct` does. */
  refAction?: SetupRefAction;
  /** Tier 2: the text `findText` searches for (never logged). */
  needle?: string;
}

function invalid(message: string): SetupBrowserFailure {
  return new SetupBrowserFailure('invalid-params', message);
}

function asRecord(params: unknown, method: string): Record<string, unknown> {
  if (typeof params !== 'object' || params === null || Array.isArray(params)) {
    throw invalid(`${method} params must be an object`);
  }
  return params as Record<string, unknown>;
}

function rejectUnknownKeys(
  obj: Record<string, unknown>,
  allowed: Set<string>,
  method: string,
): void {
  for (const key of Object.keys(obj)) {
    if (HIDING_KEYS.has(key)) {
      throw invalid(
        `${method} does not take "${key}": the setup window is always a headed browser with its own arguments`,
      );
    }
    if (!allowed.has(key)) {
      throw invalid(`${method} does not take "${key}"`);
    }
  }
}

function timeoutOf(value: unknown): number {
  if (value === undefined) {
    return DEFAULT_TIMEOUT_MS;
  }
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 100 || value > 600_000) {
    throw invalid('timeoutMs must be an integer between 100 and 600000');
  }
  return value;
}

function isLoopbackHost(hostname: string): boolean {
  return hostname === '127.0.0.1' || hostname === 'localhost' || hostname === '[::1]';
}

/**
 * An origin the session may use: `https://host[:port]`, or `http://` on a
 * loopback host (the hermetic mocks).
 */
function validOrigin(value: unknown, what: string): string {
  if (typeof value !== 'string') {
    throw invalid(`${what} must be origins`);
  }
  let parsed: URL;
  try {
    parsed = new URL(value);
  } catch {
    throw invalid(`${what} must be origins`);
  }
  const secure = parsed.protocol === 'https:';
  const loopback = parsed.protocol === 'http:' && isLoopbackHost(parsed.hostname);
  if ((!secure && !loopback) || parsed.origin !== value) {
    throw invalid(`${what} must be https origins (or loopback http origins)`);
  }
  return parsed.origin;
}

function originList(value: unknown, what: string, allowEmpty: boolean): string[] {
  if (!Array.isArray(value) || value.length > 8 || (!allowEmpty && value.length === 0)) {
    throw invalid(`${what} must be a list of at most 8 origins`);
  }
  return value.map(origin => validOrigin(origin, what));
}

function absoluteExisting(value: unknown, what: string, kind: 'file' | 'directory'): string {
  if (typeof value !== 'string' || !isAbsolute(value)) {
    throw invalid(`${what} must be an absolute path`);
  }
  let ok = false;
  try {
    const stats = statSync(value);
    ok = kind === 'file' ? stats.isFile() : stats.isDirectory();
  } catch {
    ok = false;
  }
  if (!ok) {
    throw invalid(`${what} must be an existing ${kind}`);
  }
  return value;
}

/** The origin of `url`, or `null` when it has none. */
function originOf(url: string): string | null {
  try {
    const origin = new URL(url).origin;
    return origin === 'null' ? null : origin;
  } catch {
    return null;
  }
}

/** Validate `setupBrowserOpen` parameters (module documentation). */
export function validateSetupOpen(params: unknown): SetupOpenRequest {
  const obj = asRecord(params, 'setupBrowserOpen');
  rejectUnknownKeys(obj, OPEN_KEYS, 'setupBrowserOpen');
  const settingsOrigins = originList(obj.settingsOrigins, 'settingsOrigins', false);
  const dialogOrigins = originList(obj.dialogOrigins ?? [], 'dialogOrigins', true);
  if (typeof obj.startUrl !== 'string' || !settingsOrigins.includes(originOf(obj.startUrl) ?? '')) {
    throw invalid('startUrl must be on one of the settings origins');
  }
  return {
    executablePath: absoluteExisting(obj.executablePath, 'executablePath', 'file'),
    userDataDir: absoluteExisting(obj.userDataDir, 'userDataDir', 'directory'),
    settingsOrigins,
    dialogOrigins,
    startUrl: obj.startUrl,
    timeoutMs: timeoutOf(obj.timeoutMs),
  };
}

/**
 * Why the profile's site modes refuse a setup session, or `null` when they
 * allow it (module documentation, "Site modes bind the agent's origins").
 * A throw-away profile (no `<profile>/browsers/chromium` user-data
 * directory) has no modes. A malformed `siteModes` block refuses the
 * session: a typo never lifts a restriction.
 */
export function siteModeRefusalForSetup(request: SetupOpenRequest): SetupBrowserFailure | null {
  const profileRoot = profileRootOfManagedChromiumDir(request.userDataDir);
  if (profileRoot === null) {
    return null;
  }
  let policy;
  try {
    policy = loadProfileSitePolicy(profileRoot);
  } catch {
    return new SetupBrowserFailure(
      'invalid-params',
      'the browser profile has an invalid siteModes block in its metadata.json; agent-driven sessions will not open this profile until it is fixed',
    );
  }
  if (policy === undefined) {
    return null;
  }
  const urls = [request.startUrl, ...request.settingsOrigins, ...request.dialogOrigins];
  for (const url of urls) {
    const matched = siteModeForUrl(policy, url);
    if (matched !== null && matched.mode !== 'agent') {
      const host = new URL(url).hostname;
      return new SetupBrowserFailure(
        'site-mode-refused',
        `SITE_MODE_REFUSED: ${host} is ${matched.mode} in this browser profile's site modes; the setup playbook acts there, so it needs the agent mode`,
      );
    }
  }
  return null;
}

/** Parse a wire locator, refusing anything outside its small grammar. */
export function parseWireLocator(value: unknown, depth = 0): WireLocator {
  if (depth >= MAX_LOCATOR_DEPTH) {
    throw invalid('the locator nests too deeply');
  }
  const obj = asRecord(value, 'locator');
  for (const key of Object.keys(obj)) {
    if (!['role', 'name', 'label', 'within'].includes(key)) {
      throw invalid(`a locator does not take "${key}"`);
    }
  }
  const text = (field: unknown, what: string): string => {
    if (typeof field !== 'string' || field.trim() === '' || field.length > MAX_LOCATOR_TEXT) {
      throw invalid(`the locator ${what} must be a short non-empty string`);
    }
    return field;
  };
  const locator: WireLocator = {};
  if (obj.role !== undefined && obj.label !== undefined) {
    throw invalid('a locator names a role or a label, not both');
  }
  if (obj.role !== undefined) {
    if (
      typeof obj.role !== 'string' ||
      !(SETUP_LOCATOR_ROLES as readonly string[]).includes(obj.role)
    ) {
      throw invalid('the locator role is not one the setup window answers');
    }
    locator.role = obj.role as SetupRole;
    if (obj.name !== undefined) {
      locator.name = text(obj.name, 'name');
    }
  } else if (obj.label !== undefined) {
    if (obj.name !== undefined) {
      throw invalid('a label locator has no name');
    }
    locator.label = text(obj.label, 'label');
  } else {
    throw invalid('a locator names a role or a label');
  }
  if (obj.within !== undefined) {
    locator.within = parseWireLocator(obj.within, depth + 1);
  }
  return locator;
}

/** Validate `setupBrowserAct` parameters. */
export function validateSetupAct(params: unknown): SetupActRequest {
  const obj = asRecord(params, 'setupBrowserAct');
  rejectUnknownKeys(obj, ACT_KEYS, 'setupBrowserAct');
  if (typeof obj.sessionId !== 'string' || obj.sessionId === '') {
    throw invalid('sessionId must be a string');
  }
  if (
    typeof obj.action !== 'string' ||
    !(SETUP_ACTIONS as readonly string[]).includes(obj.action)
  ) {
    throw invalid('the setup window does not perform this action');
  }
  const action = obj.action as SetupAction;
  const request: SetupActRequest = {
    sessionId: obj.sessionId,
    action,
    timeoutMs: timeoutOf(obj.timeoutMs),
  };
  if (action === 'goto') {
    if (typeof obj.url !== 'string') {
      throw invalid('goto needs a url');
    }
    request.url = obj.url;
  }
  if (['fill', 'check', 'select', 'click', 'press', 'waitFor', 'query'].includes(action)) {
    request.locator = parseWireLocator(obj.locator);
  } else if (obj.locator !== undefined) {
    throw invalid('only locator actions take a locator');
  }
  if (action === 'readText' || action === 'refAct') {
    if (typeof obj.ref !== 'string' || !/^e[0-9]{1,4}$/.test(obj.ref)) {
      throw invalid(`${action} needs an element reference of the latest outline`);
    }
    request.ref = obj.ref;
  } else if (obj.ref !== undefined) {
    throw invalid('only readText and refAct take a ref');
  }
  if (action === 'refAct') {
    if (
      typeof obj.refAction !== 'string' ||
      !(SETUP_REF_ACTIONS as readonly string[]).includes(obj.refAction)
    ) {
      throw invalid('refAct performs click, press, check, uncheck, select or fill only');
    }
    request.refAction = obj.refAction as SetupRefAction;
    if (request.refAction === 'fill' || request.refAction === 'select') {
      if (typeof obj.value !== 'string' || obj.value.length > MAX_VALUE_CHARS) {
        throw invalid(`refAct ${request.refAction} needs a short value`);
      }
      request.value = obj.value;
    } else if (obj.value !== undefined) {
      throw invalid(`refAct ${request.refAction} takes no value`);
    }
  } else if (obj.refAction !== undefined) {
    throw invalid('only refAct takes a refAction');
  }
  if (action === 'findText') {
    if (
      typeof obj.needle !== 'string' ||
      obj.needle.trim() === '' ||
      obj.needle.length > MAX_NEEDLE_CHARS
    ) {
      throw invalid('findText needs a short non-empty needle');
    }
    request.needle = obj.needle;
  } else if (obj.needle !== undefined) {
    throw invalid('only findText takes a needle');
  }
  if (action === 'fill' || action === 'select') {
    if (typeof obj.value !== 'string' || obj.value.length > MAX_VALUE_CHARS) {
      throw invalid(`${action} needs a short value`);
    }
    request.value = obj.value;
  }
  if (action === 'press') {
    if (typeof obj.key !== 'string' || !(SETUP_PRESS_KEYS as readonly string[]).includes(obj.key)) {
      throw invalid('press sends Enter only');
    }
    request.key = obj.key as SetupPressKey;
  } else if (obj.key !== undefined) {
    throw invalid('only press takes a key');
  }
  if (action === 'placeWindow') {
    const bounds = asRecord(obj.bounds, 'placeWindow bounds');
    const coordinate = (field: unknown, min: number): number => {
      if (
        typeof field !== 'number' ||
        !Number.isInteger(field) ||
        field < min ||
        field > MAX_PLACE_COORDINATE
      ) {
        throw invalid('placeWindow needs integer bounds');
      }
      return field;
    };
    for (const key of Object.keys(bounds)) {
      if (!['left', 'top', 'width', 'height'].includes(key)) {
        throw invalid(`placeWindow bounds do not take "${key}"`);
      }
    }
    request.bounds = {
      left: coordinate(bounds.left, -MAX_PLACE_COORDINATE),
      top: coordinate(bounds.top, -MAX_PLACE_COORDINATE),
      width: coordinate(bounds.width, 100),
      height: coordinate(bounds.height, 100),
    };
  }
  return request;
}

/** The width and height of the intersection of `a` and `b`. */
function overlap(a: WindowRect, b: WindowRect): { width: number; height: number } {
  const width = Math.min(a.left + a.width, b.left + b.width) - Math.max(a.left, b.left);
  const height = Math.min(a.top + a.height, b.top + b.height) - Math.max(a.top, b.top);
  return { width: Math.max(0, width), height: Math.max(0, height) };
}

/** The screens the window must overlap: the work areas, else the page's screen. */
function screensOf(evidence: VisibilityEvidence): WindowRect[] {
  if (evidence.workAreas.length > 0) {
    return evidence.workAreas;
  }
  return evidence.pageScreen ? [evidence.pageScreen] : [];
}

/**
 * The on-screen rule: a globally placed window overlaps one screen by at least
 * 400 x 300; a compositor-placed one passes.
 */
export function isOnScreen(evidence: VisibilityEvidence): boolean {
  if (evidence.placement === 'compositor') {
    return true;
  }
  const bounds = evidence.bounds;
  if (!bounds) {
    return false;
  }
  return screensOf(evidence).some(screen => {
    const { width, height } = overlap(bounds, screen);
    return width >= MIN_VISIBLE_WIDTH && height >= MIN_VISIBLE_HEIGHT;
  });
}

/** Whether `evidence` passes every check of the spec. */
export function isVisibleEvidence(evidence: VisibilityEvidence): boolean {
  return (
    evidence.headed &&
    ['normal', 'maximized', 'fullscreen'].includes(evidence.windowState) &&
    evidence.width >= MIN_VISIBLE_WIDTH &&
    evidence.height >= MIN_VISIBLE_HEIGHT &&
    evidence.visibilityState === 'visible' &&
    isOnScreen(evidence)
  );
}

/**
 * The pre-launch headed check: the first variable of `env` whose value asks
 * for a headless browser or a debugging port, or a headless-only
 * executable. The refusal names the variable, never its value.
 */
export function prelaunchRefusal(
  env: NodeJS.ProcessEnv,
  executablePath: string,
): SetupBrowserFailure | null {
  const executable = basename(executablePath)
    .toLowerCase()
    .replace(/\.exe$/, '');
  if (HEADLESS_ONLY_EXECUTABLES.includes(executable)) {
    return new SetupBrowserFailure(
      'window-not-visible',
      'the browser executable is a headless-only build; install a desktop Chromium-family browser',
    );
  }
  for (const name of Object.keys(env).sort()) {
    const value = (env[name] ?? '').toLowerCase();
    if (value.includes('--headless')) {
      return new SetupBrowserFailure(
        'window-not-visible',
        `the environment variable ${name} asks for a headless browser; unset it to set up forwarding in a window you can see`,
      );
    }
    if (value.includes('--remote-debugging-port') || value.includes('--remote-debugging-address')) {
      return new SetupBrowserFailure(
        'refused',
        `the environment variable ${name} asks for a remote-debugging port, which a setup window never opens`,
      );
    }
  }
  return null;
}

/**
 * The command line of the browser process using `userDataDir` on Linux (the
 * main process: no `--type=`), read from /proc, or `null` when it cannot be
 * found. Playwright does not report a persistent context's process id.
 */
export function findBrowserCmdline(userDataDir: string): string[] | null {
  if (process.platform !== 'linux') {
    return null;
  }
  let entries: string[];
  try {
    entries = readdirSync('/proc');
  } catch {
    return null;
  }
  const needle = `--user-data-dir=${userDataDir}`;
  for (const entry of entries) {
    if (!/^\d+$/.test(entry)) continue;
    let args: string[];
    try {
      args = readFileSync(`/proc/${entry}/cmdline`, 'utf8').split('\0');
    } catch {
      continue;
    }
    if (args.includes(needle) && !args.some(arg => arg.startsWith('--type='))) {
      return args;
    }
  }
  return null;
}

/**
 * What `query` reads from each matched element, in the page. A fixed,
 * self-contained function (serialized by Playwright's `evaluateAll`): the
 * setup window never runs caller-supplied script. The role and name are a
 * summary for the CLI; matching itself is Playwright's `getByRole`.
 */
const ELEMENT_INFO_SCRIPT = (
  elements: Element[],
  limits: { maxBytes: number; maxElements: number },
): SetupElementInfo[] => {
  const norm = (value: string | null | undefined): string =>
    (value ?? '').replace(/\s+/g, ' ').trim();
  const encoder = new TextEncoder();
  const cap = (value: string): { text: string; truncated: boolean } => {
    if (encoder.encode(value).length <= limits.maxBytes) {
      return { text: value, truncated: false };
    }
    let text = value.slice(0, limits.maxBytes);
    while (encoder.encode(text).length > limits.maxBytes) {
      text = text.slice(0, -1);
    }
    return { text, truncated: true };
  };
  const implicitRole = (el: Element): string => {
    const tag = el.tagName.toLowerCase();
    const type = (el.getAttribute('type') ?? 'text').toLowerCase();
    if (tag === 'a' && el.hasAttribute('href')) return 'link';
    if (tag === 'button') return 'button';
    if (tag === 'input') {
      if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button';
      if (type === 'checkbox' || type === 'radio') return type;
      if (['text', 'email', 'tel', 'url', ''].includes(type)) return 'textbox';
      return '';
    }
    if (tag === 'textarea') return 'textbox';
    if (tag === 'select') return 'combobox';
    if (tag === 'option') return 'option';
    if (/^h[1-6]$/.test(tag)) return 'heading';
    if (tag === 'ul' || tag === 'ol') return 'list';
    if (tag === 'section') return 'region';
    if (tag === 'dialog') return 'dialog';
    if (tag === 'tr') return 'row';
    if (tag === 'td') return 'cell';
    if (tag === 'li') return 'listitem';
    if (tag === 'fieldset') return 'group';
    return '';
  };
  const nameOf = (el: Element): string => {
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const text = labelledBy
        .split(/\s+/)
        .map(id => norm(document.getElementById(id)?.textContent))
        .join(' ');
      if (norm(text)) return norm(text);
    }
    const ariaLabel = norm(el.getAttribute('aria-label'));
    if (ariaLabel) return ariaLabel;
    const labels = (el as HTMLInputElement).labels;
    if (labels && labels.length > 0) return norm(labels[0].textContent);
    if (el.tagName.toLowerCase() === 'input') {
      const value = norm((el as HTMLInputElement).value);
      if (value) return value;
    }
    return norm(el.textContent);
  };
  return elements.slice(0, limits.maxElements).map(el => {
    const tag = el.tagName.toLowerCase();
    const type = (el.getAttribute('type') ?? '').toLowerCase();
    // The rendered text (`innerText`), as a person reads it: table cells and
    // blocks stay separated, and hidden text is left out. Falls back to
    // `textContent` for an element that is not an HTMLElement.
    const rendered = (el as HTMLElement).innerText;
    const { text, truncated } = cap(norm(typeof rendered === 'string' ? rendered : el.textContent));
    const formControl = tag === 'input' || tag === 'textarea' || tag === 'select';
    const select = tag === 'select' ? (el as HTMLSelectElement) : null;
    return {
      role: norm(el.getAttribute('role')) || implicitRole(el),
      name: cap(nameOf(el)).text,
      text,
      textTruncated: truncated,
      value: formControl ? String((el as HTMLInputElement).value) : null,
      checked:
        tag === 'input' && (type === 'checkbox' || type === 'radio')
          ? (el as HTMLInputElement).checked
          : null,
      disabled: Boolean((el as HTMLInputElement).disabled),
      options: select
        ? Array.from(select.options).map(option => ({
            value: option.value,
            label: norm(option.label || option.text),
            selected: option.selected,
          }))
        : [],
    };
  });
};

/** One element of a Tier-2 outline (`OutlineElement` in Rust). */
export interface SetupOutlineElement {
  reference: string;
  role: string;
  name: string;
  value?: string;
  checked?: boolean;
  selected?: boolean;
  expanded?: boolean;
  disabled: boolean;
  options: SetupElementOption[];
  inputType?: string;
  autocomplete?: string;
}

/** A Tier-2 outline (`Outline` in Rust). */
export interface SetupOutline {
  url: string;
  headings: string[];
  elements: SetupOutlineElement[];
  truncated: boolean;
}

/** The part of a CDP `Accessibility.AXNode` the outline reads. */
interface AxNode {
  ignored?: boolean;
  role?: { value?: unknown };
  name?: { value?: unknown };
  properties?: Array<{ name: string; value?: { value?: unknown } }>;
  backendDOMNodeId?: number;
}

/** What {@link CONTROL_DETAILS_FUNCTION} returns. */
interface ControlDetails {
  inputType: string | null;
  autocomplete: string | null;
  value: string | null;
  options: SetupElementOption[];
}

/** An AX boolean property (`checked` may be `mixed`, which is neither). */
function axBool(node: AxNode, name: string): boolean | undefined {
  const value = node.properties?.find(property => property.name === name)?.value?.value;
  if (value === true || value === 'true') return true;
  if (value === false || value === 'false') return false;
  return undefined;
}

function normalizeText(value: string): string {
  return value.replace(/\s+/g, ' ').trim();
}

/** `value` cut to at most `maxBytes` UTF-8 bytes, and whether it was cut. */
function capBytes(value: string, maxBytes: number): { text: string; truncated: boolean } {
  if (Buffer.byteLength(value, 'utf8') <= maxBytes) {
    return { text: value, truncated: false };
  }
  let text = value.slice(0, maxBytes);
  while (Buffer.byteLength(text, 'utf8') > maxBytes) {
    text = text.slice(0, -1);
  }
  return { text, truncated: true };
}

/**
 * Fixed functions the host calls on a referenced DOM node with CDP
 * `Runtime.callFunctionOn` (https://chromedevtools.github.io/devtools-protocol/tot/Runtime/#method-callFunctionOn).
 * They are constants of this module: the setup window never runs
 * caller-supplied script. A password's value is never read.
 */
const CONTROL_DETAILS_FUNCTION = `function (maxOptions) {
  const tag = (this.tagName || '').toLowerCase();
  const type = tag === 'input' ? String(this.getAttribute('type') || 'text').toLowerCase() : null;
  const autocompleteRaw = this.getAttribute ? this.getAttribute('autocomplete') : null;
  let value = null;
  const valueless = ['password', 'checkbox', 'radio', 'submit', 'button', 'reset', 'image', 'hidden'];
  if (tag === 'input' && !valueless.includes(type)) value = String(this.value ?? '');
  if (tag === 'textarea') value = String(this.value ?? '');
  let options = [];
  if (tag === 'select') {
    options = Array.from(this.options).slice(0, maxOptions).map(o => ({
      value: o.value,
      label: String(o.label || o.text || '').replace(/\\s+/g, ' ').trim(),
      selected: o.selected,
    }));
    const chosen = Array.from(this.options).find(o => o.selected);
    value = chosen ? chosen.value : null;
  }
  return {
    inputType: type,
    autocomplete: autocompleteRaw ? autocompleteRaw.trim().toLowerCase() : null,
    value,
    options,
  };
}`;

/** The rendered text of a node (`innerText`, else `textContent`). */
const READ_TEXT_FUNCTION = `function () {
  const rendered = this.innerText;
  return typeof rendered === 'string' ? rendered : String(this.textContent || '');
}`;

/**
 * What {@link REF_ACT_FUNCTION} answers: the action is done, or the host must
 * send one trusted click at `click` (or press Enter) while the interceptor
 * installed under the call's token watches where it lands, or it failed.
 * `notReady` failures (hidden, covered, disabled, detached) are retried until
 * the action's timeout.
 */
interface RefActPrepared {
  done?: boolean;
  click?: { x: number; y: number };
  key?: boolean;
  error?: 'stale-reference' | 'wrong-element';
  notReady?: boolean;
  message?: string;
}

/**
 * Tier 2 `refAct` (Email-Login-Link-Forwarding.md § 5, "Tools"), run with CDP
 * `Runtime.callFunctionOn` on the referenced node itself, resolved in an
 * isolated world the host created for the call (CDP `Page.createIsolatedWorld`,
 * https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-createIsolatedWorld).
 * Nothing addresses the node through page-visible state: an earlier design
 * marked it with an attribute for a Playwright locator, and a page script
 * watching mutations could move that mark onto another element between the
 * mark and the click, so an action the operator approved for one control would
 * have landed on another. The isolated world's built-ins are not the page's,
 * so page script cannot redefine what this function calls either.
 *
 * - `fill` and `select` set the value through the native setter and dispatch
 *   `input` and `change` (bubbling), as a typing user's browser does; they
 *   cannot land elsewhere.
 * - `check` / `uncheck` are done when the control is already in that state,
 *   else they continue as a click (then the host re-reads the state).
 * - `click` scrolls the node into view, requires it to be the topmost element
 *   at its centre (or a label of it), and installs capture-phase listeners on
 *   `window` under `token`: a trusted `pointerdown` / `mousedown` whose path
 *   does not contain the node (or a label of it) is cancelled with the rest of
 *   that click, and recorded, so a click redirected by a page change between
 *   the check and the event is refused (the same hit-target rule Playwright
 *   applies to its own clicks).
 * - `press` focuses the node and installs the same guard for the trusted
 *   Enter key events.
 */
const REF_ACT_FUNCTION = `function (action, value, token) {
  const el = this;
  if (!el || !el.isConnected) {
    return { error: 'stale-reference', message: 'the referenced element is gone' };
  }
  const tag = (el.tagName || '').toLowerCase();
  const type = tag === 'input' ? String(el.getAttribute('type') || 'text').toLowerCase() : '';
  const disabled =
    el.disabled === true || (el.getAttribute && el.getAttribute('aria-disabled') === 'true');
  const labels = el.labels ? Array.from(el.labels) : [];
  const owns = node => node === el || labels.includes(node);
  const notReady = message => ({ notReady: true, message });
  const wrong = message => ({ error: 'wrong-element', message });
  const fire = () => {
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };
  if (action === 'fill') {
    const valueless = ['password', 'checkbox', 'radio', 'submit', 'button', 'reset', 'image', 'hidden', 'file'];
    const textual = (tag === 'input' && !valueless.includes(type)) || tag === 'textarea';
    if (!textual) return wrong('the element does not take text');
    if (disabled || el.readOnly) return notReady('the element is disabled or read-only');
    const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    el.focus({ preventScroll: true });
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
    fire();
    return { done: true };
  }
  if (action === 'select') {
    if (tag !== 'select') return wrong('the option could not be selected');
    if (disabled) return notReady('the element is disabled');
    const option = Array.from(el.options).find(o => o.value === value && !o.disabled);
    if (!option) return wrong('the option could not be selected');
    option.selected = true;
    fire();
    return { done: true };
  }
  if (action === 'check' || action === 'uncheck') {
    const want = action === 'check';
    let state;
    if (tag === 'input' && (type === 'checkbox' || type === 'radio')) {
      state = el.checked;
      if (type === 'radio' && !want) return wrong('the element cannot be unchecked');
    } else if (['checkbox', 'switch', 'radio', 'menuitemcheckbox', 'menuitemradio'].includes(el.getAttribute('role'))) {
      state = el.getAttribute('aria-checked') === 'true';
    } else {
      return wrong('the element cannot be checked');
    }
    if (state === want) return { done: true };
  } else if (action !== 'click' && action !== 'press') {
    return wrong('unknown action');
  }
  if (disabled) return notReady('the element is disabled');
  let point = null;
  if (action === 'press') {
    el.focus();
    const root = el.getRootNode();
    if (root.activeElement !== el) return notReady('the element cannot take the focus');
  } else {
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const visible = node => {
      const r = node.getBoundingClientRect();
      return r.width >= 1 && r.height >= 1 && (!node.checkVisibility || node.checkVisibility());
    };
    const box = [el, ...labels].find(visible);
    if (!box) return notReady('the element is not visible');
    const r = box.getBoundingClientRect();
    const x = r.left + r.width / 2;
    const y = r.top + r.height / 2;
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    let lands = false;
    for (let node = hit; node; node = node.parentNode || node.host) {
      if (owns(node)) { lands = true; break; }
    }
    if (!lands) return notReady('another element covers the element');
    point = { x, y };
  }
  const types = action === 'press'
    ? ['keydown', 'keypress', 'keyup']
    : ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click'];
  const first = action === 'press' ? 'keydown' : null;
  const state = { hit: false, blocked: false };
  const guard = event => {
    if (!event.isTrusted) return;
    const starts = first ? event.type === first : event.type === 'pointerdown' || event.type === 'mousedown';
    if (starts && !state.blocked) {
      if (event.composedPath().some(owns)) {
        state.hit = true;
        return;
      }
      state.blocked = true;
    }
    if (state.blocked) {
      event.preventDefault();
      event.stopImmediatePropagation();
    }
  };
  for (const t of types) window.addEventListener(t, guard, true);
  globalThis[token] = {
    state,
    remove: () => { for (const t of types) window.removeEventListener(t, guard, true); },
  };
  return action === 'press' ? { key: true } : { click: point };
}`;

/** The checked state of a checkable node (after a `check` / `uncheck` click). */
const CHECKED_STATE_FUNCTION = `function () {
  const tag = (this.tagName || '').toLowerCase();
  if (tag === 'input') return this.checked === true;
  return this.getAttribute('aria-checked') === 'true';
}`;

/** How often `refAct` re-tries an element that is not ready yet. */
const REF_ACT_RETRY_MS = 100;

/** The fixed failure message of a `refAct` (never a parameter value). */
function refActFailure(action: SetupRefAction): string {
  switch (action) {
    case 'click':
      return 'the element could not be clicked';
    case 'press':
      return 'Enter could not be pressed there';
    case 'check':
      return 'the element cannot be checked';
    case 'uncheck':
      return 'the element cannot be unchecked';
    case 'select':
      return 'the option could not be selected';
    case 'fill':
      return 'the element does not take text';
  }
}

/**
 * Tier 2, harness only (never sent to the model): the record containers
 * whose page text — not form-control values or options — contains the needle
 * (`SetupBrowser::find_text` in Rust). A fixed, self-contained function.
 */
const FIND_TEXT_SCRIPT = (args: {
  needle: string;
  maxBytes: number;
  maxHits: number;
}): Array<{ role: string; text: string; truncated: boolean }> => {
  const needle = args.needle.toLowerCase();
  const encoder = new TextEncoder();
  const cap = (value: string): { text: string; truncated: boolean } => {
    if (encoder.encode(value).length <= args.maxBytes) return { text: value, truncated: false };
    let text = value.slice(0, args.maxBytes);
    while (encoder.encode(text).length > args.maxBytes) text = text.slice(0, -1);
    return { text, truncated: true };
  };
  const containerSelector =
    'tr, li, fieldset, article, dialog, [role="row"], [role="listitem"], [role="group"], ' +
    '[role="article"], [role="dialog"], [role="region"], section[aria-label], section[aria-labelledby]';
  const roleOf = (el: Element): string => {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    const tag = el.tagName.toLowerCase();
    if (tag === 'tr') return 'row';
    if (tag === 'li') return 'listitem';
    if (tag === 'fieldset') return 'group';
    if (tag === 'section') return 'region';
    return tag === 'dialog' ? 'dialog' : '';
  };
  const out: Array<{ role: string; text: string; truncated: boolean }> = [];
  const seen = new Set<Element>();
  const root = document.body ?? document.documentElement;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const parent = node.parentElement;
    if (!parent || parent.closest('select, option, textarea, script, style, noscript, template')) {
      continue;
    }
    if (parent.closest('[hidden], [aria-hidden="true"]')) continue;
    if (!(node.textContent ?? '').toLowerCase().includes(needle)) continue;
    const container = parent.closest(containerSelector) ?? parent;
    if (seen.has(container)) continue;
    seen.add(container);
    const rendered = (container as HTMLElement).innerText;
    const raw = typeof rendered === 'string' ? rendered : (container.textContent ?? '');
    out.push({ role: roleOf(container), ...cap(raw.replace(/\s+/g, ' ').trim()) });
    if (out.length >= args.maxHits) break;
  }
  return out;
};

/** One live setup window. */
interface SetupSession {
  id: string;
  context: BrowserContext;
  mainPage: Page;
  /** Popups a settings page opened, oldest first. */
  popups: Page[];
  /** Popup registrations still resolving their opener. */
  pendingPopups: Set<Promise<void>>;
  settingsOrigins: Set<string>;
  actionOrigins: Set<string>;
  /** Every settings origin is loopback: a hermetic mock (the test seam's gate). */
  hermetic: boolean;
  userDataDir: string;
  placement: 'global' | 'compositor';
  closed: boolean;
  /**
   * Tier 2: the DOM node (`backendDOMNodeId`) of each reference of the latest
   * outline, the page it was read from and that page's URL then. A reference
   * is honoured only on that page at that URL; a navigation or a click
   * clears them.
   */
  refs: Map<string, number>;
  refsPage: Page | null;
  refsUrl: string;
}

/** What {@link SetupBrowserSessions} needs from the host. */
export interface SetupBrowserDeps {
  /** Send a JSON-RPC notification to the CLI. */
  notify: (method: string, params: unknown) => void;
  /** The launcher (tests substitute nothing; Playwright is mocked instead). */
  launch?: (options: RealChromiumLaunch) => Promise<BrowserContext>;
  /** Session ids. */
  newId?: () => string;
  /** The displays (Electron's `screen`); none reported without it. */
  screen?: ScreenSource;
  /** The environment the browser inherits (default: this process's). */
  env?: () => NodeJS.ProcessEnv;
  /** The browser's command line (default: read from /proc on Linux). */
  browserCmdline?: (userDataDir: string) => string[] | null;
}

const sleep = (ms: number): Promise<void> => new Promise(resolve => setTimeout(resolve, ms));

/** The setup sessions of one automation host (module documentation). */
export class SetupBrowserSessions {
  private readonly sessions = new Map<string, SetupSession>();
  private readonly notify: SetupBrowserDeps['notify'];
  private readonly launch: NonNullable<SetupBrowserDeps['launch']>;
  private readonly newId: NonNullable<SetupBrowserDeps['newId']>;
  private readonly screen: ScreenSource | undefined;
  private readonly env: NonNullable<SetupBrowserDeps['env']>;
  private readonly browserCmdline: NonNullable<SetupBrowserDeps['browserCmdline']>;

  constructor(deps: SetupBrowserDeps) {
    this.notify = deps.notify;
    this.launch = deps.launch ?? launchRealChromiumContext;
    this.newId = deps.newId ?? (() => `setup-${randomUUID()}`);
    this.screen = deps.screen;
    this.env = deps.env ?? (() => process.env);
    this.browserCmdline = deps.browserCmdline ?? findBrowserCmdline;
  }

  /** Whether `id` names a setup session (other methods refuse such ids). */
  has(id: string): boolean {
    return this.sessions.has(id);
  }

  /** Launch the window, open `startUrl`, and prove the window is visible. */
  async open(params: unknown): Promise<{ sessionId: string; evidence: VisibilityEvidence }> {
    const request = validateSetupOpen(params);
    const siteModeRefusal = siteModeRefusalForSetup(request);
    if (siteModeRefusal) {
      throw siteModeRefusal;
    }
    const env = this.env();
    const refusal = prelaunchRefusal(env, request.executablePath);
    if (refusal) {
      throw refusal;
    }
    let context: BrowserContext;
    try {
      context = await this.launch({
        executablePath: request.executablePath,
        userDataDir: request.userDataDir,
        headless: SETUP_HEADLESS,
        timeoutMs: request.timeoutMs,
        viewport: null,
        env,
      });
    } catch {
      throw new SetupBrowserFailure('navigation', 'the browser could not be started');
    }
    try {
      // The stealth script without the Page Visibility override, on the
      // context so popups get it too.
      await context.addInitScript(STEALTH_INIT_SCRIPT);
      const mainPage = context.pages()[0] ?? (await context.newPage());
      const session: SetupSession = {
        id: this.newId(),
        context,
        mainPage,
        popups: [],
        pendingPopups: new Set(),
        settingsOrigins: new Set(request.settingsOrigins),
        actionOrigins: new Set([...request.settingsOrigins, ...request.dialogOrigins]),
        hermetic: request.settingsOrigins.every(origin => {
          const url = new URL(origin);
          return url.protocol === 'http:' && isLoopbackHost(url.hostname);
        }),
        userDataDir: request.userDataDir,
        // The launch adds the Wayland Ozone platform exactly when this holds
        // (`realChromiumArgs`); the compositor then places the window.
        placement: process.platform === 'linux' && env.WAYLAND_DISPLAY ? 'compositor' : 'global',
        closed: false,
        refs: new Map(),
        refsPage: null,
        refsUrl: '',
      };
      context.on('page', page => this.trackPopup(session, page));
      mainPage.on('close', () => this.markClosed(session, 'window-closed'));
      context.on('close', () => this.markClosed(session, 'browser-exited'));
      this.sessions.set(session.id, session);
      try {
        await mainPage.goto(request.startUrl, {
          waitUntil: 'domcontentloaded',
          timeout: request.timeoutMs,
        });
      } catch {
        // A sign-in redirect that is still loading is fine; a window that
        // never showed anything fails the evidence below.
      }
      const evidence = await this.evidence(session, true);
      return { sessionId: session.id, evidence };
    } catch (error) {
      for (const [id, session] of this.sessions) {
        if (session.context === context) {
          session.closed = true;
          this.sessions.delete(id);
        }
      }
      await context.close().catch(() => undefined);
      if (error instanceof SetupBrowserFailure) {
        throw error;
      }
      throw new SetupBrowserFailure('navigation', 'the setup window could not be opened');
    }
  }

  /** Perform one action (module documentation). */
  async act(params: unknown): Promise<unknown> {
    const request = validateSetupAct(params);
    const session = this.sessions.get(request.sessionId);
    if (!session) {
      throw new SetupBrowserFailure('session-not-found', 'no such setup session');
    }
    if (session.closed) {
      throw new SetupBrowserFailure('window-closed', 'the setup window was closed');
    }
    try {
      return await this.perform(session, request);
    } catch (error) {
      if (session.closed || session.mainPage.isClosed()) {
        throw new SetupBrowserFailure('window-closed', 'the setup window was closed');
      }
      if (error instanceof SetupBrowserFailure) {
        throw error;
      }
      throw new SetupBrowserFailure('navigation', `the ${request.action} action failed`);
    }
  }

  /** Close a session's browser. */
  async close(params: unknown): Promise<Record<string, never>> {
    const obj = asRecord(params, 'setupBrowserClose');
    rejectUnknownKeys(obj, new Set(['sessionId']), 'setupBrowserClose');
    if (typeof obj.sessionId !== 'string') {
      throw invalid('sessionId must be a string');
    }
    const session = this.sessions.get(obj.sessionId);
    if (!session) {
      throw new SetupBrowserFailure('session-not-found', 'no such setup session');
    }
    this.sessions.delete(session.id);
    session.closed = true;
    await session.context.close().catch(() => undefined);
    return {};
  }

  /** Close every session (host shutdown, or the CLI went away). */
  async closeAll(): Promise<void> {
    const sessions = [...this.sessions.values()];
    this.sessions.clear();
    for (const session of sessions) {
      session.closed = true;
      await session.context.close().catch(() => undefined);
    }
  }

  private markClosed(session: SetupSession, reason: string): void {
    if (session.closed) {
      return;
    }
    session.closed = true;
    this.notify('setupBrowserClosed', { sessionId: session.id, reason });
    // The window is gone; take the browser (and any popup) with it.
    void session.context.close().catch(() => undefined);
  }

  /** Track a popup opened by a page of the session (the active page). */
  private trackPopup(session: SetupSession, page: Page): void {
    const registration = (async () => {
      const opener = await page.opener().catch(() => null);
      if (opener && (opener === session.mainPage || session.popups.includes(opener))) {
        session.popups.push(page);
        page.on('close', () => {
          session.popups = session.popups.filter(candidate => candidate !== page);
        });
      }
    })();
    session.pendingPopups.add(registration);
    void registration.finally(() => session.pendingPopups.delete(registration));
  }

  private activePage(session: SetupSession): Page {
    const open = session.popups.filter(page => !page.isClosed());
    return open.at(-1) ?? session.mainPage;
  }

  /** The active page, which must be on a settings or dialog origin. */
  private actionPage(session: SetupSession): Page {
    const page = this.activePage(session);
    const origin = originOf(page.url());
    if (!origin || !session.actionOrigins.has(origin)) {
      throw new SetupBrowserFailure('refused', 'the active page is not a settings page');
    }
    return page;
  }

  private toPlaywright(page: Page, wire: WireLocator): Locator {
    const scope: Page | Locator = wire.within ? this.toPlaywright(page, wire.within) : page;
    if (wire.label !== undefined) {
      return scope.getByLabel(wire.label, { exact: true });
    }
    const role = wire.role as SetupRole;
    return wire.name !== undefined
      ? scope.getByRole(role, { name: wire.name, exact: true })
      : scope.getByRole(role);
  }

  /** The one element `wire` matches (Playwright's strict mode, made explicit). */
  private async single(page: Page, wire: WireLocator): Promise<Locator> {
    const locator = this.toPlaywright(page, wire);
    const count = await locator.count();
    if (count === 0) {
      throw new SetupBrowserFailure('not-found', 'no element matches the locator');
    }
    if (count > 1) {
      throw new SetupBrowserFailure('ambiguous', 'several elements match the locator');
    }
    return locator;
  }

  private async snapshot(session: SetupSession): Promise<SetupPageSnapshot> {
    const page = this.activePage(session);
    const raw = await page
      .locator('h1, h2, h3, h4, h5, h6, [role="heading"]')
      .allTextContents()
      .catch(() => [] as string[]);
    const headings = raw
      .map(text => text.replace(/\s+/g, ' ').trim().slice(0, MAX_HEADING_CHARS))
      .filter(text => text !== '')
      .slice(0, MAX_HEADINGS);
    return { url: page.url(), headings };
  }

  /** Wait for a click's navigation or popup to start, then for it to load. */
  private async settle(session: SetupSession, timeoutMs: number): Promise<void> {
    await sleep(SETTLE_MS);
    await Promise.all([...session.pendingPopups]);
    await this.activePage(session)
      .waitForLoadState('domcontentloaded', { timeout: timeoutMs })
      .catch(() => undefined);
  }

  private async perform(session: SetupSession, request: SetupActRequest): Promise<unknown> {
    const timeout = request.timeoutMs;
    switch (request.action) {
      case 'goto': {
        const origin = originOf(request.url ?? '');
        if (!origin || !session.settingsOrigins.has(origin)) {
          throw new SetupBrowserFailure('refused', 'goto loads the settings origins only');
        }
        // A goto returns to the main tab: popups the run opened are closed,
        // and the Tier-2 references of the old page are void.
        this.clearRefs(session);
        const popups = session.popups;
        session.popups = [];
        for (const popup of popups) {
          await popup.close().catch(() => undefined);
        }
        try {
          await session.mainPage.goto(request.url!, { waitUntil: 'domcontentloaded', timeout });
        } catch {
          throw new SetupBrowserFailure('navigation', 'the settings page did not load');
        }
        return this.snapshot(session);
      }
      case 'fill': {
        const locator = await this.single(this.actionPage(session), request.locator!);
        await locator.fill(request.value!, { timeout }).catch(() => {
          throw new SetupBrowserFailure('wrong-element', 'the element does not take text');
        });
        return {};
      }
      case 'check': {
        const locator = await this.single(this.actionPage(session), request.locator!);
        await locator.check({ timeout }).catch(() => {
          throw new SetupBrowserFailure('wrong-element', 'the element cannot be checked');
        });
        return {};
      }
      case 'select': {
        const locator = await this.single(this.actionPage(session), request.locator!);
        await locator.selectOption(request.value!, { timeout }).catch(() => {
          throw new SetupBrowserFailure('wrong-element', 'the option could not be selected');
        });
        return {};
      }
      case 'click': {
        const locator = await this.single(this.actionPage(session), request.locator!);
        await locator.click({ timeout }).catch(() => {
          throw new SetupBrowserFailure('wrong-element', 'the element could not be clicked');
        });
        this.clearRefs(session);
        await this.settle(session, timeout);
        return this.snapshot(session);
      }
      case 'press': {
        // Enter in a picker adds its value; on a server-rendered page it
        // submits the form, so the page settles as after a click.
        const locator = await this.single(this.actionPage(session), request.locator!);
        await locator.press(request.key!, { timeout }).catch(() => {
          throw new SetupBrowserFailure('wrong-element', 'the key could not be pressed there');
        });
        this.clearRefs(session);
        await this.settle(session, timeout);
        return this.snapshot(session);
      }
      case 'waitFor': {
        const deadline = Date.now() + timeout;
        for (;;) {
          const page = this.activePage(session);
          const origin = originOf(page.url());
          if (origin && session.actionOrigins.has(origin)) {
            const count = await this.toPlaywright(page, request.locator!)
              .count()
              .catch(() => 0);
            if (count > 0) {
              return { found: true };
            }
          }
          if (Date.now() >= deadline || session.closed) {
            return { found: false };
          }
          await sleep(POLL_MS);
        }
      }
      case 'query': {
        const page = this.actionPage(session);
        const locator = this.toPlaywright(page, request.locator!);
        const count = await locator.count();
        const elements = await locator.evaluateAll(ELEMENT_INFO_SCRIPT, {
          maxBytes: MAX_ELEMENT_TEXT_BYTES,
          maxElements: MAX_QUERY_ELEMENTS,
        });
        // More matches than one query reports: the CLI refuses rather than
        // read part of a list as the whole of it.
        return { elements, truncated: count > MAX_QUERY_ELEMENTS };
      }
      case 'outline':
        return this.outline(session);
      case 'readText':
        return this.readText(session, request.ref!);
      case 'refAct':
        return this.refAct(session, request, timeout);
      case 'findText':
        return this.findText(session, request.needle!);
      case 'snapshot':
        return this.snapshot(session);
      case 'bringToFront':
        await this.activePage(session).bringToFront();
        return {};
      case 'verifyVisible':
        return this.evidence(session, true);
      case 'placeWindow': {
        if (!session.hermetic) {
          throw new SetupBrowserFailure(
            'refused',
            'placeWindow is a test seam for hermetic (loopback) sessions only',
          );
        }
        const cdp = await session.context.newCDPSession(session.mainPage);
        try {
          const { windowId } = (await cdp.send('Browser.getWindowForTarget')) as {
            windowId: number;
          };
          await cdp.send('Browser.setWindowBounds', {
            windowId,
            bounds: { windowState: 'normal' },
          });
          await cdp.send('Browser.setWindowBounds', { windowId, bounds: request.bounds! });
        } finally {
          await cdp.detach().catch(() => undefined);
        }
        return {};
      }
    }
  }

  /** Forget the Tier-2 references (a navigation or a click happened). */
  private clearRefs(session: SetupSession): void {
    session.refs = new Map();
    session.refsPage = null;
    session.refsUrl = '';
  }

  /**
   * Tier 2: an isolated world on `page`'s main frame (CDP
   * `Page.createIsolatedWorld`), in which the host's fixed functions run on
   * referenced nodes. Its built-ins and globals are not the page's, so page
   * script can neither redefine what they call nor see what they keep. A page
   * whose frame cannot be read fails the action: the host never falls back to
   * the page's own world.
   */
  private async isolatedWorld(cdp: CDPSession): Promise<number> {
    const tree = (await cdp.send('Page.getFrameTree').catch(() => null)) as {
      frameTree?: { frame?: { id?: string } };
    } | null;
    const frameId = tree?.frameTree?.frame?.id;
    const world = frameId
      ? ((await cdp
          .send('Page.createIsolatedWorld', {
            frameId,
            worldName: `ah-setup-${randomUUID()}`,
            grantUniveralAccess: false,
          })
          .catch(() => null)) as { executionContextId?: number } | null)
      : null;
    if (typeof world?.executionContextId !== 'number') {
      throw new SetupBrowserFailure('navigation', 'the page cannot be read');
    }
    return world.executionContextId;
  }

  /**
   * Tier 2: the accessibility outline of the active page from CDP
   * `Accessibility.getFullAXTree`
   * (https://chromedevtools.github.io/devtools-protocol/tot/Accessibility/#method-getFullAXTree),
   * filtered to {@link OUTLINE_ROLES}, with fresh references. A form control's
   * input type, autocomplete, value (never a password's) and options are read
   * from its DOM node with a fixed function ({@link CONTROL_DETAILS_FUNCTION})
   * in an isolated world.
   */
  private async outline(session: SetupSession): Promise<SetupOutline> {
    const page = this.actionPage(session);
    const cdp = await session.context.newCDPSession(page);
    try {
      const world = await this.isolatedWorld(cdp);
      const { nodes } = (await cdp.send('Accessibility.getFullAXTree')) as { nodes: AxNode[] };
      const refs = new Map<string, number>();
      const elements: SetupOutlineElement[] = [];
      const headings: string[] = [];
      let bytes = 0;
      let truncated = false;
      for (const node of nodes) {
        if (node.ignored) continue;
        const role = typeof node.role?.value === 'string' ? node.role.value : '';
        const name = normalizeText(String(node.name?.value ?? ''));
        if (role === 'heading' && name !== '' && headings.length < 32) {
          headings.push(name.slice(0, 256));
        }
        if (!(OUTLINE_ROLES as readonly string[]).includes(role)) continue;
        if (typeof node.backendDOMNodeId !== 'number') continue;
        if (elements.length >= MAX_OUTLINE_ELEMENTS) {
          truncated = true;
          break;
        }
        const reference = `e${elements.length + 1}`;
        const element: SetupOutlineElement = {
          reference,
          role,
          name: Array.from(name).slice(0, MAX_OUTLINE_NAME_CHARS).join(''),
          checked: axBool(node, 'checked'),
          selected: axBool(node, 'selected'),
          expanded: axBool(node, 'expanded'),
          disabled: axBool(node, 'disabled') === true,
          options: [],
        };
        // A record container without an accessible name (Chromium names a
        // row from its content only sometimes) is named by its text, so the
        // agent can tell the records apart.
        if (element.name === '' && RECORD_ROLES.has(role)) {
          const text = await this.callOnNode<string>(
            cdp,
            world,
            node.backendDOMNodeId,
            READ_TEXT_FUNCTION,
            [],
          );
          element.name = Array.from(normalizeText(text ?? ''))
            .slice(0, MAX_OUTLINE_NAME_CHARS)
            .join('');
        }
        if (FORM_DETAIL_ROLES.has(role)) {
          const details = await this.callOnNode<ControlDetails>(
            cdp,
            world,
            node.backendDOMNodeId,
            CONTROL_DETAILS_FUNCTION,
            [MAX_OUTLINE_OPTIONS],
          );
          if (details) {
            element.inputType = details.inputType ?? undefined;
            element.autocomplete = details.autocomplete ?? undefined;
            element.value = details.value ?? undefined;
            element.options = details.options;
          }
        }
        const size = Buffer.byteLength(JSON.stringify(element), 'utf8');
        if (bytes + size > MAX_OUTLINE_BYTES) {
          truncated = true;
          break;
        }
        bytes += size;
        elements.push(element);
        refs.set(reference, node.backendDOMNodeId);
      }
      session.refs = refs;
      session.refsPage = page;
      session.refsUrl = page.url();
      return { url: page.url(), headings, elements, truncated };
    } finally {
      await cdp.detach().catch(() => undefined);
    }
  }

  /** The DOM node of `ref`, which must be the latest outline's, on its page. */
  private refNode(session: SetupSession, ref: string): { page: Page; backendNodeId: number } {
    const page = this.actionPage(session);
    const backendNodeId = session.refs.get(ref);
    if (
      backendNodeId === undefined ||
      session.refsPage !== page ||
      session.refsUrl !== page.url()
    ) {
      throw new SetupBrowserFailure(
        'stale-reference',
        'the reference is not in the latest outline',
      );
    }
    return { page, backendNodeId };
  }

  /**
   * Call the fixed `fn` on the DOM node `backendNodeId`, resolved in the
   * isolated world `world` (CDP `DOM.resolveNode` and
   * `Runtime.callFunctionOn`); `null` when the node is gone.
   */
  private async callOnNode<T>(
    cdp: CDPSession,
    world: number,
    backendNodeId: number,
    fn: string,
    args: unknown[],
  ): Promise<T | null> {
    let objectId: string | undefined;
    try {
      const resolved = (await cdp.send('DOM.resolveNode', {
        backendNodeId,
        executionContextId: world,
      })) as {
        object?: { objectId?: string };
      };
      objectId = resolved.object?.objectId;
      if (!objectId) return null;
      const result = (await cdp.send('Runtime.callFunctionOn', {
        objectId,
        functionDeclaration: fn,
        arguments: args.map(value => ({ value })),
        returnByValue: true,
      })) as { result?: { value?: T }; exceptionDetails?: unknown };
      if (result.exceptionDetails) return null;
      return (result.result?.value ?? null) as T | null;
    } catch {
      return null;
    } finally {
      if (objectId) {
        await cdp.send('Runtime.releaseObject', { objectId }).catch(() => undefined);
      }
    }
  }

  /** Tier 2: the capped text of the element `ref` names. */
  private async readText(
    session: SetupSession,
    ref: string,
  ): Promise<{ text: string; truncated: boolean }> {
    const { page, backendNodeId } = this.refNode(session, ref);
    const cdp = await session.context.newCDPSession(page);
    try {
      const world = await this.isolatedWorld(cdp);
      const raw = await this.callOnNode<string>(cdp, world, backendNodeId, READ_TEXT_FUNCTION, []);
      if (raw === null) {
        throw new SetupBrowserFailure('stale-reference', 'the referenced element is gone');
      }
      return capBytes(normalizeText(raw), MAX_READ_TEXT_BYTES);
    } finally {
      await cdp.detach().catch(() => undefined);
    }
  }

  /**
   * Tier 2, harness only: {@link FIND_TEXT_SCRIPT} in an isolated world of the
   * active page (CDP `Runtime.evaluate` with its `contextId`), so page script
   * cannot hide a container from the gate's search by redefining the DOM
   * built-ins it uses.
   */
  private async findText(
    session: SetupSession,
    needle: string,
  ): Promise<{ found: Array<{ role: string; text: string; truncated: boolean }> }> {
    const page = this.actionPage(session);
    const cdp = await session.context.newCDPSession(page);
    try {
      const world = await this.isolatedWorld(cdp);
      const args = { needle, maxBytes: MAX_READ_TEXT_BYTES, maxHits: MAX_FOUND_TEXTS };
      const result = (await cdp
        .send('Runtime.evaluate', {
          expression: `(${String(FIND_TEXT_SCRIPT)})(${JSON.stringify(args)})`,
          contextId: world,
          returnByValue: true,
        })
        .catch(() => null)) as {
        result?: { value?: unknown };
        exceptionDetails?: unknown;
      } | null;
      const found = result && !result.exceptionDetails ? result.result?.value : undefined;
      if (!Array.isArray(found)) {
        throw new SetupBrowserFailure('navigation', 'the page cannot be read');
      }
      return { found: found as Array<{ role: string; text: string; truncated: boolean }> };
    } finally {
      await cdp.detach().catch(() => undefined);
    }
  }

  /**
   * Tier 2: act on the element `ref` names, on that node itself
   * ({@link REF_ACT_FUNCTION}): `fill`, `select` and an already-satisfied
   * `check` complete in the isolated world; a click (also of `check` /
   * `uncheck`) or Enter is one trusted input event the host sends while the
   * isolated world's hit-target guard watches where it lands. A not-ready
   * element (hidden, covered, disabled) is re-tried until `timeout`, as
   * Playwright's actionability checks wait.
   */
  private async refAct(
    session: SetupSession,
    request: SetupActRequest,
    timeout: number,
  ): Promise<SetupPageSnapshot> {
    const ref = request.ref!;
    const action = request.refAction!;
    const { page, backendNodeId } = this.refNode(session, ref);
    const urlBefore = page.url();
    const cdp = await session.context.newCDPSession(page);
    let navigated = false;
    try {
      const world = await this.isolatedWorld(cdp);
      const token = `ahSetupGuard${randomUUID().replace(/-/g, '')}`;
      const deadline = Date.now() + timeout;
      let prepared: RefActPrepared | null;
      for (;;) {
        prepared = await this.callOnNode<RefActPrepared>(
          cdp,
          world,
          backendNodeId,
          REF_ACT_FUNCTION,
          [action, request.value ?? null, token],
        );
        if (!prepared?.notReady || Date.now() >= deadline) break;
        await sleep(REF_ACT_RETRY_MS);
      }
      if (prepared === null || prepared.error === 'stale-reference') {
        throw new SetupBrowserFailure('stale-reference', 'the referenced element is gone');
      }
      if (prepared.error || prepared.notReady) {
        throw new SetupBrowserFailure('wrong-element', refActFailure(action));
      }
      if (!prepared.done) {
        if (prepared.click) {
          await page.mouse.click(prepared.click.x, prepared.click.y);
        } else if (prepared.key) {
          await page.keyboard.press('Enter');
        }
        const guard = (await cdp
          .send('Runtime.evaluate', {
            expression: `(function (t) { const g = globalThis[t]; if (!g) return null; delete globalThis[t]; g.remove(); return g.state; })(${JSON.stringify(token)})`,
            contextId: world,
            returnByValue: true,
          })
          .catch(() => null)) as {
          result?: { value?: { hit?: boolean; blocked?: boolean } | null };
          exceptionDetails?: unknown;
        } | null;
        const state = guard && !guard.exceptionDetails ? guard.result?.value : undefined;
        // The isolated world goes with a navigation the event started; the
        // guard cancelled any event that missed the node, so a navigation
        // means the event landed.
        navigated = state === undefined || state === null || page.url() !== urlBefore;
        if (state?.blocked || (!state?.hit && !navigated)) {
          throw new SetupBrowserFailure('wrong-element', refActFailure(action));
        }
        if ((action === 'check' || action === 'uncheck') && !navigated) {
          const checked = await this.callOnNode<boolean>(
            cdp,
            world,
            backendNodeId,
            CHECKED_STATE_FUNCTION,
            [],
          );
          if (checked !== (action === 'check')) {
            throw new SetupBrowserFailure('wrong-element', refActFailure(action));
          }
        }
      }
    } finally {
      await cdp.detach().catch(() => undefined);
    }
    if (action === 'click' || action === 'press' || navigated) {
      this.clearRefs(session);
      await this.settle(session, timeout);
    }
    return this.snapshot(session);
  }

  /** Every display's work area, as rectangles. */
  private workAreas(): WindowRect[] {
    try {
      return (this.screen?.getAllDisplays() ?? []).map(display => ({
        left: display.workArea.x,
        top: display.workArea.y,
        width: display.workArea.width,
        height: display.workArea.height,
      }));
    } catch {
      return [];
    }
  }

  /** The primary display's work area, else the page's screen. */
  private primaryArea(evidence: VisibilityEvidence): WindowRect | null {
    try {
      const area = this.screen?.getPrimaryDisplay().workArea;
      if (area) {
        return { left: area.x, top: area.y, width: area.width, height: area.height };
      }
    } catch {
      // Fall back to the page's screen.
    }
    return evidence.pageScreen;
  }

  /**
   * Read the window's visibility evidence; repair once if it fails (state
   * `normal`, then bounds centred on the primary work area when the window is
   * off every screen). A headless browser is never repaired.
   */
  private async evidence(
    session: SetupSession,
    allowRestore: boolean,
  ): Promise<VisibilityEvidence> {
    const page = session.mainPage;
    const read = async (
      restoreAttempted: boolean,
      moved: boolean,
    ): Promise<{ windowId: number; evidence: VisibilityEvidence }> => {
      await page.bringToFront();
      const cdp = await session.context.newCDPSession(page);
      try {
        // https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getWindowForTarget
        const { windowId, bounds } = (await cdp.send('Browser.getWindowForTarget')) as {
          windowId: number;
          bounds: {
            left?: number;
            top?: number;
            width?: number;
            height?: number;
            windowState?: string;
          };
        };
        // https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getVersion
        // Browser level: no page script can change it.
        const version = (await cdp.send('Browser.getVersion').catch(() => ({}))) as {
          product?: string;
          userAgent?: string;
        };
        const pageState = (await page.evaluate(() => ({
          visibilityState: document.visibilityState,
          availLeft: (screen as unknown as { availLeft?: number }).availLeft ?? 0,
          availTop: (screen as unknown as { availTop?: number }).availTop ?? 0,
          availWidth: screen.availWidth,
          availHeight: screen.availHeight,
        }))) as {
          visibilityState: string;
          availLeft: number;
          availTop: number;
          availWidth: number;
          availHeight: number;
        };
        const product = typeof version.product === 'string' ? version.product : null;
        const userAgent = typeof version.userAgent === 'string' ? version.userAgent : null;
        const cmdline = this.browserCmdline(session.userDataDir);
        const headless =
          SETUP_HEADLESS ||
          [product, userAgent].some(value => value?.includes(HEADLESS_MARKER) ?? false) ||
          (cmdline?.some(arg => arg.startsWith('--headless')) ?? false);
        const rect =
          typeof bounds.left === 'number' && typeof bounds.top === 'number'
            ? {
                left: bounds.left,
                top: bounds.top,
                width: bounds.width ?? 0,
                height: bounds.height ?? 0,
              }
            : null;
        const pageScreen =
          typeof pageState.availWidth === 'number' && typeof pageState.availHeight === 'number'
            ? {
                left: pageState.availLeft,
                top: pageState.availTop,
                width: pageState.availWidth,
                height: pageState.availHeight,
              }
            : null;
        const evidence: VisibilityEvidence = {
          headed: !headless,
          windowState: bounds.windowState ?? 'normal',
          width: bounds.width ?? 0,
          height: bounds.height ?? 0,
          visibilityState: String(pageState.visibilityState),
          restoreAttempted,
          bounds: rect,
          workAreas: this.workAreas(),
          pageScreen,
          placement: session.placement,
          moved,
          onScreen: false,
          product,
          userAgent,
        };
        evidence.onScreen = isOnScreen(evidence);
        return { windowId, evidence };
      } finally {
        await cdp.detach().catch(() => undefined);
      }
    };
    const first = await read(false, false);
    if (isVisibleEvidence(first.evidence) || !allowRestore || !first.evidence.headed) {
      return first.evidence;
    }
    let moved = false;
    const cdp = await session.context.newCDPSession(page);
    try {
      // https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-setWindowBounds
      // CDP does not combine a state with a position: two calls.
      await cdp.send('Browser.setWindowBounds', {
        windowId: first.windowId,
        bounds: { windowState: 'normal' },
      });
      const area = this.primaryArea(first.evidence);
      if (!first.evidence.onScreen && area) {
        const width = Math.max(
          MIN_VISIBLE_WIDTH,
          Math.min(first.evidence.width || area.width, area.width),
        );
        const height = Math.max(
          MIN_VISIBLE_HEIGHT,
          Math.min(first.evidence.height || area.height, area.height),
        );
        await cdp.send('Browser.setWindowBounds', {
          windowId: first.windowId,
          bounds: {
            left: area.left + Math.floor((area.width - width) / 2),
            top: area.top + Math.floor((area.height - height) / 2),
            width,
            height,
          },
        });
        moved = true;
      }
    } catch {
      // The second read reports what the window is.
    } finally {
      await cdp.detach().catch(() => undefined);
    }
    return (await read(true, moved)).evidence;
  }
}
