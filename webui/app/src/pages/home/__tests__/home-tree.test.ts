/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WHOME-AREQ2 (specs/WebUI-PRD.md § Home): the left sidebar's tree is
 * conversations first (active newest first, settled below, hidden not at all),
 * then initiatives with one progress indicator per campaign, expandable to the
 * campaign's sessions and their sub-sessions; sessions in no initiative are
 * "Other sessions", finished ones "History". The tree is computed from records
 * alone (FM-AREQ11), so it is a pure function and tested as one.
 */

import { describe, expect, it } from 'vitest';

import { buildHomeTree, sessionToTreeSession } from '../home-tree';
import type { Initiative, ManagerConversation, TreeSession } from '../types';

const conv = (over: Partial<ManagerConversation>): ManagerConversation => ({
  id: 'c',
  title: 'c',
  origin: 'operator',
  state: 'active',
  created_at: '2026-11-18T00:00:00Z',
  last_activity_at: '2026-11-18T00:00:00Z',
  unread: false,
  waiting_areqs: 0,
  waiting_feedback: 0,
  ...over,
});

const sess = (over: Partial<TreeSession>): TreeSession => ({
  id: 's',
  title: 's',
  status: 'running',
  inbox: 0,
  ...over,
});

const INITIATIVE: Initiative = {
  id: 'i1',
  title: 'Manager UX',
  state: 'active',
  campaigns: [
    {
      id: 'k1',
      title: 'FM plan',
      plan_path: 'milestones/fm.milestones.org',
      state: 'running',
      milestones_completed: 3,
      milestones_total: 8,
      session_ids: ['s1'],
    },
    {
      id: 'k2',
      title: 'Inbox plan',
      plan_path: 'milestones/inbox.milestones.org',
      state: 'completed',
      milestones_completed: 5,
      milestones_total: 5,
      session_ids: [],
    },
  ],
};

describe('buildHomeTree', () => {
  it('lists active conversations newest first, then settled ones, and never hidden ones', () => {
    const tree = buildHomeTree({
      conversations: [
        conv({ id: 'old', last_activity_at: '2026-11-17T00:00:00Z' }),
        conv({ id: 'settled', state: 'settled' }),
        conv({ id: 'new', last_activity_at: '2026-11-18T10:00:00Z', unread: true }),
        conv({ id: 'gone', state: 'hidden' }),
      ],
      initiatives: [],
      sessions: [],
    });
    expect(tree.conversations.active.map(c => c.id)).toEqual(['new', 'old']);
    expect(tree.conversations.active[0]!.unread).toBe(true);
    expect(tree.conversations.settled.map(c => c.id)).toEqual(['settled']);
  });

  it('badges a conversation by what waits on the operator in it', () => {
    const tree = buildHomeTree({
      conversations: [conv({ id: 'a', waiting_areqs: 2, waiting_feedback: 1 })],
      initiatives: [],
      sessions: [],
    });
    expect(tree.conversations.active[0]!.badge).toBe(3);
  });

  it('gives each initiative one progress indicator per campaign', () => {
    const tree = buildHomeTree({ conversations: [], initiatives: [INITIATIVE], sessions: [] });
    expect(tree.initiatives).toHaveLength(1);
    expect(
      tree.initiatives[0]!.campaigns.map(c => [c.title, c.completed, c.total, c.state]),
    ).toEqual([
      ['FM plan', 3, 8, 'running'],
      ['Inbox plan', 5, 5, 'completed'],
    ]);
  });

  it('puts a campaign session under its campaign with its sub-sessions under it', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [INITIATIVE],
      sessions: [
        sess({ id: 's1', title: 'driver' }),
        sess({ id: 's2', title: 'impl', parent_id: 's1' }),
        sess({ id: 's3', title: 'observed', parent_id: 's2', kind: 'observed' }),
        sess({ id: 'loose', title: 'loose' }),
      ],
    });
    const campaign = tree.initiatives[0]!.campaigns[0]!;
    expect(campaign.sessions.map(s => s.id)).toEqual(['s1']);
    expect(campaign.sessions[0]!.children.map(s => s.id)).toEqual(['s2']);
    expect(campaign.sessions[0]!.children[0]!.children.map(s => [s.id, s.kind])).toEqual([
      ['s3', 'observed'],
    ]);
    expect(tree.otherSessions.map(s => s.id)).toEqual(['loose']);
  });

  it('moves finished sessions in no initiative to History', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'live' }), sess({ id: 'done', status: 'completed' })],
    });
    expect(tree.otherSessions.map(s => s.id)).toEqual(['live']);
    expect(tree.history.map(s => s.id)).toEqual(['done']);
  });

  it('keeps a sub-session whose parent is not listed at the top level', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'orphan', parent_id: 'not-listed' })],
    });
    expect(tree.otherSessions.map(s => s.id)).toEqual(['orphan']);
  });
});

describe('sessionToTreeSession', () => {
  it('titles a session with no prompt by its agent, host and short id', () => {
    const node = sessionToTreeSession({
      id: 'a8b1dc94-bdcd-48a7',
      status: 'running',
      prompt: '',
      agent: { type: 'claude', version: 'latest' },
      workspace: { host: 'macbook-2012', snapshotProvider: '', mountPath: '' },
    } as never);
    expect(node.title).toBe('claude on macbook-2012 · a8b1dc94');
  });

  it('titles a session by the first line of its prompt and badges a waiting one', () => {
    const node = sessionToTreeSession({
      id: 'x',
      status: 'running',
      prompt: 'Fix the tree\nand more',
      agent: { type: 'claude', version: 'opus' },
      parentSessionIds: ['p'],
      awaiting_input: true,
    } as never);
    expect(node).toEqual({
      id: 'x',
      title: 'Fix the tree',
      status: 'running',
      inbox: 1,
      agent: 'claude',
      parent_id: 'p',
      kind: 'session',
    });
  });
});
