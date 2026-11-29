/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed view's props (specs/Design-System/WebUI/activity-feed-gui.md).
 */

import type { JSX } from 'solid-js';

import type { Verbosity } from '../../lib/activity-presentation.js';
import type { FeedItem } from '../../lib/activity-feed/feed-items.js';
import type { GuiStyle } from '../../lib/activity-feed/gui-styles.js';
import type { Expansion } from './expansion.js';
import type { LinkedText } from './ActivityFeedView.js';
import type { OpenFileLinkHandler } from '../task-details/LinkifiedText.js';
import type { LinkSpan } from '../../lib/hit-test.js';

/** The session a feed shows. */
export interface FeedSource {
  sessionId: string;
  /** The events `items` were built from. */
  events: readonly unknown[];
  /** The session's model id, as the task page passes it. */
  agentModel?: string | undefined;
}

/** The spacing setting (FST-B-52): line height, paragraph and row gaps. */
export const FEED_SPACINGS = ['tight', 'comfortable', 'relaxed'] as const;
export type FeedSpacing = (typeof FEED_SPACINGS)[number];

/** The time / avatar treatments (FST-B-36/37/38); `t1` is the product's. */
export const TIME_VARIANTS = ['t1', 't2', 't3', 't4'] as const;
export type TimeVariant = (typeof TIME_VARIANTS)[number];

export interface ActivityFeedViewProps {
  /** `toFeedItems(source.events, verbosity)`: the rows, a tree. */
  items: FeedItem[];
  /** 0 Summary, 1 Default, 2 Detailed, 3 Everything (AFP-AREQ4). */
  verbosity: Verbosity;
  /** The feed's expand/collapse state (one per rendered feed). */
  expansion: Expansion;
  source: FeedSource;
  /** Open the LLM view at a moment. */
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  /** Open the LLM view at the exchange that produced an entry (FST-B-12/27). */
  onOpenExchange?: ((exchangeId: string) => void) | undefined;
  /** The GUI style (FST-B-25); undefined = Compact. */
  guiStyle?: GuiStyle | undefined;
  /** FST-B-36/37: how times and avatars sit; undefined = `t1`. */
  timeVariant?: TimeVariant | undefined;
  /** FST-B-52: the current GUI style's spacing; undefined = `comfortable`. */
  spacing?: FeedSpacing | undefined;
  /**
   * The production card for a row the feed draws as a card (an open
   * question, a plan, an LLM request, a sub-agent or orchestration event);
   * undefined draws the feed's own row.
   */
  renderCard?: ((item: FeedItem) => JSX.Element | undefined) | undefined;
  /** Before every top-level row but the first (the branch insertion points). */
  beforeRow?: ((item: FeedItem, index: number) => JSX.Element) | undefined;
  /** A row after the fork point: dimmed. */
  isDimmed?: ((item: FeedItem) => boolean) | undefined;
  /** The id of the page's activity card a row's main event made (`data-card-id`). */
  cardIdOf?: ((item: FeedItem) => string | undefined) | undefined;
  /** A row's text with its detected file-path links (M6 click-to-open). */
  linked?: ((item: FeedItem) => LinkedText | undefined) | undefined;
  /**
   * The file links on a displayed line of event text (a tool's output, a log
   * line): the annotation stage's marks, keyed by the line's text
   * (`EventTextMarks.fileLinksOnLine`). Empty when the line has none.
   */
  lineLinks?: ((line: string) => LinkSpan[]) | undefined;
  /** A file-path link was clicked. */
  onOpenFileLink?: OpenFileLinkHandler | undefined;
  /**
   * The scroll container. With it, a long session is a virtual list (only
   * the rows near the viewport render, FST-B-55) and `seek` scrolls.
   */
  scroller?: (() => HTMLElement | undefined) | undefined;
  /** A seek to a moment (a new object per seek): the row at or after it goes to the top. */
  seek?: { at: number } | undefined;
  /** The row a seek landed on. */
  onSeeked?: ((rowId: string) => void) | undefined;
  /**
   * A top-level row the virtual list keeps rendered wherever the viewport
   * is: the row the pending fork's composer stands before, so its sticky
   * card never leaves the DOM (TDP-AREQ7, FST-B-57).
   */
  keepRowId?: string | undefined;
}
