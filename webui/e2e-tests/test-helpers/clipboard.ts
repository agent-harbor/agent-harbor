/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Page } from '@playwright/test';

/**
 * Browser-agnostic clipboard instrumentation for copy-path E2E tests.
 *
 * `context.grantPermissions(['clipboard-read', 'clipboard-write'])` is
 * Chromium-only. Playwright's Firefox backend maps just geolocation /
 * persistent-storage / push / notifications / screen-wake-lock and throws
 * `Unknown permission: clipboard-read` for anything else (see
 * `playwright-core/lib/server/firefox/ffBrowser.js`, `doGrantPermissions`).
 * No Firefox pref changes that: the throw happens client-side in Playwright's
 * own mapping, before any protocol message is sent, so
 * `dom.events.testing.asyncClipboard` is never consulted.
 *
 * That matters here because on macOS `start-servers.sh` substitutes Firefox
 * for Chromium (Chromium SIGBUSes on complex SolidJS pages on this platform),
 * so every spec relying on those grants is unrunnable on macOS.
 *
 * Rather than skip the copy path — the *product* capability is perfectly
 * testable, only Playwright's convenience API is missing — we replace
 * `navigator.clipboard` with a recording stub before page scripts run. This
 * removes the permission dependency AND lets tests assert the *value* that was
 * copied, which is strictly stronger than asserting only that a button label
 * flipped to "Copied!".
 *
 * Call before the `page.goto` it should apply to. `addInitScript` re-runs on
 * every navigation, so recorded writes reset per navigation.
 */
export interface ClipboardSpy {
  /** Values passed to `navigator.clipboard.writeText` since the last navigation. */
  writes(): Promise<string[]>;
  /** Most recent written value, or `undefined` if `writeText` was never called. */
  lastWrite(): Promise<string | undefined>;
}

declare global {
  interface Window {
    __ahClipboardWrites?: string[];
  }
}

export async function installClipboardSpy(page: Page): Promise<ClipboardSpy> {
  await page.addInitScript(() => {
    const writes: string[] = [];
    window.__ahClipboardWrites = writes;

    // Minimal Clipboard stand-in. `readText` mirrors the last write so any
    // round-trip assertion keeps working without the clipboard-read permission.
    const stub = {
      writeText: async (text: string) => {
        writes.push(String(text));
      },
      readText: async () => writes[writes.length - 1] ?? '',
    };

    // Product code dereferences `navigator.clipboard` at call time, so
    // redefining the property here is sufficient. `configurable: true` keeps
    // the stub replaceable and avoids throwing on browsers that already define
    // an own property for it.
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      get: () => stub,
    });
  });

  const writes = async (): Promise<string[]> =>
    page.evaluate(() => window.__ahClipboardWrites ?? []);

  return {
    writes,
    lastWrite: async () => {
      const all = await writes();
      return all[all.length - 1];
    },
  };
}
