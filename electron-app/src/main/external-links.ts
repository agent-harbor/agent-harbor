/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Opening external links from the main window in the user's browser.
 *
 * The app denies every `window.open` / `target="_blank"` request by default
 * (see the `web-contents-created` hook in `index.ts`), so a link in the WebUI
 * such as a citation in a chat-history transcript, or "Open in provider",
 * did nothing when clicked. The main window instead hands http(s) links to
 * the OS default browser via `shell.openExternal`, and still never creates an
 * Electron window for them.
 *
 * Only the main window gets this: automation windows host third-party pages
 * whose links must not reach the user's browser. Only `http:` and `https:`
 * pass, because `shell.openExternal` launches the handler registered for any
 * scheme (`file:`, `smb:`, custom app schemes), which would let page content
 * open local files or start other applications. See
 * https://www.electronjs.org/docs/latest/tutorial/security#15-do-not-use-shellopenexternal-with-untrusted-content
 */

/** Where Help → Report Issue, and the Background Process status dialog, send the user. */
export const REPORT_ISSUE_URL = 'https://github.com/agent-harbor/agent-harbor/issues';

/** The schemes the main window may open in the system browser. */
const EXTERNAL_SCHEMES = new Set(['http:', 'https:']);

/**
 * Returns the normalized URL to open externally, or `null` when `rawUrl` is
 * not an absolute http(s) URL. Credentials embedded in the URL are rejected:
 * they are a phishing pattern (`https://trusted.example@evil.example/`) and
 * never needed by a transcript link.
 */
export function externalLinkTarget(rawUrl: string): string | null {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return null;
  }
  if (!EXTERNAL_SCHEMES.has(url.protocol)) return null;
  if (url.username !== '' || url.password !== '') return null;
  return url.href;
}

/** The subset of `WebContents` this module needs, injectable for tests. */
export interface WindowOpenHost {
  setWindowOpenHandler(handler: (details: { url: string }) => { action: 'deny' }): void;
}

/**
 * Installs a window-open handler on `contents` that opens http(s) links with
 * `openExternal` and denies every new Electron window. `openExternal` errors
 * are reported through `onError` rather than thrown, because the handler runs
 * inside Electron's event dispatch.
 */
export function routeWindowOpensToBrowser(
  contents: WindowOpenHost,
  openExternal: (url: string) => Promise<void>,
  onError: (url: string, error: unknown) => void = (url, error) =>
    console.error(`[main] Failed to open external link ${url}:`, error),
): void {
  contents.setWindowOpenHandler(({ url }) => {
    const target = externalLinkTarget(url);
    if (target !== null) {
      openExternal(target).catch((error: unknown) => onError(target, error));
    }
    return { action: 'deny' };
  });
}
