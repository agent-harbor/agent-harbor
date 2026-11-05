/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Which item pages stay mounted (specs/WebUI-Task-Details-Page.md, TDP-AREQ1).
 * The operator: "when I click the Next button, this is an immediate change
 * (just something in the DOM gets hidden and another thing gets unhidden)".
 *
 * The cache holds at most three entries, keyed by session id: the item on
 * screen, the one Next opens and the one Prev opens. It never decides order:
 * the next and previous ids are the inbox selector's answers. An entry that is
 * still wanted keeps its place (its page is not rebuilt); an entry that is no
 * longer wanted is dropped, which disposes its page.
 */

import { createMemo, type Accessor } from 'solid-js';

export interface WarmItemCacheOptions {
  /** The route's id: the item on screen. */
  shown: Accessor<string | undefined>;
  /** The id Next would open, if any (the selector's answer). */
  next: Accessor<string | null>;
  /** The id Prev would open, if any. */
  prev: Accessor<string | null>;
  /**
   * The id the inbox is opening right now (Prev / Next was pressed and the
   * route has not reached it yet). The selector's answers already moved on to
   * the item after it, so without this the entry about to be shown would be
   * dropped for the moment before the route arrives.
   */
  opening?: Accessor<string | null>;
}

export interface WarmItemCache {
  /** The ids to keep mounted, in a stable order (kept entries first, new ones last). */
  entries: Accessor<readonly string[]>;
  /** Whether `id` is the item on screen. */
  isShown(id: string): boolean;
}

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

export function createWarmItemCache(options: WarmItemCacheOptions): WarmItemCache {
  const entries = createMemo<readonly string[]>(previous => {
    const wanted = [
      options.shown(),
      options.opening?.() ?? null,
      options.next(),
      options.prev(),
    ].filter(
      (id, index, all): id is string =>
        id !== undefined && id !== null && all.indexOf(id) === index,
    );
    const kept = previous.filter(id => wanted.includes(id));
    const added = wanted.filter(id => !kept.includes(id));
    const result = [...kept, ...added];
    // The same ids in the same order: hand back the old array so nothing downstream re-runs.
    return sameIds(previous, result) ? previous : result;
  }, []);
  return { entries, isShown: id => options.shown() === id };
}
