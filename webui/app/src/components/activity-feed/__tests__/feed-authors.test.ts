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
function humanRows(
  events: unknown[],
  owner?: string,
  viewer: { self?: typeof SELF; guest?: boolean } = { self: SELF },
): FeedItem[] {
  const rows: FeedItem[] = [];
  const opts = { ...viewer, ...(owner ? { owner } : {}) };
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
    // Control: the same unattributed input in a session with no other participant.
    const alone = humanRows([
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      userInput(10, 'Skip the slow suite'),
    ]);
    expect(alone.map(row => row.author.role)).toEqual(['self', 'self']);
  });

  it('is not the viewer once a collaborator joins the roster, before they write', () => {
    const joined = {
      type: 'participant',
      participant_id: 'p-alice',
      kind: 'collaborator',
      display_name: ALICE.user_name,
      ah_user_id: ALICE.user_id,
      trust: 'trusted',
      timestamp: T0,
    };
    const rows = humanRows([joined, userInput(5, 'Skip the slow suite')]);
    expect(rows.map(row => row.author.role)).toEqual(['operator']);
    // A roster entry that is not a person (a peer agent) adds no human.
    const peer = { ...joined, kind: 'peer_agent', ah_user_id: undefined };
    expect(humanRows([peer, userInput(5, 'Skip')])[0]!.author.role).toBe('self');
  });

  it('is the owner, not the viewer, on a shared link', () => {
    const owner = { type: 'participant', participant_id: 'p-owner', kind: 'owner', timestamp: T0 };
    const typed = userInput(5, 'Run the tests', { user_name: 'user' });
    // The viewer unknown: the owner may be the viewer.
    expect(humanRows([owner, typed], undefined, {})[0]!.author.role).toBe('self');
    // A guest: the owner is another human, named by the input.
    const rows = humanRows([owner, typed], undefined, { guest: true });
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([['operator', 'user']]);
  });

  it('keeps Unknown apart from a person named unknown', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Unattributed'),
      userInput(10, 'Named', { user_name: 'unknown' }),
    ]);
    expect(rows.map(row => row.author.name)).toEqual([ALICE.user_name, 'Unknown', 'unknown']);
    expect(rows[1]!.author.id).not.toBe(rows[2]!.author.id);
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
