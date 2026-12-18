/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI styles of activity-feed-gui.md FST-B-25 (the operator, 2026-11-22:
 * "Executive, Compact (cross-event coalescing), Detailed, Full") and how
 * the feed maps them onto the verbosity levels (AFP-AREQ4) the
 * renderers that ignore `guiStyle` still read.
 */

import { format, t } from '../../l10n';
import type { Verbosity } from '../activity-presentation.js';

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

/** The styles; `initial`, `label`, `qualifier` and `description` are getters, read in the current locale. */
export const GUI_STYLES: Record<GuiStyle, GuiStyleInfo> = {
  executive: {
    id: 'executive',
    get initial() {
      return format(t({ ctx: 'the one-letter mark of the Executive activity feed style' })`E`);
    },
    get label() {
      return format(t({ ctx: 'activity feed style' })`Executive`);
    },
    get description() {
      return format(t`A summary per finished turn; its work on demand`);
    },
  },
  compact: {
    id: 'compact',
    get initial() {
      return format(t({ ctx: 'the one-letter mark of the Compact activity feed style' })`C`);
    },
    get label() {
      return format(t({ ctx: 'activity feed style' })`Compact`);
    },
    get qualifier() {
      return format(t`cross-event coalescing`);
    },
    get description() {
      return format(t`Messages; each run of tool work in one row`);
    },
  },
  detailed: {
    id: 'detailed',
    get initial() {
      return format(t({ ctx: 'the one-letter mark of the Detailed activity feed style' })`D`);
    },
    get label() {
      return format(t({ ctx: 'activity feed style' })`Detailed`);
    },
    get description() {
      return format(t`Every tool call on its own row, longer outputs`);
    },
  },
  full: {
    id: 'full',
    get initial() {
      return format(t({ ctx: 'the one-letter mark of the Full activity feed style' })`F`);
    },
    get label() {
      return format(t({ ctx: 'activity feed style' })`Full`);
    },
    get description() {
      return format(t`Detailed, plus technical events, full outputs`);
    },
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
