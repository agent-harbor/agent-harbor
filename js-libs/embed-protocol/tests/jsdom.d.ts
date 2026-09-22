/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Minimal ambient declarations for `jsdom`.
 *
 * `jsdom` ships no types and `@types/jsdom` is not a dependency of this
 * workspace. Rather than add one (and a network install) for a surface of two
 * members, this declares exactly what `t_embed_never_reads_parent_origin` uses.
 *
 * Declaring the narrow surface is also the better outcome: the runtime test's
 * whole point is that the embed touches nothing but `addEventListener`,
 * `dispatchEvent` and the message event's own members, and a hand-written
 * declaration makes reaching for more a compile error rather than an `any`.
 */

declare module 'jsdom' {
  export interface JSDOMOptions {
    pretendToBeVisual?: boolean;
  }

  export class JSDOM {
    constructor(html?: string, options?: JSDOMOptions);
    readonly window: Window & typeof globalThis;
  }
}
