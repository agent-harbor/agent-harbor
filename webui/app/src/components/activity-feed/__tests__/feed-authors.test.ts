/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A feed row's human author (activity-feed-gui.md FST-1): a `user_input` is
 * the viewer's (`self`) by the viewer's account id; one with no account id is
 * the viewer's only while the session has no other human participant, and
 * otherwise an `operator` row, named "Unknown" when it carries no name. A
 * missing name is never proof that the viewer wrote it (FEED-5), and a
 * display name alone never makes a row the viewer's.
 */

import { describe, expect, it } from 'vitest';

import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';
import {
  authorIdentity,
  shownAuthorId,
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
  const options = { self: SELF, ...(owner !== undefined ? { owner } : {}) };
  walkItems(toFeedItems(events, DEFAULT_VERBOSITY, options), item => {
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

  it("is not the viewer when the session's owner is another account", () => {
    // The owner is a participant before any input of theirs.
    expect(humanRows([userInput(0, 'Skip the slow suite')], ALICE.user_id)[0]!.author.role).toBe(
      'operator',
    );
    // Control: the viewer owns the session.
    expect(humanRows([userInput(0, 'Skip the slow suite')], SELF.id)[0]!.author.role).toBe('self');
  });

  it('is named by its user name in a shared session; a placeholder name names nobody', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Rebase first', { user_name: 'Jordan Lee' }),
      userInput(10, 'Skip the slow suite', { user_name: 'native-session' }),
      userInput(15, 'And the linter', { user_name: 'you' }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Alice Moreau'],
      ['operator', 'Jordan Lee'],
      ['operator', 'Unknown'],
      ['operator', 'Unknown'],
    ]);
    // The unknown authors share one colour, apart from the named operators'.
    expect(rows[2]!.author.operatorIndex).toBe(rows[3]!.author.operatorIndex);
    expect(rows[2]!.author.operatorIndex).not.toBe(rows[0]!.author.operatorIndex);
  });
});

describe('the edges of authorship (FST-1)', () => {
  const rolesAndNames = (events: unknown[], options: Parameters<typeof toFeedItems>[2]) => {
    const rows: FeedItem[] = [];
    walkItems(toFeedItems(events, DEFAULT_VERBOSITY, options), item => {
      if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
    });
    return rows.map(row => [row.author.role, row.author.name]);
  };

  it('with no viewer id, every account is another participant', () => {
    const events = [
      userInput(0, 'Run the tests', { user_id: SELF.id, user_name: SELF.name }),
      userInput(5, 'Skip the slow suite'),
    ];
    expect(rolesAndNames(events, {})).toEqual([
      ['operator', 'Sam Rivera'],
      ['operator', 'Unknown'],
    ]);
    expect(rolesAndNames(events, { self: { name: SELF.name } })).toEqual([
      ['operator', 'Sam Rivera'],
      ['operator', 'Unknown'],
    ]);
    // Control: no account id anywhere, no owner: the viewer's.
    expect(rolesAndNames([userInput(0, 'Skip the slow suite')], {})).toEqual([['self', 'You']]);
  });

  it('reads account ids and the owner with their surrounding spaces trimmed', () => {
    const events = [
      userInput(0, 'Run the tests', { user_id: ` ${SELF.id} ` }),
      userInput(5, 'Skip the slow suite'),
    ];
    expect(rolesAndNames(events, { self: { id: `${SELF.id} ` } })).toEqual([
      ['self', 'You'],
      ['self', 'You'],
    ]);
    expect(
      rolesAndNames([userInput(0, 'Skip the slow suite')], { self: SELF, owner: '  ' }),
    ).toEqual([['self', 'You']]);
    expect(
      rolesAndNames([userInput(0, 'Skip the slow suite')], {
        self: SELF,
        owner: ` ${ALICE.user_id} `,
      }),
    ).toEqual([['operator', 'Unknown']]);
  });

  it('reads placeholder names in any case; an account id with one is named by its id', () => {
    const rows = rolesAndNames(
      [
        userInput(0, 'Use the staging database', ALICE),
        userInput(5, 'One', { user_name: 'Native-Session' }),
        userInput(10, 'Two', { user_name: 'You' }),
        userInput(15, 'Three', { user_name: 'user' }),
        userInput(20, 'Four', { user_id: 'acct-jordan-9', user_name: 'native-session' }),
      ],
      { self: SELF },
    );
    expect(rows).toEqual([
      ['operator', 'Alice Moreau'],
      ['operator', 'Unknown'],
      ['operator', 'Unknown'],
      ['operator', 'Unknown'],
      ['operator', 'acct-jordan-9'],
    ]);
  });

  it('gives an Unknown author no id to show', () => {
    const rows: FeedItem[] = [];
    walkItems(
      toFeedItems(
        [userInput(0, 'Use the staging database', ALICE), userInput(5, 'Skip the slow suite')],
        DEFAULT_VERBOSITY,
        { self: SELF },
      ),
      item => {
        if (item.author.name === 'Unknown') rows.push(item);
      },
    );
    expect(rows).toHaveLength(1);
    expect(rows[0]!.author.id).toBeUndefined();
    expect(rows[0]!.author.operatorIndex).toBeTypeOf('number');
    // What the inspector shows: the name and the role, no key.
    expect(rows[0]!.facts.find(fact => fact.label === 'Author')?.value).toBe('Unknown (operator)');
  });

  it("keeps a name apart from the Unknown key and from another operator's account id", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite'),
      userInput(10, 'And the lint', { user_name: ':unknown' }),
      userInput(15, 'And the docs', { user_name: ALICE.user_id }),
    ]);
    const [alice, unknown, colon, aliasOfAlice] = rows.map(row => row.author);
    const identities = [alice!, unknown!, colon!, aliasOfAlice!].map(authorIdentity);
    expect(new Set(identities).size).toBe(4);
    expect(new Set([alice, unknown, colon, aliasOfAlice].map(a => a!.operatorIndex)).size).toBe(4);
  });

  it('shows an operator known only by account id by that id once', () => {
    const [bob] = humanRows([userInput(0, 'Ship it', { user_id: 'acct-bob-42' })]);
    expect(bob!.author).toMatchObject({ role: 'operator', name: 'acct-bob-42', id: 'acct-bob-42' });
    expect(shownAuthorId(bob!.author)).toBeUndefined();
    expect(bob!.facts.find(fact => fact.label === 'Author')?.value).toBe('acct-bob-42 (operator)');
  });

  it('keeps the Unknown author apart from an operator named "Unknown"', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite'),
      userInput(10, 'And the lint', { user_name: 'Unknown' }),
    ]);
    const [, unknown, named] = rows.map(row => row.author);
    expect([unknown!.name, named!.name]).toEqual(['Unknown', 'Unknown']);
    // Two people: two identities and two colours, so their rows never merge.
    expect(authorIdentity(unknown!)).not.toBe(authorIdentity(named!));
    expect(unknown!.operatorIndex).not.toBe(named!.operatorIndex);
  });

  it('shows a named operator with no account id by the name once', () => {
    const [, jordan] = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Skip the slow suite', { user_name: 'Jordan Lee' }),
    ]);
    expect(jordan!.author).toMatchObject({ role: 'operator', name: 'Jordan Lee', initials: 'JL' });
    expect(jordan!.author.id).toBeUndefined();
    expect(shownAuthorId(jordan!.author)).toBeUndefined();
    expect(jordan!.facts.find(fact => fact.label === 'Author')?.value).toBe(
      'Jordan Lee (operator)',
    );
    // Control: an account id is shown beside the name.
    const [alice] = humanRows([userInput(0, 'Use the staging database', ALICE)]);
    expect(alice!.facts.find(fact => fact.label === 'Author')?.value).toBe(
      `Alice Moreau · ${ALICE.user_id} (operator)`,
    );
  });

  it("reads a resume's participant id with its surrounding spaces trimmed", () => {
    const answerer = (participant: string) => {
      const found: FeedItem[] = [];
      walkItems(
        toFeedItems(
          [
            {
              type: 'agent_question',
              request: 'q1',
              kind: 'single_choice',
              prompt: 'Which database?',
              options: [{ id: 'a', label: 'Staging' }],
              timestamp: T0,
            },
            { type: 'session_resumed', participant_id: participant, timestamp: T0 + 1000 },
          ],
          DEFAULT_VERBOSITY,
          { self: SELF },
        ),
        item => {
          if (item.question) found.push(item);
        },
      );
      expect(found).toHaveLength(1);
      return found[0]!.question!.answeredBy;
    };
    expect(answerer(` ${SELF.id} `)?.role).toBe('self');
    // Control: another account's resume is an operator's answer.
    expect(answerer(` ${ALICE.user_id} `)).toMatchObject({ role: 'operator', id: ALICE.user_id });
  });
});

describe('a display name (FST-1)', () => {
  it("never makes a row the viewer's, even when it is the viewer's name", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Run the tests', { user_name: SELF.name }),
      userInput(10, 'And the linter', { user_id: 'acct-other-22', user_name: SELF.name }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['operator', 'operator', 'operator']);
  });

  it("the viewer's account id makes a row the viewer's whatever its name", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Run the tests', { user_id: SELF.id, user_name: 'native-session' }),
    ]);
    expect(rows.map(row => [row.author.role, row.author.name])).toEqual([
      ['operator', 'Alice Moreau'],
      ['self', 'You'],
    ]);
  });
});
