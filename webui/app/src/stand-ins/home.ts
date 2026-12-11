/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An in-memory home API in ux-ledger's proposal v1 shapes: the fixture the
 * page falls back to while the server lacks the conversation and initiative
 * routes, and what stories and tests render. Its Manager answers every message
 * with a canned reply that says it is one, so a demo never passes a fixture off
 * as the Manager. Like the server, settling a conversation with a proposed AREQ
 * is refused with 409 `conversation-has-waiting`.
 */

import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import type { HomeApi, StartConversationRequest } from '../pages/home/services';
import { HomeNotFoundError, HomeProblemError } from '../pages/home/types';
import type {
  Conversation,
  ConversationSummary,
  Initiative,
  TreeSession,
  Turn,
  TurnAuthor,
} from '../pages/home/types';

const MINUTE = 60_000;
const HIDE_SETTLED_AFTER_MS = 3 * 24 * 60 * MINUTE;

type Seed = Omit<Conversation, 'turnCount' | 'lastTurn'> & { proposals?: string[] };

function conversation(
  over: Partial<Seed> & Pick<Seed, 'id' | 'title' | 'createdAt' | 'lastActivityAt'>,
): Seed {
  return {
    origin: 'operator',
    originReason: null,
    splitFrom: null,
    state: 'active',
    settledAt: null,
    settleNote: null,
    hidesAt: null,
    unread: false,
    waiting: { proposedAreqs: 0 },
    summary: null,
    currentSessionId: null,
    turns: [],
    ...over,
  };
}

function seed(now: number) {
  const at = (minutesAgo: number) => new Date(now - minutesAgo * MINUTE).toISOString();
  const turn = (
    seq: number,
    author: TurnAuthor,
    text: string,
    minutesAgo: number,
    fork: string | null = null,
  ): Turn => ({ seq, author, text, at: at(minutesAgo), forkSessionId: fork });

  const conversations: Seed[] = [
    conversation({
      id: 'conv-areq-ledger',
      title: 'AREQ ledger and the changes sidebar',
      createdAt: at(180),
      lastActivityAt: at(4),
      unread: true,
      waiting: { proposedAreqs: 2, feedbackRequests: 0 },
      currentSessionId: 'fork-b7',
      proposals: ['proposal:areq-ledger-in-tui', 'proposal:undelivered-inventory-on-dashboard'],
      turns: [
        turn(
          1,
          'operator',
          'I keep telling agents in different sessions about requirements and then I forget where I asked. I want a level-triggered ledger for AREQs.',
          180,
        ),
        turn(
          2,
          'manager',
          'Proposed **FM-AREQ39..FM-AREQ44** (the AREQ ledger and the undelivered inventory) in `specs/Manager-Agent.md`. Two are waiting for your approval in the changes sidebar.',
          170,
          'fork-a1',
        ),
        turn(
          3,
          'manager',
          'FM15 (the ledger) is planned in `2026-10-28-Fleet-and-Campaign-Manager.milestones.org`; `ux-ledger` is implementing it.',
          4,
          'fork-b7',
        ),
      ],
    }),
    conversation({
      id: 'conv-release-0617',
      title: 'Release 0.6.17: failing macOS gate',
      origin: 'event',
      originReason: 'The release gate failed on the macOS leg.',
      originEvent: {
        kind: 'release-gate',
        title: 'Release gate failed on macOS · 0.6.17',
        url: 'https://ci.example.test/agent-harbor/release/0.6.17/macos',
        at: at(61),
      },
      createdAt: at(60),
      lastActivityAt: at(30),
      waiting: { proposedAreqs: 0, feedbackRequests: 1 },
      turns: [
        turn(
          1,
          'manager',
          'The release gate failed on the macOS leg (Keychain prompt). I started this conversation because the fix needs your decision on the signing identity.',
          60,
          'fork-c2',
        ),
      ],
    }),
    conversation({
      id: 'conv-credentials',
      title: 'Renew the fleet credentials',
      origin: 'schedule',
      originReason: 'The weekly credential check.',
      state: 'settled',
      createdAt: at(2000),
      lastActivityAt: at(1500),
      settledAt: at(1500),
      hidesAt: new Date(now - 1500 * MINUTE + HIDE_SETTLED_AFTER_MS).toISOString(),
      settleNote: 'Both renewed.',
      turns: [
        turn(
          1,
          'manager',
          'The weekly credential check found two accounts expiring this week; both renewed.',
          2000,
        ),
      ],
    }),
    conversation({
      id: 'conv-old',
      title: 'An old settled conversation',
      state: 'hidden',
      createdAt: at(9000),
      lastActivityAt: at(9000),
      settledAt: at(9000),
    }),
  ];

  const plan = (path: string) => `agent-harbor:${path}`;
  const initiatives: Initiative[] = [
    {
      id: 'initiative:Manager UX',
      title: 'Manager UX',
      state: 'running',
      undeliveredAreqs: 4,
      campaigns: [
        {
          id: plan('milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org'),
          title: 'Fleet and Campaign Manager',
          repo: 'agent-harbor',
          planPath: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
          branch: 'agents',
          state: 'running',
          milestonesCompleted: 9,
          milestonesTotal: 19,
          deliverablesCompleted: 71,
          deliverablesTotal: 132,
          currentMilestone: 'FM18: WebUI Home',
          manager: '@fm-mgr',
          sessionIds: ['sess-fm-mgr'],
        },
        {
          id: plan('milestones/2026-10-14-Inbox-Prioritization.milestones.org'),
          title: 'Inbox Prioritization',
          repo: 'agent-harbor',
          planPath: 'milestones/2026-10-14-Inbox-Prioritization.milestones.org',
          branch: 'agents',
          state: 'running',
          milestonesCompleted: 12,
          milestonesTotal: 16,
          deliverablesCompleted: 58,
          deliverablesTotal: 70,
          currentMilestone: 'M15: Feedback routing',
          manager: null,
          sessionIds: ['sess-inbox'],
        },
      ],
    },
    {
      id: plan('milestones/2026-11-02-Fleet-Capacity.milestones.org'),
      title: 'Self-hosted fleet',
      state: 'planned',
      undeliveredAreqs: 0,
      campaigns: [
        {
          id: plan('milestones/2026-11-02-Fleet-Capacity.milestones.org'),
          title: 'Fleet capacity',
          repo: 'agent-harbor',
          planPath: 'milestones/2026-11-02-Fleet-Capacity.milestones.org',
          branch: 'fleet-capacity',
          state: 'planned',
          milestonesCompleted: 2,
          milestonesTotal: 7,
          currentMilestone: null,
          manager: null,
          sessionIds: ['sess-capacity'],
        },
      ],
    },
  ];

  const sessions: TreeSession[] = [
    {
      id: 'sess-fm-mgr',
      branch: 'agents',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-18T09:50:00Z',
      title: 'fm-mgr: drive the FM plan',
      status: 'running',
      inbox: 0,
      agent: 'claude',
    },
    {
      id: 'sess-ux-home',
      title: 'ux-home: the WebUI home page',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parentId: 'sess-fm-mgr',
      progress: { completed: 3, total: 8, deliverables: { done: 19, total: 41 } },
    },
    {
      id: 'sess-ux-changes',
      title: 'ux-changes: the changes sidebar',
      status: 'running',
      inbox: 1,
      agent: 'codex',
      parentId: 'sess-fm-mgr',
    },
    {
      id: 'sess-ux-ledger',
      title: 'ux-ledger: the AREQ ledger',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parentId: 'sess-fm-mgr',
      progress: { completed: 5, total: 6, deliverables: { done: 24, total: 27 } },
    },
    {
      id: 'sess-ux-ledger-explore',
      title: 'Explore: ledger storage',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parentId: 'sess-ux-ledger',
      kind: 'observed',
    },
    {
      id: 'sess-ux-ledger-fork',
      title: 'ux-ledger fork: try SQLite for the ledger',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parentId: 'sess-ux-ledger',
      kind: 'fork',
    },
    {
      id: 'sess-ux-ledger-review',
      title: 'Review: ledger schema',
      status: 'completed',
      inbox: 0,
      agent: 'codex',
      parentId: 'sess-ux-ledger',
    },
    {
      id: 'sess-inbox',
      branch: 'agents',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-18T09:20:00Z',
      title: 'Inbox M15: feedback routing',
      status: 'paused',
      inbox: 1,
      agent: 'codex',
      progress: { completed: 2, total: 5 },
    },
    {
      id: 'sess-capacity',
      branch: 'fleet-capacity',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-17T16:00:00Z',
      title: 'Fleet capacity probe',
      status: 'failed',
      inbox: 0,
      agent: 'claude',
    },
    {
      id: 'session-detail',
      branch: 'oauth2-refresh',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-18T09:57:00Z',
      title: 'Implement OAuth2 authentication with refresh token rotation',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      handle: {
        text: 'nixos-ci-bare-001:oauth2',
        name: 'oauth2',
        qualifier: 'nixos-ci-bare-001',
        superseded: false,
      },
    },
    {
      id: 'session-detail-review',
      title: 'Security review: token rotation',
      status: 'running',
      inbox: 0,
      agent: 'codex',
      parentId: 'session-detail',
    },
    {
      id: 'session-detail-tests',
      title: 'Fork: refresh token tests',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parentId: 'session-detail',
      kind: 'fork',
    },
    {
      id: 'sess-typeahead',
      branch: 'agents',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-18T09:36:00Z',
      title: 'webui-typeahead: terminal typeahead',
      status: 'running',
      inbox: 0,
      agent: 'claude',
    },
    {
      id: 'sess-hub-https',
      branch: 'hub-https',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
      lastActivityAt: '2026-11-18T09:29:00Z',
      title: 'hub-https: HTTPS for the hub',
      status: 'queued',
      inbox: 0,
      agent: 'codex',
    },
    {
      // An interactive `ah claude` session: no branch is known, so it goes
      // under its working directory.
      id: 'sess-ah-claude',
      title: 'ah claude: interactive',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      workdir: '/home/operator/ah',
      lastActivityAt: '2026-11-18T09:10:00Z',
    },
    {
      id: 'sess-done',
      title: 'Fix the login test principal',
      status: 'completed',
      inbox: 0,
      agent: 'claude',
      lastActivityAt: '2026-11-18T10:05:00Z',
    },
    {
      id: 'sess-flaky-ci',
      title: 'Quarantine the flaky macOS CI job',
      status: 'completed',
      inbox: 0,
      agent: 'codex',
      lastActivityAt: '2026-11-05T15:30:00Z',
    },
    {
      id: 'sess-docs-tour',
      title: 'Docs: the onboarding tour',
      status: 'cancelled',
      inbox: 0,
      agent: 'claude',
      lastActivityAt: '2026-10-12T09:00:00Z',
    },
  ];
  // The open questions of the conversations' forks (FB-8): the release
  // conversation's fork asks which identity signs the macOS build.
  const questions: Record<string, FeedbackResponseItem[]> = {
    'conv-release-0617': [
      {
        id: 'fb-signing-identity',
        taskId: 'task-release-0617',
        sessionId: 'fork-c2',
        type: 'options',
        question: 'Which identity should sign the macOS build?',
        options: [
          { id: 'developer-id', label: 'Developer ID Application (the release identity)' },
          { id: 'ad-hoc', label: 'Ad-hoc signature (unsigned for distribution)' },
        ],
        context:
          'The release gate failed on the macOS leg: the Keychain prompted for the signing identity and the job timed out.',
        status: 'pending',
        createdAt: at(59),
        updatedAt: at(59),
        links: {
          self: '/api/v1/tasks/task-release-0617/feedback/fb-signing-identity',
          respond: '/api/v1/tasks/task-release-0617/feedback/fb-signing-identity/respond',
        },
      },
    ],
  };
  return { conversations, initiatives, sessions, questions };
}

export interface FixtureHomeApiOptions {
  /** Delay before the canned Manager reply; 0 replies at once. */
  replyDelayMs?: number;
  now?: () => number;
}

export function createFixtureHomeApi(opts: FixtureHomeApiOptions = {}): HomeApi {
  const now = opts.now ?? Date.now;
  const replyDelayMs = opts.replyDelayMs ?? 1_500;
  const data = seed(now());
  let nextId = 1;

  const find = (id: string) => {
    const c = data.conversations.find(x => x.id === id);
    if (!c) throw new HomeNotFoundError(`No conversation ${id}.`);
    return c;
  };
  const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
  const full = ({ proposals: _p, ...c }: Seed): Conversation => {
    const last = c.turns.at(-1);
    return {
      ...c,
      turnCount: c.turns.length,
      lastTurn: last
        ? { seq: last.seq, author: last.author, preview: last.text.slice(0, 200), at: last.at }
        : null,
    };
  };
  const summary = (c: Seed): ConversationSummary => {
    const { turns: _t, ...rest } = full(c);
    return rest;
  };

  const append = (c: Seed, author: TurnAuthor, text: string) => {
    const t: Turn = {
      seq: c.turns.length + 1,
      author,
      text,
      at: new Date(now()).toISOString(),
      forkSessionId: author === 'manager' ? `fork-fixture-${nextId++}` : null,
    };
    c.turns.push(t);
    c.lastActivityAt = t.at;
    if (author !== 'operator') c.unread = true;
    // A turn in a settled or hidden conversation makes it active (FM-AREQ46).
    if (c.state !== 'active') {
      c.state = 'active';
      c.settledAt = null;
      c.hidesAt = null;
    }
    return t;
  };

  const reply = (c: Seed) => {
    const answer = () =>
      append(
        c,
        'manager',
        '_Fixture reply._ The server has no Manager conversations route yet, so this page answers from its fixture. Your message is kept in this browser tab only.',
      );
    if (replyDelayMs === 0) answer();
    else setTimeout(answer, replyDelayMs);
  };

  return {
    listConversations: async () => {
      const shown = data.conversations.filter(c => c.state !== 'hidden');
      const active = shown
        .filter(c => c.state === 'active')
        .sort((a, b) => b.lastActivityAt.localeCompare(a.lastActivityAt));
      const settled = shown
        .filter(c => c.state === 'settled')
        .sort((a, b) => (b.settledAt ?? '').localeCompare(a.settledAt ?? ''));
      return clone([...active, ...settled].map(summary));
    },
    getConversation: async id => clone(full(find(id))),
    startConversation: async (req: StartConversationRequest) => {
      const firstLine = req.message.split('\n')[0]!.trim();
      const c = conversation({
        id: `conv-new-${nextId++}`,
        title: req.title ?? (firstLine.length > 80 ? `${firstLine.slice(0, 77)}...` : firstLine),
        createdAt: new Date(now()).toISOString(),
        lastActivityAt: new Date(now()).toISOString(),
      });
      data.conversations.push(c);
      append(c, 'operator', req.message);
      reply(c);
      return clone(full(c));
    },
    postTurn: async (id, text) => {
      const c = find(id);
      const t = append(c, 'operator', text);
      reply(c);
      return clone(t);
    },
    markRead: async id => {
      find(id).unread = false;
    },
    settleConversation: async (id, note) => {
      const c = find(id);
      if (c.proposals?.length && c.waiting.proposedAreqs > 0) {
        throw new HomeProblemError(
          `Settle refused: proposed AREQs wait in this conversation (${c.proposals.join(', ')}).`,
          409,
          { type: 'conversation-has-waiting', proposedAreqs: c.proposals },
        );
      }
      c.state = 'settled';
      c.settledAt = new Date(now()).toISOString();
      c.hidesAt = new Date(now() + HIDE_SETTLED_AFTER_MS).toISOString();
      c.settleNote = note ?? null;
      return clone(summary(c));
    },
    reopenConversation: async id => {
      const c = find(id);
      c.state = 'active';
      c.settledAt = null;
      c.hidesAt = null;
      return clone(summary(c));
    },
    listInitiatives: async () => clone(data.initiatives),
    listSessions: async () => clone(data.sessions),
    listConversationQuestions: async id => {
      find(id);
      return clone((data.questions[id] ?? []).filter(q => q.status === 'pending'));
    },
    answerQuestion: async (item, response) => {
      for (const [conversationId, list] of Object.entries(data.questions)) {
        const question = list.find(q => q.id === item.id);
        if (!question) continue;
        if (question.status !== 'pending') {
          throw new HomeProblemError(`The question was already answered.`, 409);
        }
        question.status = 'answered';
        question.response = response;
        const c = data.conversations.find(x => x.id === conversationId);
        if (c?.waiting.feedbackRequests) c.waiting.feedbackRequests -= 1;
        return;
      }
      throw new HomeNotFoundError(`No question ${item.id}.`);
    },
  };
}
