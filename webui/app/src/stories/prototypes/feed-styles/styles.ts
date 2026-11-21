/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed styles of the prototype (feed-styles.md) and the contract every
 * renderer keeps.
 *
 * Renderer contract
 * -----------------
 * A renderer is a component `(props: FeedRendererProps) => JSX.Element`,
 * rendered inside the frame's scrolling feed column (`Frame`,
 * `[data-testid="proto-feed-scroll"][data-feed-proto][data-feed-style]`;
 * the author tokens of tokens.css are in scope). It
 *  - renders `props.items` in order, each item's `children` when
 *    `props.expansion.isExpanded(item.id)` (click a group / summary / hidden
 *    header to `toggle`), and an item's full text when
 *    `props.expansion.isFull(item.id)` (`… +N lines` calls `toggleFull`;
 *    `shownLines(item, expansion)` gives the lines to show);
 *  - puts `data-row-kind={item.kind}` and `data-row-id={item.id}` on the
 *    outermost element of every row (members too). The measurement script
 *    counts as top-level rows the `[data-row-kind]` elements with no
 *    `[data-row-kind]` ancestor, and the feed height as the scroll
 *    container's `scrollHeight` — so no extra wrapper may add height
 *    outside the rows except the style's own top/bottom padding;
 *  - does not scroll itself (the frame's column scrolls) unless it is
 *    `current`, whose production list has its own scroller;
 *  - takes the model as given: no re-deriving of authors, marks (FST-9:
 *    `item.showMark`), paths (FST-14: `item.subject` / `item.fullPath`) or
 *    clamps (`item.outputLines` / `item.moreLines`);
 *  - uses `ModelMark`, `PersonMark`, `AuthorMark`, `authorColor` and
 *    `authorTint` (marks.tsx) for authors, and only tokens (no raw hex)
 *    so dark and light both work;
 *  - logs nothing to the console.
 */

import type { Component } from 'solid-js';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ChatFeed } from './Chat';
import { CompactLogFeed } from './CompactLog';
import { CurrentFeed } from './Current';
import { DocumentFeed } from './Document';
import type { FeedItem } from './model';
import type { Expansion } from './useExpansion';

export type FeedStyleId = 'current' | 'compact-log' | 'chat' | 'document';

export const FEED_STYLE_IDS: readonly FeedStyleId[] = [
  'current',
  'compact-log',
  'chat',
  'document',
];

/** The session a feed shows, for the renderers that need more than the items (`current`). */
export interface FeedSource {
  sessionId: string;
  /** The events `items` were built from (wire events with the feed's file edits). */
  events: readonly unknown[];
  /** The session's model id, as the task page passes it. */
  agentModel?: string | undefined;
}

export interface FeedRendererProps {
  /** `toFeedItems(source.events, verbosity)`: the rows, a tree. */
  items: FeedItem[];
  /** 0 Summary, 1 Default, 2 Detailed, 3 Everything (AFP-AREQ4). */
  verbosity: Verbosity;
  /** The feed's expand/collapse state (one per rendered feed). */
  expansion: Expansion;
  source: FeedSource;
}

export const FEED_STYLES: Record<
  FeedStyleId,
  { label: string; render: Component<FeedRendererProps> }
> = {
  current: { label: 'Current (production)', render: CurrentFeed },
  'compact-log': { label: 'Compact log (A)', render: CompactLogFeed },
  chat: { label: 'Chat (B)', render: ChatFeed },
  document: { label: 'Document (C)', render: DocumentFeed },
};
