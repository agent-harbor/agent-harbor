/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The expand/collapse state every feed-style renderer shares (FST-12):
 * a group, turn summary or hidden run expands into its children on click;
 * a clamped output's `… +N lines` toggles the full text.
 */

import { createSignal } from 'solid-js';

import type { FeedItem } from './model';

export interface Expansion {
  /** Whether an item's children are shown (group, summary, hidden). */
  isExpanded(id: string): boolean;
  toggle(id: string): void;
  /** Whether an item's text is shown in full (its `+N lines` toggled). */
  isFull(id: string): boolean;
  toggleFull(id: string): void;
  /** Expand every expandable item in the tree (and show every text in full when `full`). */
  expandAll(items: readonly FeedItem[], full?: boolean): void;
  collapseAll(): void;
}

/** A fresh expansion state (one per rendered feed); nothing expanded. */
export function createExpansion(): Expansion {
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const [full, setFull] = createSignal<ReadonlySet<string>>(new Set());
  const flip = (set: ReadonlySet<string>, id: string) => {
    const next = new Set(set);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    return next;
  };
  return {
    isExpanded: id => expanded().has(id),
    toggle: id => setExpanded(set => flip(set, id)),
    isFull: id => full().has(id),
    toggleFull: id => setFull(set => flip(set, id)),
    expandAll: (items, showFull = false) => {
      const groups = new Set<string>();
      const texts = new Set<string>();
      const walk = (list: readonly FeedItem[]) => {
        for (const item of list) {
          if (item.children.length) groups.add(item.id);
          if (item.moreLines > 0) texts.add(item.id);
          walk(item.children);
        }
      };
      walk(items);
      setExpanded(groups);
      if (showFull) setFull(texts);
    },
    collapseAll: () => {
      setExpanded(new Set<string>());
      setFull(new Set<string>());
    },
  };
}

/** Alias for components: `const expansion = useExpansion();`. */
export const useExpansion = createExpansion;

/** The lines an item shows now: clamped, or all of them once its `+N lines` is toggled. */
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
