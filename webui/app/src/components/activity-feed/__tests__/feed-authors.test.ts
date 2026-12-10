/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A feed row's human author (activity-feed-gui.md FST-1): a `user_input` is
 * the viewer's (`self`) by the viewer's account id; one with no account id is
 * the viewer's only while the session has no other human participant, and
 * otherwise an `operator` row, named "Unknown" when it carries no name. A
 * missing name is never proof that the viewer wrote it (FEED-5).
 */

import { describe, expect, it } from 'vitest';

import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';
import {
  toFeedItems,
  walkItems,
  type FeedItem,
  type FeedOptions,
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
function humanRows(events: unknown[], opts: FeedOptions = { self: SELF }): FeedItem[] {
  const rows: FeedItem[] = [];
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

  it('is an operator under its name in a shared session, even the viewer’s name', () => {
    // A display name alone never makes a row the viewer's: not one equal to
    // the viewer's name either.
    const rows = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id }),
      userInput(5, 'Use the staging database', ALICE),
      userInput(10, 'Skip the slow suite', { user_name: 'Jordan Lee' }),
      userInput(15, 'And the linter', { user_name: SELF.name }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['self', 'You'],
      ['operator', 'Alice Moreau'],
      ['operator', 'Jordan Lee'],
      ['operator', SELF.name],
    ]);
  });

  it('is not the viewer after another operator resumed the session', () => {
    // A participant named by a resume is a human of the session as much as
    // an account id on a user input.
    const rows = humanRows([
      userInput(0, 'Run the tests'),
      { type: 'session_resumed', participant_id: ALICE.user_id, timestamp: T0 + 5000 },
      userInput(10, 'Skip the slow suite'),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Unknown'],
      ['operator', 'Unknown'],
    ]);
  });

  it('is the viewer when only a sub-agent prompt carries another account id', () => {
    // A sub-agent's prompt is the agent's words to its sub-agent, not a
    // human participant's.
    const rows = humanRows([
      userInput(0, 'Run the tests'),
      userInput(5, 'Search the logs', { ...ALICE, parent_tool_use_id: 'toolu_sub_01' }),
    ]);
    const viewers = rows.find(row => row.text === 'Run the tests');
    expect(viewers?.author.role).toBe('self');
  });

  it('counts the owner only against a known viewer, and trims the viewer’s id', () => {
    // Without the viewer's id the feed cannot tell the owner from the viewer.
    expect(
      humanRows([userInput(0, 'Run the tests')], { owner: SELF.id }).map(row => row.author.role),
    ).toEqual(['self']);
    // The owner another account: an unattributed input is not the viewer's.
    expect(
      humanRows([userInput(0, 'Run the tests')], { self: SELF, owner: ALICE.user_id }).map(
        row => row.author.name,
      ),
    ).toEqual(['Unknown']);
    // The viewer's id with stray spaces still names the viewer's own rows.
    expect(
      humanRows([userInput(0, 'Run the tests', { user_id: SELF.id })], {
        self: { ...SELF, id: ` ${SELF.id} ` },
      }).map(row => row.author.role),
    ).toEqual(['self']);
  });
});
