/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The expand/collapse state every feed-style renderer shares: the expansion
 * ladder of FST-24. Every item steps
 *
 *   0 rest     as the level shows it (clamped output, one-line group);
 *   1 open     the full text / output / diff, a group's members, a
 *              pipeline's stages;
 *   2 details  the facts panel (`DetailPanel`, FST-25);
 *   3 raw      the raw wire event(s) (`RawEvent`).
 *
 * The round-1/2 API maps onto the ladder: `isExpanded` and `isFull` are
 * "level ≥ 1" (a group's members and a text's `… +N lines` are both step
 * 1), `toggle` and `toggleFull` go 0 ⇄ 1 (from 2 or 3 they collapse to 0).
 * Keyboard (Disclosure.tsx): Enter / Space on the row's disclosure steps,
 * Escape on the row collapses to 0.
 */

import { createSignal } from 'solid-js';

import type { FeedItem } from '../../lib/activity-feed/feed-items.js';

/** The ladder's steps (FST-24). */
export type ExpansionLevel = 0 | 1 | 2 | 3;

export const LEVEL_NAMES = ['rest', 'open', 'details', 'raw'] as const;

export interface Expansion {
  /** The item's step on the ladder (0 when never touched). */
  level(id: string): ExpansionLevel;
  setLevel(id: string, level: number): void;
  /** One step forward; from 3 back to 0. */
  step(id: string): void;
  /** Whether an item's children are shown (group, summary, hidden): level ≥ 1. */
  isExpanded(id: string): boolean;
  /** 0 → 1, else → 0. */
  toggle(id: string): void;
  /** Whether an item's text is shown in full (its `+N lines` toggled): level ≥ 1. */
  isFull(id: string): boolean;
  /** Same as `toggle` (one ladder). */
  toggleFull(id: string): void;
  /** Open (level ≥ 1) every expandable item in the tree, and every clamped text when `full`. */
  expandAll(items: readonly FeedItem[], full?: boolean): void;
  collapseAll(): void;
}

const clampLevel = (n: number): ExpansionLevel =>
  (Number.isFinite(n) ? Math.min(3, Math.max(0, Math.trunc(n))) : 0) as ExpansionLevel;

/** A fresh expansion state (one per rendered feed); everything at rest. */
export function createExpansion(): Expansion {
  const [levels, setLevels] = createSignal<ReadonlyMap<string, ExpansionLevel>>(new Map());
  const level = (id: string): ExpansionLevel => levels().get(id) ?? 0;
  const setLevel = (id: string, n: number) =>
    setLevels(map => {
      const next = new Map(map);
      const value = clampLevel(n);
      if (value === 0) next.delete(id);
      else next.set(id, value);
      return next;
    });
  const toggle = (id: string) => setLevel(id, level(id) === 0 ? 1 : 0);
  return {
    level,
    setLevel,
    step: id => setLevel(id, (level(id) + 1) % 4),
    isExpanded: id => level(id) >= 1,
    toggle,
    isFull: id => level(id) >= 1,
    toggleFull: toggle,
    expandAll: (items, showFull = false) => {
      const next = new Map<string, ExpansionLevel>();
      const walk = (list: readonly FeedItem[]) => {
        for (const item of list) {
          if (item.children.length || (showFull && item.moreLines > 0)) {
            next.set(item.id, Math.max(1, level(item.id)) as ExpansionLevel);
          }
          walk(item.children);
        }
      };
      walk(items);
      setLevels(next);
    },
    collapseAll: () => setLevels(new Map()),
  };
}

/**
 * The same expansion, calling `beforeOpen` before each change that opens an
 * item further (a higher step on the ladder, or `expandAll`); a collapse
 * calls nothing. The task page's feed uses it to leave follow mode before a
 * row expands, so the row's header keeps its place on screen instead of the
 * feed scrolling to the new bottom (activity-feed-gui.md FST-B-55, and the
 * FST-B-24 round-4 note: staying pinned to the bottom moved the text).
 */
export function openingExpansion(expansion: Expansion, beforeOpen: () => void): Expansion {
  const opening = (id: string, next: number) => {
    if (clampLevel(next) > expansion.level(id)) beforeOpen();
  };
  return {
    ...expansion,
    setLevel: (id, level) => {
      opening(id, level);
      expansion.setLevel(id, level);
    },
    step: id => {
      opening(id, (expansion.level(id) + 1) % 4);
      expansion.step(id);
    },
    toggle: id => {
      if (expansion.level(id) === 0) beforeOpen();
      expansion.toggle(id);
    },
    toggleFull: id => {
      if (expansion.level(id) === 0) beforeOpen();
      expansion.toggleFull(id);
    },
    expandAll: (items, full) => {
      beforeOpen();
      expansion.expandAll(items, full);
    },
  };
}

/** Alias for components: `const expansion = useExpansion();`. */
export const useExpansion = createExpansion;

/** The lines an item shows now: clamped, or all of them once it is open (level ≥ 1). */
export function shownLines(
  item: FeedItem,
  expansion: Expansion,
): { lines: string[]; more: number; stderr: boolean[] } {
  if (expansion.isFull(item.id) || item.moreLines === 0) {
    return { lines: item.allLines, more: 0, stderr: item.stderrLines };
  }
  return {
    lines: item.outputLines,
    more: item.moreLines,
    stderr: item.stderrLines.slice(0, item.outputLines.length),
  };
}
