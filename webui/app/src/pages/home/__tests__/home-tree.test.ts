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

import {
  buildHomeTree,
  campaignAsMilestoneProgress,
  sessionToTreeSession,
  taskListStatus,
} from '../home-tree';
import type { ConversationSummary, Initiative, TreeSession } from '../types';

const conv = (over: Partial<ConversationSummary>): ConversationSummary => ({
  id: 'c',
  title: 'c',
  origin: 'operator',
  originReason: null,
  splitFrom: null,
  state: 'active',
  createdAt: '2026-11-18T00:00:00Z',
  lastActivityAt: '2026-11-18T00:00:00Z',
  settledAt: null,
  settleNote: null,
  hidesAt: null,
  unread: false,
  turnCount: 0,
  lastTurn: null,
  waiting: { proposedAreqs: 0 },
  summary: null,
  ...over,
});

const sess = (over: Partial<TreeSession>): TreeSession => ({
  id: 's',
  title: 's',
  status: 'running',
  inbox: 0,
  ...over,
});

const campaign = (over: Partial<Initiative['campaigns'][number]>) => ({
  id: 'k',
  title: 'k',
  repo: 'agent-harbor',
  planPath: 'milestones/k.milestones.org',
  branch: 'agents',
  state: 'running',
  milestonesCompleted: 0,
  milestonesTotal: 1,
  currentMilestone: null,
  manager: null,
  sessionIds: [],
  ...over,
});

const INITIATIVE: Initiative = {
  id: 'i1',
  title: 'Manager UX',
  state: 'running',
  undeliveredAreqs: 3,
  campaigns: [
    campaign({
      id: 'k1',
      title: 'FM plan',
      milestonesCompleted: 3,
      milestonesTotal: 8,
      sessionIds: ['s1'],
    }),
    campaign({
      id: 'k2',
      title: 'Inbox plan',
      state: 'completed',
      milestonesCompleted: 5,
      milestonesTotal: 5,
    }),
  ],
};

describe('buildHomeTree', () => {
  it('lists active conversations newest first, then settled ones, and never hidden ones', () => {
    const tree = buildHomeTree({
      conversations: [
        conv({ id: 'old', lastActivityAt: '2026-11-17T00:00:00Z' }),
        conv({ id: 'settled', state: 'settled' }),
        conv({ id: 'new', lastActivityAt: '2026-11-18T10:00:00Z', unread: true }),
        conv({ id: 'gone', state: 'hidden' }),
      ],
      initiatives: [],
      sessions: [],
    });
    expect(tree.conversations.active.map(c => c.id)).toEqual(['new', 'old']);
    expect(tree.conversations.active[0]!.unread).toBe(true);
    expect(tree.conversations.settled.map(c => c.id)).toEqual(['settled']);
  });

  it('orders settled conversations newest-settled first', () => {
    const tree = buildHomeTree({
      conversations: [
        conv({
          id: 'early',
          state: 'settled',
          settledAt: '2026-11-17T00:00:00Z',
          lastActivityAt: '2026-11-17T00:00:00Z',
        }),
        conv({
          id: 'late',
          state: 'settled',
          settledAt: '2026-11-18T00:00:00Z',
          lastActivityAt: '2026-11-01T00:00:00Z',
        }),
      ],
      initiatives: [],
      sessions: [],
    });
    expect(tree.conversations.settled.map(c => c.id)).toEqual(['late', 'early']);
  });

  it('badges a conversation by what waits on the operator in it', () => {
    const tree = buildHomeTree({
      conversations: [conv({ id: 'a', waiting: { proposedAreqs: 2, feedbackRequests: 1 } })],
      initiatives: [],
      sessions: [],
    });
    expect(tree.conversations.active[0]!.badge).toBe(3);
  });

  it('leaves completed initiatives out and carries the undelivered AREQ count', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [INITIATIVE, { ...INITIATIVE, id: 'done', state: 'completed' }],
      sessions: [],
    });
    expect(tree.initiatives.map(i => [i.id, i.undeliveredAreqs])).toEqual([['i1', 3]]);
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
        sess({ id: 's2', title: 'impl', parentId: 's1' }),
        sess({ id: 's3', title: 'observed', parentId: 's2', kind: 'observed' }),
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

  it('shows a session named by two campaigns once, under the first', () => {
    const second: Initiative = {
      ...INITIATIVE,
      id: 'i2',
      campaigns: [campaign({ id: 'k9', sessionIds: ['s1'] })],
    };
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [INITIATIVE, second],
      sessions: [sess({ id: 's1' })],
    });
    expect(tree.initiatives[0]!.campaigns[0]!.sessions.map(s => s.id)).toEqual(['s1']);
    expect(tree.initiatives[1]!.campaigns[0]!.sessions).toEqual([]);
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

  it('keeps sessions whose parents form a cycle at the top level', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'a', parentId: 'b' }), sess({ id: 'b', parentId: 'a' })],
    });
    expect(tree.otherSessions.map(s => s.id).sort()).toEqual(['a', 'b']);
  });

  it('keeps a sub-session whose parent is not listed at the top level', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'orphan', parentId: 'not-listed' })],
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
      parentId: 'p',
      kind: 'session',
    });
  });
});

describe('reusing the task page components', () => {
  it("states a campaign's progress as one milestones file", () => {
    const progress = campaignAsMilestoneProgress({
      id: 'k',
      title: 'FM plan',
      planPath: 'milestones/fm.milestones.org',
      state: 'running',
      completed: 3,
      total: 8,
      currentMilestone: 'FM4',
      sessions: [],
    });
    expect(progress.files).toHaveLength(1);
    expect(progress.files[0]).toMatchObject({
      path: 'milestones/fm.milestones.org',
      title: 'FM plan',
      status: 'running',
      summary: { completedMilestones: 3, totalMilestones: 8, progressPercent: 38 },
    });
  });

  it("maps every session status onto the task list's", () => {
    const expected: Record<string, string> = {
      queued: 'queued',
      provisioning: 'provisioning',
      running: 'running',
      pausing: 'paused',
      paused: 'paused',
      resuming: 'running',
      stopping: 'stopping',
      // Dormant and resumable, not cancelled.
      stopped: 'paused',
      interrupted: 'paused',
      paused_by_budget: 'paused',
      completed: 'completed',
      finished: 'completed',
      reclaimed: 'completed',
      failed: 'failed',
      cancelled: 'cancelled',
    };
    for (const [status, shown] of Object.entries(expected)) {
      expect([status, taskListStatus(status)]).toEqual([status, shown]);
    }
    expect(taskListStatus('something-new')).toBe('queued');
  });

  it('puts reclaimed sessions in History', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'r', status: 'reclaimed' })],
    });
    expect(tree.history.map(s => s.id)).toEqual(['r']);
  });
});
