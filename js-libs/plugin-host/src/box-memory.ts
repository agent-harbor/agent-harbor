// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The TUI boxes the host keeps for its plugins (PF-AREQ3,
 * `specs/Plugin-Framework.md` § Box size).
 *
 * `ah-tui` reports the real size of each TUI contribution's box as
 * `contribution/resize { contributionId, surface: "tui", box: { w, h } }` after
 * the contribution's first frame and on every change; the server forwards it
 * and replays the last one to a new host generation right after its `hello`.
 * The host keeps the last box per tenant and contribution, delivers each to the
 * plugin's worker as a `contribution/event` of `type: "resize"` with
 * `value: { w, h }`, and delivers the kept ones to a worker once it has
 * activated, so a worker that starts after its box arrived still learns it.
 *
 * Pure bookkeeping: no I/O, no worker handles.
 */

import type { ContributionEvent } from './plugin-api.js';

/** A box size in terminal cells: columns × rows. */
export interface TuiBox {
  w: number;
  h: number;
}

/** A box the host keeps: whose it is and its size. */
export interface KeptBox {
  /** The tenant the server tagged the box with; `undefined` when it named none. */
  tenant: string | undefined;
  contributionId: string;
  surface: 'web' | 'tui';
  box: TuiBox;
}

/** The largest box side the wire allows (the core's `u16`). */
const MAX_SIDE = 0xffff;

/**
 * Read a wire `box` value: an object with positive integer `w` and `h` no larger
 * than the core's `u16`. Anything else is not a box (`undefined`), so a plugin is
 * never told a size it cannot lay out for.
 */
export function parseBox(value: unknown): TuiBox | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined;
  const { w, h } = value as { w?: unknown; h?: unknown };
  const side = (n: unknown): n is number =>
    typeof n === 'number' && Number.isInteger(n) && n > 0 && n <= MAX_SIDE;
  return side(w) && side(h) ? { w, h } : undefined;
}

/** The plugin id a contribution id names (`{pluginId}:{local}`). */
export function pluginOfContribution(contributionId: string): string {
  const at = contributionId.indexOf(':');
  return at === -1 ? contributionId : contributionId.slice(0, at);
}

/** The `contribution/event` that tells a plugin's worker one of its boxes. */
export function resizeEvent(kept: KeptBox): ContributionEvent {
  return {
    contributionId: kept.contributionId,
    surface: kept.surface,
    type: 'resize',
    value: { w: kept.box.w, h: kept.box.h },
  };
}

/**
 * The most boxes the host keeps (the server keeps as many). A box for a new
 * `(tenant, contribution)` beyond it evicts the least recently reported one, so
 * a stream of made-up contribution ids cannot grow the memory without bound.
 */
export const MAX_KEPT_BOXES = 1024;

/** The last box per `(tenant, contribution)`, at most {@link MAX_KEPT_BOXES}. */
export class BoxMemory {
  /** In report order, least recent first (a re-report moves a box last). */
  private readonly boxes = new Map<string, KeptBox>();

  constructor(private readonly limit: number = MAX_KEPT_BOXES) {}

  /** How many boxes are kept. */
  get size(): number {
    return this.boxes.size;
  }

  /**
   * Keep `kept` as its contribution's box for its tenant, replacing the one
   * before it (the last report wins, whichever viewer sent it). Returns whether
   * the kept box changed.
   */
  record(kept: KeptBox): boolean {
    const key = `${kept.tenant ?? ''}\u0000${kept.contributionId}`;
    const before = this.boxes.get(key);
    const copy: KeptBox = { ...kept, box: { w: kept.box.w, h: kept.box.h } };
    this.boxes.delete(key);
    if (this.boxes.size >= this.limit) {
      const oldest = this.boxes.keys().next();
      if (!oldest.done) this.boxes.delete(oldest.value);
    }
    this.boxes.set(key, copy);
    return !before || before.box.w !== copy.box.w || before.box.h !== copy.box.h;
  }

  /**
   * The kept boxes a worker of `pluginId` running for `tenant` (`undefined`: the
   * shared execution) is to be told once it has activated: its plugin's boxes
   * tagged with that tenant, and the ones tagged with none (the single-tenant
   * default, which any worker of the plugin receives).
   */
  forWorker(pluginId: string, tenant: string | undefined): KeptBox[] {
    return [...this.boxes.values()].filter(
      k =>
        pluginOfContribution(k.contributionId) === pluginId &&
        (k.tenant === undefined || k.tenant === tenant),
    );
  }
}
