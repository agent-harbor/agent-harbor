/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An in-memory home API: the fixture the page falls back to while the server
 * lacks the conversation and initiative routes, and what stories and tests
 * render. Its Manager answers every message with a canned reply that says it
 * is one, so a demo never passes a fixture off as the Manager.
 */

import type { HomeApi, StartConversationRequest } from './services';
import type {
  ConversationTurn,
  Initiative,
  ManagerConversation,
  ManagerConversationDetail,
  TreeSession,
} from './types';

const MINUTE = 60_000;

function seed(now: number) {
  const at = (minutesAgo: number) => new Date(now - minutesAgo * MINUTE).toISOString();
  const conversations: ManagerConversationDetail[] = [
    {
      id: 'conv-areq-ledger',
      title: 'AREQ ledger and the changes sidebar',
      origin: 'operator',
      state: 'active',
      created_at: at(180),
      last_activity_at: at(4),
      unread: true,
      waiting_areqs: 2,
      waiting_feedback: 0,
      turns: [
        {
          id: 't1',
          role: 'operator',
          text: 'I keep telling agents in different sessions about requirements and then I forget where I asked. I want a level-triggered ledger for AREQs.',
          at: at(180),
        },
        {
          id: 't2',
          role: 'manager',
          text: 'Proposed **FM-AREQ39..FM-AREQ44** (the AREQ ledger and the undelivered inventory) in `specs/Manager-Agent.md`. Two are waiting for your approval in the changes sidebar.',
          at: at(170),
          session_id: 'fork-a1',
        },
        {
          id: 't3',
          role: 'manager',
          text: 'FM15 (the ledger) is planned in `2026-10-28-Fleet-and-Campaign-Manager.milestones.org`; `ux-ledger` is implementing it.',
          at: at(4),
          session_id: 'fork-b7',
        },
      ],
    },
    {
      id: 'conv-release-0617',
      title: 'Release 0.6.17: failing macOS gate',
      origin: 'event',
      state: 'active',
      created_at: at(60),
      last_activity_at: at(30),
      unread: false,
      waiting_areqs: 0,
      waiting_feedback: 1,
      turns: [
        {
          id: 't1',
          role: 'manager',
          text: 'The release gate failed on the macOS leg (Keychain prompt). I started this conversation because the fix needs your decision on the signing identity.',
          at: at(60),
          session_id: 'fork-c2',
        },
      ],
    },
    {
      id: 'conv-credentials',
      title: 'Renew the fleet credentials',
      origin: 'schedule',
      state: 'settled',
      created_at: at(2000),
      last_activity_at: at(1500),
      settled_at: at(1500),
      unread: false,
      waiting_areqs: 0,
      waiting_feedback: 0,
      turns: [
        {
          id: 't1',
          role: 'manager',
          text: 'The weekly credential check found two accounts expiring this week; both renewed.',
          at: at(2000),
        },
      ],
    },
    {
      id: 'conv-old',
      title: 'An old settled conversation',
      origin: 'operator',
      state: 'hidden',
      created_at: at(9000),
      last_activity_at: at(9000),
      unread: false,
      waiting_areqs: 0,
      waiting_feedback: 0,
      turns: [],
    },
  ];

  const initiatives: Initiative[] = [
    {
      id: 'init-manager-ux',
      title: 'Manager UX',
      state: 'active',
      branch: 'agents',
      campaigns: [
        {
          id: 'camp-fm',
          title: 'Fleet and Campaign Manager',
          plan_path: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
          state: 'running',
          milestones_completed: 9,
          milestones_total: 19,
          current_milestone: 'FM18: WebUI Home',
          manager_session_id: 'sess-fm-mgr',
          session_ids: ['sess-fm-mgr'],
        },
        {
          id: 'camp-inbox',
          title: 'Inbox Prioritization',
          plan_path: 'milestones/2026-10-14-Inbox-Prioritization.milestones.org',
          state: 'waiting',
          milestones_completed: 12,
          milestones_total: 16,
          current_milestone: 'M15: Feedback routing',
          session_ids: ['sess-inbox'],
        },
      ],
    },
    {
      id: 'init-fleet',
      title: 'Self-hosted fleet',
      state: 'active',
      campaigns: [
        {
          id: 'camp-fleet',
          title: 'Fleet capacity',
          plan_path: 'milestones/2026-11-02-Fleet-Capacity.milestones.org',
          state: 'stalled',
          milestones_completed: 2,
          milestones_total: 7,
          session_ids: ['sess-capacity'],
        },
      ],
    },
  ];

  const sessions: TreeSession[] = [
    {
      id: 'sess-fm-mgr',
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
      parent_id: 'sess-fm-mgr',
    },
    {
      id: 'sess-ux-changes',
      title: 'ux-changes: the changes sidebar',
      status: 'running',
      inbox: 1,
      agent: 'codex',
      parent_id: 'sess-fm-mgr',
    },
    {
      id: 'sess-ux-ledger',
      title: 'ux-ledger: the AREQ ledger',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parent_id: 'sess-fm-mgr',
    },
    {
      id: 'sess-ux-ledger-explore',
      title: 'Explore: ledger storage',
      status: 'running',
      inbox: 0,
      agent: 'claude',
      parent_id: 'sess-ux-ledger',
      kind: 'observed',
    },
    {
      id: 'sess-inbox',
      title: 'Inbox M15: feedback routing',
      status: 'paused',
      inbox: 1,
      agent: 'codex',
    },
    {
      id: 'sess-capacity',
      title: 'Fleet capacity probe',
      status: 'failed',
      inbox: 0,
      agent: 'claude',
    },
    {
      id: 'sess-typeahead',
      title: 'webui-typeahead: terminal typeahead',
      status: 'running',
      inbox: 0,
      agent: 'claude',
    },
    {
      id: 'sess-hub-https',
      title: 'hub-https: HTTPS for the hub',
      status: 'queued',
      inbox: 0,
      agent: 'codex',
    },
    {
      id: 'sess-done',
      title: 'Fix the login test principal',
      status: 'completed',
      inbox: 0,
      agent: 'claude',
    },
  ];
  return { conversations, initiatives, sessions };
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
    if (!c) throw new Error(`no conversation ${id}`);
    return c;
  };
  const summary = ({ turns: _turns, ...c }: ManagerConversationDetail): ManagerConversation => ({
    ...c,
  });
  const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;

  const append = (c: ManagerConversationDetail, role: ConversationTurn['role'], text: string) => {
    const turn: ConversationTurn = {
      id: `t${c.turns.length + 1}-${nextId++}`,
      role,
      text,
      at: new Date(now()).toISOString(),
      ...(role === 'manager' ? { session_id: `fork-fixture-${nextId}` } : {}),
    };
    c.turns.push(turn);
    c.last_activity_at = turn.at;
    if (c.state !== 'active') {
      c.state = 'active';
      delete c.settled_at;
    }
    return turn;
  };

  const reply = (c: ManagerConversationDetail) => {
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
    listConversations: async () => clone(data.conversations.map(summary)),
    getConversation: async id => {
      const c = find(id);
      c.unread = false;
      return clone(c);
    },
    startConversation: async (req: StartConversationRequest) => {
      const firstLine = req.message.split('\n')[0]!.trim();
      const c: ManagerConversationDetail = {
        id: `conv-new-${nextId++}`,
        title: firstLine.length > 60 ? `${firstLine.slice(0, 57)}...` : firstLine,
        origin: 'operator',
        state: 'active',
        created_at: new Date(now()).toISOString(),
        last_activity_at: new Date(now()).toISOString(),
        unread: false,
        waiting_areqs: 0,
        waiting_feedback: 0,
        turns: [],
      };
      data.conversations.push(c);
      append(c, 'operator', req.message);
      reply(c);
      return clone(summary(c));
    },
    sendMessage: async (id, message) => {
      const c = find(id);
      const turn = append(c, 'operator', message);
      reply(c);
      return clone(turn);
    },
    settleConversation: async id => {
      const c = find(id);
      c.state = 'settled';
      c.settled_at = new Date(now()).toISOString();
      return clone(summary(c));
    },
    reopenConversation: async id => {
      const c = find(id);
      c.state = 'active';
      delete c.settled_at;
      return clone(summary(c));
    },
    listInitiatives: async () => clone(data.initiatives),
    listSessions: async () => clone(data.sessions),
  };
}
