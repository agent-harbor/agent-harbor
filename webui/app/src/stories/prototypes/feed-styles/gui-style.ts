/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI styles of feed-styles.md FST-B-25 (the operator, 2026-11-22:
 * "Executive, Compact (cross-event coalescing), Detailed, Full") and how
 * the prototype maps them onto the verbosity levels (AFP-AREQ4) the
 * renderers that ignore `guiStyle` still read.
 */

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

export type GuiStyle = 'executive' | 'compact' | 'detailed' | 'full';

export const GUI_STYLE_IDS: readonly GuiStyle[] = ['executive', 'compact', 'detailed', 'full'];

export interface GuiStyleInfo {
  id: GuiStyle;
  /** The nested box's letter. */
  initial: string;
  label: string;
  /** A qualifier shown after the label in the menu. */
  qualifier?: string;
  /** The menu's one line. */
  description: string;
}

export const GUI_STYLES: Record<GuiStyle, GuiStyleInfo> = {
  executive: {
    id: 'executive',
    initial: 'E',
    label: 'Executive',
    description: 'A summary per finished turn; its work on demand',
  },
  compact: {
    id: 'compact',
    initial: 'C',
    label: 'Compact',
    qualifier: 'cross-event coalescing',
    description: 'Messages; each run of tool work in one row',
  },
  detailed: {
    id: 'detailed',
    initial: 'D',
    label: 'Detailed',
    description: 'Every tool call on its own row, longer outputs',
  },
  full: {
    id: 'full',
    initial: 'F',
    label: 'Full',
    description: 'Detailed, plus technical events, full outputs',
  },
};

/** The verbosity a style stands for (renderers that ignore `guiStyle`). */
export const VERBOSITY_FOR_STYLE: Record<GuiStyle, Verbosity> = {
  executive: 0,
  compact: 1,
  detailed: 2,
  full: 3,
};

export const STYLE_FOR_VERBOSITY: Record<Verbosity, GuiStyle> = {
  0: 'executive',
  1: 'compact',
  2: 'detailed',
  3: 'full',
};

/**
 * The verbosity the feed's items are built at: Executive's turn summaries
 * expand to the turn in the Compact form (FST-B-19), so its items are
 * Default's.
 */
export const ITEMS_VERBOSITY_FOR_STYLE: Record<GuiStyle, Verbosity> = {
  ...VERBOSITY_FOR_STYLE,
  executive: 1,
};
