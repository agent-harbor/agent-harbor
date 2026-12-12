/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The halts popup's rows (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19,
 * § Halts popup): what the "N halts prevented" chip opens, the same rows the
 * TUI's halts popup shows (`crates/ah-tui/src/view/halts_popup.rs`,
 * `halts_popup_lines`).
 *
 * The rows are laid out from two things the server delivers and nothing else:
 *
 * - the session's published level, the non-zero leaves as keys and counts
 *   (`SessionPreventedHaltsEvent.leaves`; `specs/Prevented-Halts-Metric.md`
 *   PHM-AREQ1, § "Publication of the leaves"): nothing here counts;
 * - the leaf table, `GET /api/v1/analytics/prevented-halt-leaves`, which the
 *   server generates from the one table in code (§ "Leaf counters and their
 *   names"): nothing here spells a leaf's name, a group's name or a note.
 *
 * The rows, top to bottom (the TUI's rule):
 *
 * - one row per non-zero leaf, `<count> × <name>`, in the table's order;
 * - a source's group heading before its first leaf only when two or more of
 *   that source's leaves are non-zero; the leaves under it are `headed`;
 * - the group's note, when the table gives it one, whenever one of the
 *   group's leaves is non-zero: under the heading when the group is headed,
 *   otherwise right under its one leaf's row;
 * - `Nothing has been needed yet` alone when no leaf is non-zero;
 * - last, `Open analytics`.
 *
 * A published key the table does not hold (one a newer host counts), and
 * every key while the table has not arrived, is listed after the table's
 * leaves, in the order published, under its key: its count is still shown,
 * and no name is made up for it.
 */

import type {
  PreventedHaltLeafTable,
  SessionPreventedHaltLeafCount,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

/** The popup's accessible name and heading (§ Halts popup), in the current locale. */
export function haltsPopupTitle(): string {
  return format(t`Halts prevented`);
}

/** The one row of a session with no prevented halts (§ Halts popup). */
const nothingNeededRow = () => format(t`Nothing has been needed yet`);

/** The last row, which opens the Session Analytics session view (§ Halts popup). */
const openAnalyticsRow = () => format(t`Open analytics`);

/** One row of the halts popup. */
export interface HaltsPopupRow {
  /** What the row is; the view styles each kind. */
  kind: 'heading' | 'note' | 'leaf' | 'nothing' | 'openAnalytics';
  /** The row's text as the popup writes it (`<count> × <name>` for a leaf). */
  text: string;
  /** A leaf under its group's heading (indented). Leaves only. */
  headed?: boolean;
}

/** A leaf as a publication carries it, once read and checked. */
export type PublishedLeaf = SessionPreventedHaltLeafCount;

/**
 * The halts popup's rows for the published `leaves`, named from `table`
 * (`undefined` while it has not arrived, or when it could not be read: every
 * leaf is then listed under its key).
 */
export function haltsPopupRows(
  leaves: readonly PublishedLeaf[],
  table: PreventedHaltLeafTable | undefined,
): HaltsPopupRow[] {
  const shown = leaves.filter(entry => entry.count > 0);
  const order = new Map(table?.leaves.map((leaf, index) => [leaf.key, index]) ?? []);
  const leafOf = (key: string) => table?.leaves.find(leaf => leaf.key === key);
  const groupOf = (key: string) => {
    const leaf = leafOf(key);
    return leaf ? table?.groups.find(group => group.key === leaf.group) : undefined;
  };
  // The table's leaves in its order; a key it does not hold after them, in
  // the order published (`Array.prototype.sort` is stable).
  const ordered = [...shown].sort(
    (a, b) =>
      (order.get(a.leaf) ?? Number.MAX_SAFE_INTEGER) -
      (order.get(b.leaf) ?? Number.MAX_SAFE_INTEGER),
  );
  // How many shown leaves a group has: a group is headed at two.
  const members = (groupKey: string) =>
    shown.filter(entry => leafOf(entry.leaf)?.group === groupKey).length;

  const rows: HaltsPopupRow[] = [];
  const headed = new Set<string>();
  for (const entry of ordered) {
    const group = groupOf(entry.leaf);
    const headedGroup = group && members(group.key) >= 2 ? group : undefined;
    if (headedGroup && !headed.has(headedGroup.key)) {
      headed.add(headedGroup.key);
      rows.push({ kind: 'heading', text: headedGroup.name });
      if (headedGroup.note) rows.push({ kind: 'note', text: headedGroup.note });
    }
    const name = leafOf(entry.leaf)?.name ?? entry.leaf;
    rows.push({
      kind: 'leaf',
      text: `${entry.count} × ${name}`,
      headed: headedGroup !== undefined,
    });
    // A group's only non-zero leaf has no heading to carry the group's note,
    // so the note follows the leaf's row.
    if (!headedGroup && group?.note) rows.push({ kind: 'note', text: group.note });
  }
  if (rows.length === 0) rows.push({ kind: 'nothing', text: nothingNeededRow() });
  rows.push({ kind: 'openAnalytics', text: openAnalyticsRow() });
  return rows;
}

/**
 * The name of each leaf key in `table`, for a surface that labels leaf keys
 * (the analytics view's `leaf=<key>` buckets); a key the table does not hold
 * keeps its key.
 */
export function leafName(key: string, table: PreventedHaltLeafTable | undefined): string {
  return table?.leaves.find(leaf => leaf.key === key)?.name ?? key;
}
