/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An entry's time (FST-21/22): `HH:MM:SS`, 11 px tabular, `--af-d-time-fg`.
 * The newest entry's is always visible; every other entry's is in the DOM
 * at all times (a fixed slot, no layout shift) at `opacity: 0`, shown while
 * its row (`[data-feed-row]`) is hovered or has focus inside it
 * (feed-detail.css). Rows must be focusable or hold a focusable element
 * (the disclosure button) for the keyboard reveal. Its tooltip is the full
 * local date and time (and the duration).
 */

import { Show } from 'solid-js';

import type { FeedItem } from '../../lib/activity-feed/feed-items.js';

export interface FeedTimeProps {
  item: Pick<FeedItem, 'timeLabel' | 'timeTitle' | 'startMs'>;
  /** The newest entry (`newestItemId(items) === item.id`): always visible. */
  newest?: boolean;
  /**
   * Show `HH:MM` (the TUI Control Box's format, FST-B-28) instead of
   * `HH:MM:SS`; the seconds stay in the tooltip. Opt-in (feed).
   */
  short?: boolean;
  class?: string;
}

export function FeedTime(props: FeedTimeProps) {
  return (
    <Show when={props.item.timeLabel}>
      <time
        data-testid="af-d-time"
        class={`af-d-time${props.class ? ` ${props.class}` : ''}`}
        data-newest={props.newest ? '' : undefined}
        dateTime={new Date(props.item.startMs).toISOString()}
        title={props.item.timeTitle}
      >
        {props.short
          ? props.item.timeLabel.replace(/^(\d+:\d\d):\d\d$/, '$1')
          : props.item.timeLabel}
      </time>
    </Show>
  );
}
