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
 *   `snapshot`, `bringToFront`, `verifyVisible`.
 * - **Scoped reads.** `snapshot` returns the URL and the headings; `query`
 *   returns the role, accessible name, capped text and form state of the
 *   elements one locator matches, and only on a settings or dialog origin.
 * - **Navigation allowlist.** `goto` loads only the session's settings
 *   origins. A popup a settings page opens becomes the active page until it
 *   closes or the next `goto`, which closes it.
 * - **No secrets in logs.** Parameters (the inbound address travels in
 *   `fill` / `select`) are never logged, and failures carry fixed messages,
 *   never Playwright's, which can quote a typed value.
 *
 * The sessions live in their own table, which the other RPC methods (notably
 * `sessionEvalScript`) never see.
 *
 * @module setup-browser
 */

import { randomUUID } from 'crypto';
import { statSync } from 'fs';
import { isAbsolute } from 'path';
import type { BrowserContext, Locator, Page } from 'playwright';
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
] as const;
type SetupRole = (typeof SETUP_LOCATOR_ROLES)[number];

/** The actions `setupBrowserAct` performs; nothing else is answered. */
export const SETUP_ACTIONS = [
  'goto',
  'fill',
  'check',
  'select',
  'click',
  'waitFor',
  'query',
  'snapshot',
  'bringToFront',
  'verifyVisible',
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
const ACT_KEYS = new Set(['sessionId', 'action', 'url', 'locator', 'value', 'timeoutMs']);

/** Why a setup call failed; the host maps it to a JSON-RPC error. */
export type SetupBrowserErrorKind =
  | 'invalid-params'
  | 'session-not-found'
  | 'not-found'
  | 'ambiguous'
  | 'wrong-element'
  | 'refused'
  | 'navigation'
  | 'window-closed';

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

/** What a setup window proved about itself. */
export interface VisibilityEvidence {
  headed: boolean;
  windowState: string;
  width: number;
  height: number;
  visibilityState: string;
  restoreAttempted: boolean;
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
  timeoutMs: number;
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
  if (['fill', 'check', 'select', 'click', 'waitFor', 'query'].includes(action)) {
    request.locator = parseWireLocator(obj.locator);
  }
  if (action === 'fill' || action === 'select') {
    if (typeof obj.value !== 'string' || obj.value.length > MAX_VALUE_CHARS) {
      throw invalid(`${action} needs a short value`);
    }
    request.value = obj.value;
  }
  return request;
}

/** Whether `evidence` passes every check of the spec. */
export function isVisibleEvidence(evidence: VisibilityEvidence): boolean {
  return (
    evidence.headed &&
    ['normal', 'maximized', 'fullscreen'].includes(evidence.windowState) &&
    evidence.width >= MIN_VISIBLE_WIDTH &&
    evidence.height >= MIN_VISIBLE_HEIGHT &&
    evidence.visibilityState === 'visible'
  );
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
  closed: boolean;
}

/** What {@link SetupBrowserSessions} needs from the host. */
export interface SetupBrowserDeps {
  /** Send a JSON-RPC notification to the CLI. */
  notify: (method: string, params: unknown) => void;
  /** The launcher (tests substitute nothing; Playwright is mocked instead). */
  launch?: (options: RealChromiumLaunch) => Promise<BrowserContext>;
  /** Session ids. */
  newId?: () => string;
}

const sleep = (ms: number): Promise<void> => new Promise(resolve => setTimeout(resolve, ms));

/** The setup sessions of one automation host (module documentation). */
export class SetupBrowserSessions {
  private readonly sessions = new Map<string, SetupSession>();
  private readonly notify: SetupBrowserDeps['notify'];
  private readonly launch: NonNullable<SetupBrowserDeps['launch']>;
  private readonly newId: NonNullable<SetupBrowserDeps['newId']>;

  constructor(deps: SetupBrowserDeps) {
    this.notify = deps.notify;
    this.launch = deps.launch ?? launchRealChromiumContext;
    this.newId = deps.newId ?? (() => `setup-${randomUUID()}`);
  }

  /** Whether `id` names a setup session (other methods refuse such ids). */
  has(id: string): boolean {
    return this.sessions.has(id);
  }

  /** Launch the window, open `startUrl`, and prove the window is visible. */
  async open(params: unknown): Promise<{ sessionId: string; evidence: VisibilityEvidence }> {
    const request = validateSetupOpen(params);
    let context: BrowserContext;
    try {
      context = await this.launch({
        executablePath: request.executablePath,
        userDataDir: request.userDataDir,
        headless: SETUP_HEADLESS,
        timeoutMs: request.timeoutMs,
        viewport: null,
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
        closed: false,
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
        // A goto returns to the main tab: popups the run opened are closed.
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
        const elements = await this.toPlaywright(page, request.locator!).evaluateAll(
          ELEMENT_INFO_SCRIPT,
          { maxBytes: MAX_ELEMENT_TEXT_BYTES, maxElements: MAX_QUERY_ELEMENTS },
        );
        return { elements };
      }
      case 'snapshot':
        return this.snapshot(session);
      case 'bringToFront':
        await this.activePage(session).bringToFront();
        return {};
      case 'verifyVisible':
        return this.evidence(session, true);
    }
  }

  /** Read the window's visibility evidence; restore once if it fails. */
  private async evidence(
    session: SetupSession,
    allowRestore: boolean,
  ): Promise<VisibilityEvidence> {
    const page = session.mainPage;
    const read = async (
      restoreAttempted: boolean,
    ): Promise<{ windowId: number; evidence: VisibilityEvidence }> => {
      await page.bringToFront();
      const cdp = await session.context.newCDPSession(page);
      try {
        // https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getWindowForTarget
        const { windowId, bounds } = (await cdp.send('Browser.getWindowForTarget')) as {
          windowId: number;
          bounds: { width?: number; height?: number; windowState?: string };
        };
        const visibilityState = await page.evaluate(() => document.visibilityState);
        return {
          windowId,
          evidence: {
            headed: !SETUP_HEADLESS,
            windowState: bounds.windowState ?? 'normal',
            width: bounds.width ?? 0,
            height: bounds.height ?? 0,
            visibilityState: String(visibilityState),
            restoreAttempted,
          },
        };
      } finally {
        await cdp.detach().catch(() => undefined);
      }
    };
    const first = await read(false);
    if (isVisibleEvidence(first.evidence) || !allowRestore) {
      return first.evidence;
    }
    const cdp = await session.context.newCDPSession(page);
    try {
      // https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-setWindowBounds
      await cdp.send('Browser.setWindowBounds', {
        windowId: first.windowId,
        bounds: { windowState: 'normal' },
      });
    } catch {
      // The second read reports what the window is.
    } finally {
      await cdp.detach().catch(() => undefined);
    }
    return (await read(true)).evidence;
  }
}
