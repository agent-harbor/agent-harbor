/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main window's loading state (DAPP-AREQ2, `specs/Agent-Harbor-GUI.md`
 * § "The App Works and Shows the Fleet").
 *
 * The main window used to stay empty until `ah webui` was ready and the GUI
 * token obtained, and then appeared on the WebUI's near-black page colour
 * while the WebUI fetched its first data: the operator saw "a black screen
 * for quite some time". The window now loads this page at once and is shown
 * on its first paint. It draws the Agent Harbor mark and a status line on the
 * WebUI's page colour, so the hand-over to the WebUI does not flash.
 *
 * The page is a `data:` URL built here, so nothing has to be packaged for it
 * (compare `bundle-files.json`), and it has no script: the main process sets
 * the status line through {@link loadingStatusScript}. A pure module: no
 * Electron import, so the unit tests load it directly.
 */

import { AH_DOT_RADIUS_RATIO, AH_LOGO_DOTS } from './tray-activity';

/**
 * The WebUI's page colour in its default theme on a dark OS: Graphite, what
 * `system` shows there (Themes.md THM-5a), `--surface-page` in
 * webui/app/src/app.css.
 */
export const LOADING_PAGE_BACKGROUND = '#181818';

/** The status line while `ah webui` starts. */
export const LOADING_STATUS_STARTING = 'Starting Agent Harbor…';

/** The DOM id of the status line, which {@link loadingStatusScript} updates. */
export const LOADING_STATUS_ELEMENT_ID = 'ah-loading-status';

/**
 * The logo gradient, top to bottom (`specs/Brand-Style-Guide.md` § "Logo
 * Gradient"), one colour per dot of the 13-dot mark; the last colour repeats
 * for the bottom dot, as the guide gives 12.
 */
const LOGO_GRADIENT = [
  '#76C6FA',
  '#75FBF6',
  '#81C9FA',
  '#94CCF9',
  '#69C2F9',
  '#79C7F9',
  '#A3CFFA',
  '#BBD3FA',
  '#86CAF9',
  '#9BCDFA',
  '#B4D2FA',
  '#ABD1FA',
  '#ABD1FA',
];

/** Near-white logo text (`specs/Brand-Style-Guide.md`). */
const LOGO_TEXT = '#FCFFFE';

/** The mark as inline SVG, `size` CSS pixels square. */
export function logoMarkSvg(size: number): string {
  const half = size / 2;
  const radius = AH_DOT_RADIUS_RATIO * half;
  // Dots are centred at ±0.82 of the half-width; scale so the outer dots fit.
  const scale = (half - radius) / 0.82;
  const circles = AH_LOGO_DOTS.map(
    (dot, index) =>
      `<circle cx="${(half + dot.x * scale).toFixed(2)}" cy="${(half + dot.y * scale).toFixed(2)}" r="${radius.toFixed(2)}" fill="${LOGO_GRADIENT[index]}"/>`,
  ).join('');
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}" aria-hidden="true">${circles}</svg>`;
}

/** Escape text for an HTML text node or a quoted attribute. */
export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/** The loading page's HTML. */
export function loadingPageHtml(appName: string, status: string = LOADING_STATUS_STARTING): string {
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>${escapeHtml(appName)}</title>
<style>
  html, body { margin: 0; height: 100%; background: ${LOADING_PAGE_BACKGROUND}; color: ${LOGO_TEXT}; }
  body {
    display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 20px;
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', system-ui, sans-serif;
    -webkit-user-select: none; user-select: none; -webkit-app-region: drag;
  }
  .mark { animation: breathe 2.4s ease-in-out infinite; }
  .name { font-size: 20px; font-weight: 700; letter-spacing: 0.02em; }
  .status { font-size: 13px; color: #9aa4b8; min-height: 1.2em; }
  @keyframes breathe { 0%, 100% { opacity: 1; } 50% { opacity: 0.6; } }
  @media (prefers-reduced-motion: reduce) { .mark { animation: none; } }
</style>
</head>
<body data-testid="app-loading">
  <div class="mark">${logoMarkSvg(96)}</div>
  <div class="name">${escapeHtml(appName)}</div>
  <div class="status" id="${LOADING_STATUS_ELEMENT_ID}" data-testid="app-loading-status" role="status" aria-live="polite">${escapeHtml(status)}</div>
</body>
</html>`;
}

/**
 * An HTML document as a `data:` URL for `BrowserWindow.loadURL`. The document
 * is percent-encoded: in an unencoded `data:text/html,` URL the first `#`
 * (a colour such as `#f5f5f5`) starts the fragment and cuts the page off
 * there, which is how the app's error page lost its error details.
 */
export function htmlDataUrl(html: string): string {
  return `data:text/html;charset=utf-8,${encodeURIComponent(html)}`;
}

/** The loading page as a URL for `BrowserWindow.loadURL`. */
export function loadingPageUrl(appName: string, status?: string): string {
  return htmlDataUrl(loadingPageHtml(appName, status));
}

/**
 * JavaScript that sets the loading page's status line to `status`, for
 * `webContents.executeJavaScript`. The text is passed as a JSON string
 * literal, so no status text can inject code; on any other page the script
 * finds no status line and does nothing.
 */
export function loadingStatusScript(status: string): string {
  return `(() => { const el = document.getElementById(${JSON.stringify(LOADING_STATUS_ELEMENT_ID)}); if (el) el.textContent = ${JSON.stringify(status)}; })();`;
}
