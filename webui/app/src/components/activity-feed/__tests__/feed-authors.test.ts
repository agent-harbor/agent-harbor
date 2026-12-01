/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A feed row's human author (activity-feed-gui.md FST-1): a `user_input` is
 * the viewer's (`self`) by the viewer's account id; one with no account id is
 * the viewer's only while the session has no other human participant, and
 * otherwise an `operator` row, named "Unknown" when it carries no name. A
 * missing name is never proof that the viewer wrote it (FEED-5).
 *
 * The shared-session case is `it.fails`: today's `humanAuthor` reads an empty
 * `user_name` as the viewer's (WBG-M6 in
 * milestones/2026-11-30-WebUI-Brief-Gaps.milestones.org). The fix flips it to
 * `it`.
 */

import { describe, expect, it } from 'vitest';

import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';
import {
  toFeedItems,
  walkItems,
  type FeedItem,
} from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

const SELF = { id: 'acct-viewer-01', name: 'Sam Rivera' };
const ALICE = { user_id: 'acct-alice-7f3a', user_name: 'Alice Moreau' };
const T0 = 1795183925000;

function userInput(seconds: number, content: string, who: Record<string, unknown> = {}) {
  return {
    type: 'user_input',
    content,
    input_type: 'text',
    ...who,
    timestamp: T0 + seconds * 1000,
  };
}

/** The human rows of the feed, in order. */
function humanRows(events: unknown[]): FeedItem[] {
  const rows: FeedItem[] = [];
  walkItems(toFeedItems(events, DEFAULT_VERBOSITY, { self: SELF }), item => {
    if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
  });
  return rows;
}

describe('the author of an unattributed message (FST-1)', () => {
  it('is the viewer while the session has no other human participant', () => {
    const rows = humanRows([userInput(0, 'Run the tests'), userInput(5, 'And the linter')]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'self']);
  });

  it.fails('is not the viewer in a session another operator has joined', () => {
    const rows = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      userInput(5, 'Use the staging database', ALICE),
      userInput(10, 'Skip the slow suite'),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'operator', 'operator']);
    expect(rows[2]!.author.name).toBe('Unknown');
  });
});
