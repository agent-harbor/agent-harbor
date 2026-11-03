/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Delivery of `agent-harbor://` links (and of the app's own "open this page"
 * requests) to the main window's WebUI.
 *
 * `protocol-handler.ts` turns a link into a WebUI route; this module decides
 * *when* and *where* that route is loaded, which is where the account limits
 * link used to go wrong (`specs/Account-Limits-Dashboard.md` § Electron app,
 * "The deep link", AL46): a link that arrived while the window was still
 * loading its first WebUI page was navigated at once, and the first page load
 * then replaced it, so the app came up on the tasks view.
 *
 * The rules (`specs/Handling-AH-URL-Scheme.md` § "Delivery in the Electron
 * app"):
 * - before the app is ready, or before the window's first WebUI page has
 *   loaded, the route is kept (the newest one wins) and loaded once that page
 *   has loaded;
 * - with no window (macOS keeps the app running after its last window is
 *   closed) a window is created first;
 * - the route is loaded on the WebUI origin the app itself loaded, never on
 *   an origin from the link or from the page the window shows;
 * - a link the parser refuses opens nothing.
 *
 * The Electron side is behind {@link DeepLinkWindowHost}, so the rules are
 * unit-tested without a window (`__tests__/deep-link-navigation.test.ts`).
 */

import { parseAgentHarborUrl, getWebuiRoute, PROTOCOL_SCHEME } from './protocol-handler';

/** What the navigator needs from the app's main window. */
export interface DeepLinkWindowHost {
  /** Whether Electron's `ready` has fired (no window can exist before it). */
  isAppReady(): boolean;
  /** Whether the main window exists. */
  hasWindow(): boolean;
  /** Create the main window; it loads the WebUI and reports {@link DeepLinkNavigator.webuiLoaded}. */
  createWindow(): void;
  /** Restore, show and focus the main window. */
  revealWindow(): void;
  /** Load `url` in the main window. */
  loadUrl(url: string): void;
}

/** The outcome of one link or route, for the log and the tests. */
export type DeepLinkOutcome =
  | { kind: 'navigated'; url: string }
  | { kind: 'queued'; route: string }
  | { kind: 'refused'; error: string };

/**
 * A route the app may load: one absolute path on its own WebUI origin.
 *
 * Every route comes from `getWebuiRoute` or from the app itself, never from
 * link text, so this is a second line: a scheme-relative `//host`, a
 * backslash (which browsers read as `/`), whitespace or a control character
 * could change the origin `origin + route` names, and is refused. So is a
 * `.` or `..` path segment, plain or percent-encoded (`%2e`), which the
 * browser resolves away, so the route would name another page than it reads
 * (WHATWG URL "single-dot / double-dot URL path segment",
 * https://url.spec.whatwg.org/#double-dot-path-segment).
 */
export function isSafeWebuiRoute(route: string): boolean {
  if (!route.startsWith('/') || route.startsWith('//')) return false;
  // eslint-disable-next-line no-control-regex
  if (/[\\\s\u0000-\u001f\u007f]/.test(route)) return false;
  const path = route.split(/[?#]/, 1)[0] ?? '';
  return !path.split('/').some(segment => /^(?:\.|%2e){1,2}$/i.test(segment));
}

/**
 * The first `agent-harbor://` link in a command line, as the operating system
 * passes it to a launch (Windows, Linux) or to a second instance's argv.
 * Only an argument that starts with the scheme counts, matched without regard
 * to case because Windows may pass the scheme as the user typed it.
 */
export function findDeepLinkInArgv(argv: readonly string[]): string | null {
  const prefix = `${PROTOCOL_SCHEME}://`;
  return argv.find(arg => arg.slice(0, prefix.length).toLowerCase() === prefix) ?? null;
}

/**
 * Routes links and app requests to the main window (module docs).
 */
export class DeepLinkNavigator {
  /** The origin of the WebUI the window has loaded, once its first page loaded. */
  private webuiOrigin: string | null = null;
  /** A route waiting for the app, the window or its first WebUI page. */
  private pendingRoute: string | null = null;

  constructor(private readonly host: DeepLinkWindowHost) {}

  /** Handle one `agent-harbor://` link. */
  openUrl(url: string): DeepLinkOutcome {
    const result = parseAgentHarborUrl(url);
    if (!result.success) return { kind: 'refused', error: result.error };
    return this.openRoute(getWebuiRoute(result.action));
  }

  /** Show the main window on `route` (a WebUI path such as `/portal/account-limits`). */
  openRoute(route: string): DeepLinkOutcome {
    if (!isSafeWebuiRoute(route)) {
      return { kind: 'refused', error: `Not a WebUI route: ${JSON.stringify(route)}` };
    }
    if (!this.host.isAppReady()) {
      // macOS delivers a launch link as `open-url` before `ready`; the window
      // created at `ready` loads it.
      this.pendingRoute = route;
      return { kind: 'queued', route };
    }
    if (!this.host.hasWindow()) {
      this.webuiOrigin = null;
      this.pendingRoute = route;
      this.host.createWindow();
      if (this.host.hasWindow()) this.host.revealWindow();
      return { kind: 'queued', route };
    }
    this.host.revealWindow();
    if (this.webuiOrigin === null) {
      this.pendingRoute = route;
      return { kind: 'queued', route };
    }
    const target = `${this.webuiOrigin}${route}`;
    this.host.loadUrl(target);
    return { kind: 'navigated', url: target };
  }

  /**
   * The window's WebUI page at `webuiUrl` has loaded: later routes load on its
   * origin, and a route that was waiting loads now.
   */
  webuiLoaded(webuiUrl: string): DeepLinkOutcome | null {
    let origin: string;
    try {
      const parsed = new URL(webuiUrl);
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
      origin = parsed.origin;
    } catch {
      return null;
    }
    this.webuiOrigin = origin;
    const route = this.pendingRoute;
    if (route === null) return null;
    this.pendingRoute = null;
    const target = `${origin}${route}`;
    this.host.loadUrl(target);
    return { kind: 'navigated', url: target };
  }

  /** The main window closed: a new one loads the WebUI afresh. */
  windowClosed(): void {
    this.webuiOrigin = null;
  }

  /** The route waiting to be loaded, if any (for the log and the tests). */
  pending(): string | null {
    return this.pendingRoute;
  }
}
