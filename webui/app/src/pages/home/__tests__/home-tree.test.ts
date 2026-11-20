/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WHOME-AREQ2 (specs/WebUI-PRD.md § Home): the left sidebar's tree is
 * conversations first (active newest first, settled below, hidden not at all),
 * then the active branches: a branch's plans (initiatives, one progress
 * indicator per campaign, expandable to the campaign's sessions and their
 * sub-sessions) and every live session on the branch in one row; a session
 * with no known branch under its working directory; finished ones "History". The tree is computed from records
 * alone (FM-AREQ11), so it is a pure function and tested as one.
 */

import { describe, expect, it } from 'vitest';

import type { SessionPriority } from '@agent-harbor/rest-client';

import {
  BRANCH_RESORT_MS,
  buildHomeTree,
  calmBranchOrder,
  sessionToTreeSession,
  taskListStatus,
  type BranchOrderState,
  type InitiativeNode,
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

/** The live sessions no campaign names, by the row that holds them. */
const loose = (tree: ReturnType<typeof buildHomeTree>) =>
  tree.initiatives.flatMap(i => (i.sessions ?? []).map(s => s.id));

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
    expect(loose(tree)).toEqual(['loose']);
  });

  it('shows a session named by two campaigns once, under the first', () => {
    const second: Initiative = {
      ...INITIATIVE,
      id: 'i2',
      campaigns: [campaign({ id: 'k9', branch: 'other', sessionIds: ['s1'] })],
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
    expect(loose(tree)).toEqual(['live']);
    expect(tree.history.map(s => s.id)).toEqual(['done']);
  });

  it('keeps sessions whose parents form a cycle at the top level', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'a', parentId: 'b' }), sess({ id: 'b', parentId: 'a' })],
    });
    expect(loose(tree).sort()).toEqual(['a', 'b']);
  });

  it('keeps a sub-session whose parent is not listed at the top level', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [sess({ id: 'orphan', parentId: 'not-listed' })],
    });
    expect(loose(tree)).toEqual(['orphan']);
  });
});

describe('active branches (the operator, 2026-11-18)', () => {
  it('merges an initiative and the live sessions on its branch into one row', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [INITIATIVE],
      sessions: [
        sess({ id: 's1' }),
        sess({ id: 'on-agents', branch: 'agents', repo: 'https://github.com/x/agent-harbor.git' }),
        sess({ id: 'other-repo', branch: 'agents', repo: 'https://github.com/x/elsewhere.git' }),
      ],
    });
    const row = tree.initiatives.find(i => i.id === 'i1')!;
    expect(row.kind).toBe('plan');
    expect(row.title).toBe('Manager UX');
    expect(row.branch).toBe('agents');
    expect(row.sessions!.map(s => s.id)).toEqual(['on-agents']);
    // The same branch name in another repository is another branch, and
    // each row names its repository.
    const other = tree.initiatives.find(i => i.id !== 'i1')!;
    expect([other.kind, other.title, other.sessions!.map(s => s.id)]).toEqual([
      'branch',
      'agents (elsewhere)',
      ['other-repo'],
    ]);
    expect(row.branchLabel).toBe('agents (agent-harbor)');
    // One row per branch.
    expect(tree.initiatives.filter(i => i.branch === 'agents' && i.kind === 'plan')).toHaveLength(
      1,
    );
  });

  it('never draws two rows for one branch: initiatives sharing it are merged', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [
        INITIATIVE,
        {
          ...INITIATIVE,
          id: 'i2',
          title: 'Fleet',
          undeliveredAreqs: 1,
          campaigns: [campaign({ id: 'k3' })],
        },
      ],
      sessions: [],
    });
    expect(tree.initiatives).toHaveLength(1);
    expect(tree.initiatives[0]!.title).toBe('Manager UX · Fleet');
    expect(tree.initiatives[0]!.campaigns.map(c => c.id)).toEqual(['k1', 'k2', 'k3']);
    expect(tree.initiatives[0]!.undeliveredAreqs).toBe(4);
  });

  it('names the repository of plan-less branches that share a name, and only then', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [
        sess({ id: 'a', branch: 'main', repo: 'https://github.com/x/one.git' }),
        sess({ id: 'b', branch: 'main', repo: 'git@github.com:x/two.git' }),
        sess({ id: 'c', branch: 'solo', repo: 'https://github.com/x/one.git' }),
      ],
    });
    expect(tree.initiatives.map(i => [i.id, i.title, i.sessions!.map(s => s.id)])).toEqual([
      ['branch:one:main', 'main (one)', ['a']],
      ['branch:two:main', 'main (two)', ['b']],
      ['branch:one:solo', 'solo', ['c']],
    ]);
  });

  it('keeps an initiative whose campaigns disagree on the branch as its own row', () => {
    const split: Initiative = {
      ...INITIATIVE,
      id: 'split',
      campaigns: [campaign({ id: 'a', branch: 'one' }), campaign({ id: 'b', branch: 'two' })],
    };
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [split],
      sessions: [sess({ id: 'x', branch: 'one' })],
    });
    expect(tree.initiatives.map(i => [i.id, i.branch, i.kind])).toEqual([
      ['split', undefined, 'plan'],
      ['branch:one', 'one', 'branch'],
    ]);
  });

  it('titles a plan-less branch by its name and groups branch-less sessions by their directory', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [
        sess({ id: 'b1', branch: 'hub-https', progress: { completed: 1, total: 4 } }),
        sess({ id: 'b2', branch: 'hub-https' }),
        sess({ id: 'w1', workdir: '/home/someone/ah' }),
        sess({ id: 'w2', workdir: '/home/someone/ah' }),
        sess({ id: 'h1', workdir: 'build-host' }),
      ],
    });
    expect(tree.initiatives.map(i => [i.kind, i.title, (i.sessions ?? []).map(s => s.id)])).toEqual(
      [
        ['branch', 'hub-https', ['b1', 'b2']],
        ['workdir', '~/ah (no branch)', ['w1', 'w2']],
        ['workdir', 'build-host (no branch)', ['h1']],
      ],
    );
  });

  it('orders branches by the inbox priority waiting in them, then how many wait, then by name, never by activity', () => {
    const tree = buildHomeTree({
      conversations: [],
      initiatives: [],
      sessions: [
        sess({ id: 'z', branch: 'zeta', lastActivityAt: '2026-11-18T10:00:00Z' }),
        sess({ id: 'a', branch: 'alpha', lastActivityAt: '2026-11-18T08:00:00Z' }),
        sess({ id: 'n1', branch: 'normal-two', inbox: 1 }),
        sess({ id: 'n2', branch: 'normal-two', inbox: 1 }),
        sess({ id: 'n3', branch: 'normal-one', inbox: 1 }),
        sess({ id: 'u', branch: 'urgent', inbox: 0 }),
        sess({ id: 'l', branch: 'low', inbox: 1 }),
      ],
      // The inbox's effective priorities; `u` waits on an item the badge does not count.
      inboxPriority: id => ({ u: 'urgent', l: 'low' })[id] as SessionPriority | undefined,
    });
    expect(tree.initiatives.map(i => [i.title, i.inboxPriority ?? null, i.waiting])).toEqual([
      ['urgent', 'urgent', 1],
      ['normal-two', 'normal', 2],
      ['normal-one', 'normal', 1],
      ['low', 'low', 1],
      ['alpha', null, 0],
      ['zeta', null, 0],
    ]);
  });

  it("keeps the branches' order between reads until a minute has passed or a priority class changes", () => {
    const build = (
      sessions: Parameters<typeof sess>[0][],
      inboxPriority?: Record<string, SessionPriority>,
    ) =>
      buildHomeTree({
        conversations: [],
        initiatives: [],
        sessions: sessions.map(sess),
        ...(inboxPriority ? { inboxPriority: (id: string) => inboxPriority[id] } : {}),
      }).initiatives;
    const titles = (rows: InitiativeNode[]) => rows.map(r => r.title);
    const base = [
      { id: 'b', branch: 'bravo', inbox: 1 },
      { id: 'c', branch: 'charlie', inbox: 1 },
    ];
    let state: BranchOrderState | null = null;
    const show = (rows: InitiativeNode[], now: number) => {
      const calm = calmBranchOrder(rows, state, now);
      state = calm.state;
      return titles(calm.rows);
    };
    expect(show(build(base), 0)).toEqual(['bravo', 'charlie']);
    // charlie gets a second waiting session: same class, more waiting — the order holds.
    const more = [...base, { id: 'c2', branch: 'charlie', inbox: 1 }];
    expect(show(build(more), 5_000)).toEqual(['bravo', 'charlie']);
    // A new branch goes in at its sorted place among the kept rows.
    expect(show(build([...more, { id: 'a', branch: 'alpha', inbox: 1 }]), 10_000)).toEqual([
      'alpha',
      'bravo',
      'charlie',
    ]);
    // A minute after the last sort, it re-sorts.
    expect(
      show(build([...more, { id: 'a', branch: 'alpha', inbox: 1 }]), BRANCH_RESORT_MS),
    ).toEqual(['charlie', 'alpha', 'bravo']);
    // A priority class change re-sorts at once.
    expect(
      show(
        build([...more, { id: 'a', branch: 'alpha', inbox: 1 }], { b: 'urgent' }),
        BRANCH_RESORT_MS + 1_000,
      ),
    ).toEqual(['bravo', 'charlie', 'alpha']);
  });

  it('reads the branch, repository, directory and activity of a REST session', () => {
    const node = sessionToTreeSession({
      id: 'abc',
      status: 'running',
      prompt: 'p',
      createdAt: '2026-11-18T09:00:00Z',
      updatedAt: '2026-11-18T09:30:00Z',
      vcs: { repo_url: 'https://github.com/x/agent-harbor.git', branch: 'feature' },
      workspace: { snapshotProvider: '', mountPath: '', host: 'macbook-2012' },
    } as never);
    expect([node.branch, node.repo, node.workdir, node.lastActivityAt]).toEqual([
      'feature',
      'https://github.com/x/agent-harbor.git',
      'macbook-2012',
      '2026-11-18T09:30:00Z',
    ]);
    const branchless = sessionToTreeSession({
      id: 'def',
      status: 'running',
      prompt: 'p',
      createdAt: '2026-11-18T09:00:00Z',
      updatedAt: '2026-11-18T09:00:00Z',
      vcs: { repo_url: null, branch: null },
      workspace: { snapshotProvider: '', mountPath: '/home/someone/ah', host: 'h' },
    } as never);
    expect([branchless.branch, branchless.repo, branchless.workdir]).toEqual([
      undefined,
      undefined,
      '/home/someone/ah',
    ]);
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
      // The record the dashboard's session card draws (WHOME-AREQ3).
      record: expect.objectContaining({ id: 'x', prompt: 'Fix the tree\nand more' }),
    });
  });

  it('carries the handle the server sent, as sent (WSID-AREQ1)', () => {
    const node = sessionToTreeSession({
      id: 'x',
      status: 'running',
      prompt: 'p',
      handle: {
        scope: 'host',
        qualifier: 'ci-1',
        name: 'oauth',
        display: 'ci-1:oauth',
        superseded: true,
      },
    } as never);
    expect(node.handle).toEqual({ text: 'ci-1:oauth', superseded: true });
  });
});

describe('reusing the task page components', () => {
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
