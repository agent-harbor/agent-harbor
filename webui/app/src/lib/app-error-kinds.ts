/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Classification of the errors that can reach the application error boundary.
 *
 * Two of them are not application bugs at all, and presenting them as one is
 * what turned two ordinary deployment states into a rendered crash page in
 * production:
 *
 *  - `unauthenticated` — the viewer is signed out, so the API answers 401. The
 *    remedy is the sign-in page, not an error report.
 *  - `stale-assets` — the browser is running an HTML shell from an older
 *    deployment, so the lazy chunks it names are gone. A CDN that serves the SPA
 *    shell for unknown paths (Cloudflare Pages does) answers those chunk
 *    requests with `text/html`, and the browser reports "Failed to load module
 *    script: Expected a JavaScript-or-Wasm module script but the server
 *    responded with a MIME type of text/html". The remedy is a reload.
 *
 * Everything else is `unknown` and must keep reporting itself verbatim.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { isUnauthorizedError } from './auth-redirect';

/** What the application error boundary is looking at. */
export type AppErrorKind = 'unauthenticated' | 'stale-assets' | 'unknown';

/**
 * Message fragments browsers use when a module script cannot be loaded or
 * executed. Matching on text is unavoidable: the browser reports these as plain
 * `TypeError`s with no structured cause, and the set is small and stable.
 */
const STALE_ASSET_MARKERS = [
  'failed to load module script',
  'failed to fetch dynamically imported module',
  'error loading dynamically imported module',
  'expected a javascript-or-wasm module script',
  'importing a module script failed',
  'dynamically imported module',
];

function errorText(error: unknown): string {
  if (typeof error === 'string') {
    return error;
  }
  if (typeof error === 'object' && error !== null) {
    const message = (error as { message?: unknown }).message;
    if (typeof message === 'string') {
      return message;
    }
  }
  return '';
}

/**
 * Whether the error says a JavaScript module could not be loaded.
 *
 * True for the MIME-type variant as well, because a CDN SPA fallback answers a
 * missing chunk with the HTML shell rather than a 404.
 */
export function isStaleAssetError(error: unknown): boolean {
  const text = errorText(error).toLowerCase();
  if (text.length === 0) {
    return false;
  }
  return STALE_ASSET_MARKERS.some(marker => text.includes(marker));
}

/** Classifies an error that reached the application error boundary. */
export function classifyAppError(error: unknown): AppErrorKind {
  if (isUnauthorizedError(error)) {
    return 'unauthenticated';
  }
  if (isStaleAssetError(error)) {
    return 'stale-assets';
  }
  return 'unknown';
}

/**
 * A human-readable one-line summary of an error, for the boundary's report.
 *
 * Never empty: an error with no message would otherwise render an explanation
 * with a blank where the cause should be.
 */
export function describeAppError(error: unknown): string {
  const text = errorText(error).trim();
  if (text.length > 0) {
    return text;
  }
  if (error === undefined || error === null || error instanceof Error) {
    // `String(new Error(''))` is the word "Error", which explains nothing.
    return format(t`An unknown error occurred.`);
  }
  return String(error);
}
