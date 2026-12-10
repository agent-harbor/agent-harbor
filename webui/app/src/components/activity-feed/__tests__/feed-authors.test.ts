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
 * The session's participants are its owner and its user inputs' account ids;
 * the owner alone makes a session shared before they write in it.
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
function humanRows(events: unknown[], owner?: string): FeedItem[] {
  const rows: FeedItem[] = [];
  const opts = { self: SELF, ...(owner ? { owner } : {}) };
  walkItems(toFeedItems(events, DEFAULT_VERBOSITY, opts), item => {
    if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
  });
  return rows;
}

describe('the author of an unattributed message (FST-1)', () => {
  it('is the viewer while the session has no other human participant', () => {
    const rows = humanRows([userInput(0, 'Run the tests'), userInput(5, 'And the linter')]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'self']);
  });

  it('is not the viewer in a session another operator has joined', () => {
    const rows = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      userInput(5, 'Use the staging database', ALICE),
      userInput(10, 'Skip the slow suite'),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'operator', 'operator']);
    expect(rows[2]!.author.name).toBe('Unknown');
    expect(rows[2]!.author.initials).toBe('?');
  });

  it('is not the viewer in a session another account owns', () => {
    const rows = humanRows([userInput(0, 'Run the tests')], ALICE.user_id);
    expect(rows.map(row => row.author.role)).toEqual(['operator']);
    expect(rows[0]!.author.name).toBe('Unknown');
    // Control: the viewer's own session.
    expect(humanRows([userInput(0, 'Run the tests')], SELF.id)[0]!.author.role).toBe('self');
  });

  it('is named by its user name, which never makes it the viewer, in a shared session', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'As Sam', { user_name: SELF.name }),
      userInput(10, 'As you', { user_name: 'you' }),
      userInput(15, 'As the native session', { user_name: 'native-session' }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual([
      'operator',
      'operator',
      'operator',
      'operator',
    ]);
    expect(rows.slice(1).map(row => row.author.name)).toEqual([SELF.name, 'you', 'native-session']);
  });
});

describe('the author of an attributed message (FST-1)', () => {
  it('is the viewer by account id only', () => {
    const rows = humanRows([
      userInput(0, 'Mine', { user_id: SELF.id }),
      userInput(5, 'Same name, other account', { user_id: 'acct-other-2', user_name: SELF.name }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'operator']);
  });
});
