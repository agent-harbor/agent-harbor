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
 * WBG-M6 (milestones/2026-11-30-WebUI-Brief-Gaps.milestones.org) brought
 * `humanAuthor` in line with these cases.
 *
 * Each test writes the rows it saw to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';
import {
  toFeedItems,
  walkItems,
  type FeedItem,
} from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

const SELF = { id: 'acct-viewer-01', name: 'Sam Rivera' };
const ALICE = { user_id: 'acct-alice-7f3a', user_name: 'Alice Moreau' };
const T0 = 1795183925000;

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-feed-authors-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

function userInput(seconds: number, content: string, who: Record<string, unknown> = {}) {
  return {
    type: 'user_input',
    content,
    input_type: 'text',
    ...who,
    timestamp: T0 + seconds * 1000,
  };
}

/** The human rows of the feed, in order, for the viewer {@link SELF}. */
function humanRows(events: unknown[], ownerId?: string): FeedItem[] {
  const rows: FeedItem[] = [];
  const items = toFeedItems(events, DEFAULT_VERBOSITY, {
    self: SELF,
    ...(ownerId ? { ownerId } : {}),
  });
  walkItems(items, item => {
    if (item.author.role === 'self' || item.author.role === 'operator') rows.push(item);
  });
  for (const row of rows) {
    const { role, name, initials } = row.author;
    appendFileSync(logPath, `${role} ${JSON.stringify(name)} ${initials}\n`);
  }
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
  });

  it('is Unknown with the initials ? when it carries no name', () => {
    const rows = humanRows([userInput(0, 'Use the staging database', ALICE), userInput(5, 'Go')]);
    expect(rows[1]!.author).toMatchObject({ role: 'operator', name: 'Unknown', initials: '?' });
  });

  it('is not the viewer in a session owned by another account', () => {
    // The owner has written nothing yet; they take part all the same.
    const rows = humanRows([userInput(0, 'Skip the slow suite')], 'acct-owner-c0de');
    expect(rows.map(row => row.author.role)).toEqual(['operator']);
  });

  it('is not the viewer after another operator resumed the session', () => {
    // A resume names its participant by account id (session_resumed.participant_id).
    const rows = humanRows([
      { type: 'session_resumed', participant_id: ALICE.user_id, timestamp: T0 },
      userInput(5, 'Skip the slow suite'),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['operator']);
  });

  it('is the viewer in a session the viewer owns, with no one else in it', () => {
    const rows = humanRows([userInput(0, 'Skip the slow suite')], SELF.id);
    expect(rows.map(row => row.author.role)).toEqual(['self']);
  });

  it('is named by its user name in a shared session', () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Ship it', { user_name: 'Bob Ortiz' }),
    ]);
    expect(rows[1]!.author).toMatchObject({ role: 'operator', name: 'Bob Ortiz' });
  });

  it("is not the viewer for carrying the viewer's display name", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Ship it', { user_name: SELF.name }),
    ]);
    expect(rows[1]!.author).toMatchObject({ role: 'operator', name: SELF.name });
  });
});

describe('the author of an attributed message (FST-1)', () => {
  it("is the viewer by the viewer's account id, whatever its name", () => {
    const rows = humanRows([
      userInput(0, 'Use the staging database', ALICE),
      userInput(5, 'Ship it', { user_id: SELF.id, user_name: 'sam' }),
    ]);
    expect(rows.map(row => row.author.role)).toEqual(['operator', 'self']);
    expect(rows[1]!.author.name).toBe('You');
  });

  it("is another operator when only its display name is the viewer's", () => {
    const rows = humanRows([
      userInput(0, 'Ship it', { user_id: 'acct-namesake-99', user_name: SELF.name }),
    ]);
    expect(rows[0]!.author).toMatchObject({ role: 'operator', name: SELF.name });
  });
});
