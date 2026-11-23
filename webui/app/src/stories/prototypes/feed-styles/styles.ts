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
 *
 * Round 3 (feed-styles.md §0, FST-21..28): times, the expansion ladder,
 * pipelines. Building blocks: `FeedTime` (FeedTime.tsx), `FeedDisclosure`,
 * `feedRowProps` (FeedLadder.tsx) and production's `CommandLine` (round 4;
 * the details panel, raw event and stage table left with the document
 * style); their look is set by the `--fd-*` variables of
 * feed-detail.css, which a style overrides on its scroller. A renderer
 *  - spreads `feedRowProps(item, expansion)` on the outermost element of
 *    every row (members too): `data-feed-row`, `data-row-id`,
 *    `data-row-kind`, `data-fd-level` (the row's ladder step 0..3),
 *    `data-pipeline` (`wire` | `parsed`, on rows with `item.pipeline`), and
 *    Escape collapsing the row;
 *  - gives every row a disclosure button carrying `data-fd-disclosure`
 *    (`FeedDisclosure`) that steps the ladder: 0 rest → 1 open (full text,
 *    output, diff, members, pipeline stages; `expansion.isFull` /
 *    `isExpanded`) → 0 (chat: `maxLevel` 1).
 *    The button makes the row focusable, so `:focus-within` reveals its
 *    time; a row without one needs `tabindex="0"`;
 *  - renders `FeedTime` on every row that has a time, `newest` on the row
 *    whose id is `newestItemId(props.items)` (always visible; the others
 *    on hover / focus, in a slot that exists at rest: no layout shift);
 * The capture script (dc-fst/shoot-page.mjs) relies on exactly these
 * attributes and test ids (`fd-time`, `fd-details`, `fd-raw`,
 * `fd-pipeline`, `fd-pipeline-stage`), plus `data-pipeline-kind`
 * (`pipeline` | `chain`), `data-pipeline-failed` and `data-pipeline-skipped`
 * on pipeline rows (all from `feedRowProps`).
 *
 * Round 3, iteration 2 (shared fixes):
 *  - The answer shown once. An answered question whose answer arrived as a
 *    human input carries `question.answerText` (the text), `answeredBy`,
 *    `answerItemId` (the user item carrying it) and `answerChoice` (the
 *    index of the choice the answer picks, when one does); that user item
 *    has `answerOf` = the question's id. A renderer shows the answer once:
 *    inside the question (and skips or folds the `answerOf` user item —
 *    its time and author are those of `answeredBy`), or as the user item
 *    (and the question only says "answered by …"). `question.answer` stays
 *    as an alias of `answerText`.
 *  - A shell pipeline or chain is a `command` entry (`kind` and `category`
 *    `command`, whatever its first stage is; production files `rg … | sort`
 *    under `search`). Facts: `Entry: command · pipeline` / `· chain`.
 *  - One command line and one byte format (FST-B-32/33): commands and
 *    pipelines are production's `CommandLine` (webui-shared RanCard), the
 *    bytes after each `|` an inlay hint; every byte count is
 *    `formatBytes` (webui-shared lib/pipe-bytes.ts: `213 B`, `~1.2 KB`) with
 *    the exact count (`exactBytes`) in the tooltip (`FeedFact.title`).
 *  - FST-8 reachable: on a row that shows a model mark, `FeedDisclosure`'s
 *    accessible name adds the model's friendly name and its tooltip the
 *    mark's tooltip (`disclosureText(item, level)` for a style's own button).
 *  - Author palette re-planned (tokens.css): operators by hue and lightness
 *    in 230..355, the sub-agent desaturated; operators take index
 *    `fnv1a(id) % 4` first, so 4..7 only serve a fifth operator. Use
 *    `authorColor` / `authorTint`; do not override `--author-*`.
 */

import type { Component } from 'solid-js';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { ChatFeed } from './Chat';
import { CurrentFeed } from './Current';
import type { FeedItem } from './model';
import type { Expansion } from './useExpansion';

export type FeedStyleId = 'current' | 'chat';

export const FEED_STYLE_IDS: readonly FeedStyleId[] = ['current', 'chat'];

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
  /** Open the LLM view at a moment (the details panel's action; the page passes its own). */
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  /**
   * Round 4 (FST-B-12, chat): open the LLM view at the exchange that
   * produced an entry. Optional; the chat style stubs it with a toast.
   */
  onOpenExchange?: ((exchangeId: string) => void) | undefined;
  /**
   * Round 4 (FST-B-25, chat): the GUI style the `[GUI [E]]` control chose
   * (gui-style.ts). `verbosity` is its mapping (executive 0, compact 1,
   * detailed 2, full 3) for renderers that ignore it, but Executive's
   * `items` are built at Default (1) so a turn can expand in the Compact
   * form (FST-B-19). Undefined outside the In Page chat stories.
   */
  guiStyle?: 'executive' | 'compact' | 'detailed' | 'full' | undefined;
  /**
   * FST-B-34/36/37 (chat): how times and avatars sit without a reserved
   * column. `t1` hover chip + run header (default), `t2` Slack-style avatar
   * slot, `t3` time dividers + tooltips, `t4` inline. Undefined = `t1`.
   */
  timeVariant?: TimeVariant | undefined;
  /**
   * FST-B-52 (chat): the current GUI style's spacing, a personal per-style
   * setting (`ui.activity.styles.<style>.spacing`). Undefined = `comfortable`.
   */
  spacing?: FeedSpacing | undefined;
}

/** The chat feed's spacing knob (FST-B-52): line height, paragraph and row gaps. */
export const FEED_SPACINGS = ['tight', 'comfortable', 'relaxed'] as const;
export type FeedSpacing = (typeof FEED_SPACINGS)[number];

/** The chat style's time / avatar treatments (FST-B-36/37). */
export const TIME_VARIANTS = ['t1', 't2', 't3', 't4'] as const;
export type TimeVariant = (typeof TIME_VARIANTS)[number];

export const FEED_STYLES: Record<
  FeedStyleId,
  { label: string; render: Component<FeedRendererProps> }
> = {
  current: { label: 'Current (production)', render: CurrentFeed },
  chat: { label: 'Chat (B)', render: ChatFeed },
};
