/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A feed row's human author (activity-feed-gui.md FST-1): a `user_input` is
 * the viewer's (`self`) by the viewer's account id; one with no account id is
 * the viewer's only while the session has no other human participant (its
 * owner and the authors of its inputs), and otherwise an `operator` row,
 * named "Unknown" when it carries no name. A missing name, a recorder's
 * placeholder name or the viewer's display name is never proof that the
 * viewer wrote it (FEED-5).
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
  const opts = { self: SELF, ...(owner === undefined ? {} : { owner }) };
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

  it('names an unattributed operator by its user name when it has one', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite', { user_name: 'Dana Kim' }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Alice Moreau'],
      ['operator', 'Dana Kim'],
    ]);
  });

  it("reads a recorder's placeholder name as no name in a shared session", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite', { user_name: 'native-session' }),
      userInput(10, 'And the linter', { user_name: 'You' }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Alice Moreau'],
      ['operator', 'Unknown'],
      ['operator', 'Unknown'],
    ]);
  });

  it("never makes a row the viewer's by the viewer's display name alone", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite', { user_id: 'acct-other-99', user_name: SELF.name }),
      userInput(10, 'Run the tests', { user_name: SELF.name }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['operator', 'operator', 'operator']);
    expect(rows[2]!.author.name).toBe(SELF.name);
  });

  it('counts a person who resumed the session as a participant', () => {
    const rows = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      {
        type: 'session_resumed',
        deliverer: 'human',
        participant_id: ALICE.user_id,
        timestamp: T0 + 5000,
      },
      userInput(6, 'Use the staging database'),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['self', 'You'],
      ['operator', 'Unknown'],
    ]);
  });

  it("gives a sub-agent's own input the sub-agent, never an operator, in a shared session", () => {
    const SUB = 'call-sub-explore';
    const events = [
      userInput(0, 'Use the staging database', ALICE),
      {
        type: 'tool_use',
        tool_name: 'Task',
        tool_args: {
          description: 'Find call sites',
          prompt: 'Find the call sites',
          subagent_type: 'Explore',
        },
        tool_execution_id: SUB,
        status: 'started',
        timestamp: T0 + 1000,
      },
      userInput(400, 'A follow-up the sub-agent was handed', {
        user_name: 'native-session',
        parent_tool_use_id: SUB,
      }),
    ];
    const authors: string[] = [];
    walkItems(toFeedItems(events, DEFAULT_VERBOSITY, { self: SELF }), item => {
      if (item.author.role === 'operator' || item.author.role === 'self')
        authors.push(`${item.author.role}:${item.author.name}`);
    });
    expect(authors).toEqual(['operator:Alice Moreau']);
  });

  it("counts the session's owner as a participant", () => {
    // Another person owns the session: an unattributed input is not the viewer's.
    const shared = humanRows([userInput(0, 'Run the tests')], ALICE.user_id);
    expect(shared.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Unknown'],
    ]);
    // The viewer owns it and no one else has written: it is.
    const own = humanRows([userInput(0, 'Run the tests')], SELF.id);
    expect(own.map(row => row.author.role)).toEqual(['self']);
  });
});
