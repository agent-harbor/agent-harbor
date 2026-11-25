/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The part of jsdom (no published types here) that feedback-kit.test.ts uses:
 * a page in a window of its own, its scripts run.
 */

declare module 'jsdom' {
  export class JSDOM {
    constructor(
      html: string,
      options?: { url?: string; runScripts?: 'dangerously' | 'outside-only' },
    );
    readonly window: Window & typeof globalThis & { eval(code: string): unknown };
  }
}
