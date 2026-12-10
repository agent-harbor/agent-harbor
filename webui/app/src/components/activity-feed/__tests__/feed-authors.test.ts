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
 * The session's human participants are its owner (`owner`) and the account
 * ids of its user inputs.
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
  });

  it('is the viewer in a session the viewer owns and no one else joined', () => {
    const rows = humanRows([userInput(0, 'Run the tests')], SELF.id);
    expect(rows.map(row => row.author.role)).toEqual(['self']);
  });

  it('keeps its user name as an operator in a shared session', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite', { user_name: 'native-session' }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', ALICE.user_name],
      ['operator', 'native-session'],
    ]);
  });
});

describe('the participants of a session (FST-1)', () => {
  it('count the account that resumed it', () => {
    const rows = humanRows([
      { type: 'session_resumed', participant_id: ALICE.user_id, timestamp: T0 },
      userInput(5, 'Skip the slow suite'),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['operator']);
  });

  it('with no viewer account, any account id is another participant', () => {
    const rows: FeedItem[] = [];
    const events = [userInput(0, 'Use the staging database', ALICE), userInput(5, 'Go on')];
    walkItems(toFeedItems(events, DEFAULT_VERBOSITY), item => {
      if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
    });
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', ALICE.user_name],
      ['operator', 'Unknown'],
    ]);
  });

  it("match the viewer's account id however its spaces fall", () => {
    const rows: FeedItem[] = [];
    const events = [
      userInput(0, 'Run the tests', { user_id: ` ${SELF.id} ` }),
      userInput(5, 'Go on'),
    ];
    walkItems(toFeedItems(events, DEFAULT_VERBOSITY, { self: { id: `${SELF.id} ` } }), item => {
      if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
    });
    expect(rows.map(row => row.author.role)).toEqual(['self', 'self']);
  });
});

describe('a sub-agent input (FST-1)', () => {
  it('is the sub-agent, not a human, in a shared session', () => {
    const events = [
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Continue from the last file you read', {
        user_name: 'native-session',
        parent_tool_use_id: 'call-explore-1',
      }),
    ];
    const roles: string[] = [];
    walkItems(toFeedItems(events, DEFAULT_VERBOSITY, { self: SELF }), item => {
      if (item.kind === 'user' || item.author.role === 'subagent') roles.push(item.author.role);
    });
    expect(roles).not.toContain('self');
    expect(roles.filter(role => role === 'operator')).toHaveLength(1);
    expect(roles).toContain('subagent');
  });
});

describe('a display name (FST-1)', () => {
  it("never makes another account's message the viewer's", () => {
    const rows = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      userInput(5, 'Same name, other account', {
        user_id: 'acct-other-9c1d',
        user_name: SELF.name,
      }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['self', 'operator']);
  });
});
