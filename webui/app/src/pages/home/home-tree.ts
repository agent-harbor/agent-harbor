/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's left tree (specs/WebUI-PRD.md, WHOME-AREQ2): Manager
 * conversations (active newest first, then settled), active initiatives with
 * one progress indicator per milestones campaign, each expandable to the
 * campaign's sessions and their sub-sessions, forks and observed sub-agents
 * (FM-AREQ20); then sessions in no initiative ("Other sessions") and finished
 * ones ("History"). Computed from records alone, with no LLM call (FM-AREQ11).
 */

import type { Session } from '@agent-harbor/rest-client';

import type {
  CampaignState,
  ConversationState,
  Initiative,
  ManagerConversation,
  TreeSession,
} from './types';

export interface ConversationNode {
  id: string;
  title: string;
  state: ConversationState;
  unread: boolean;
  /** What waits on the operator in it: proposed AREQs and open feedback requests. */
  badge: number;
  origin: ManagerConversation['origin'];
  lastActivityAt: string;
}

export interface SessionNode extends TreeSession {
  children: SessionNode[];
}

export interface CampaignNode {
  id: string;
  title: string;
  planPath: string;
  state: CampaignState;
  completed: number;
  total: number;
  currentMilestone?: string;
  sessions: SessionNode[];
}

export interface InitiativeNode {
  id: string;
  title: string;
  branch?: string;
  campaigns: CampaignNode[];
  /** Sessions waiting on the operator anywhere under it. */
  inbox: number;
}

export interface HomeTree {
  conversations: { active: ConversationNode[]; settled: ConversationNode[] };
  initiatives: InitiativeNode[];
  otherSessions: SessionNode[];
  history: SessionNode[];
}

/** A session that will not change any more. */
const FINISHED = new Set([
  'interrupted',
  'completed',
  'failed',
  'cancelled',
  'finished',
  'stopped',
  'released',
]);

export const isFinished = (status: string) => FINISHED.has(status);

const byRecent = (a: ConversationNode, b: ConversationNode) =>
  b.lastActivityAt.localeCompare(a.lastActivityAt);

function toConversationNode(c: ManagerConversation): ConversationNode {
  return {
    id: c.id,
    title: c.title,
    state: c.state,
    unread: c.unread,
    badge: c.waiting_areqs + c.waiting_feedback,
    origin: c.origin,
    lastActivityAt: c.last_activity_at,
  };
}

function sumInbox(nodes: SessionNode[]): number {
  return nodes.reduce((n, s) => n + s.inbox + sumInbox(s.children), 0);
}

export function buildHomeTree(input: {
  conversations: ManagerConversation[];
  initiatives: Initiative[];
  sessions: TreeSession[];
}): HomeTree {
  const conversations = input.conversations
    .filter(c => c.state !== 'hidden')
    .map(toConversationNode);

  // Sessions as a forest: a session hangs under its first listed parent.
  const nodes = new Map<string, SessionNode>();
  for (const s of input.sessions) nodes.set(s.id, { ...s, children: [] });
  const roots: SessionNode[] = [];
  for (const node of nodes.values()) {
    const parent = node.parent_id ? nodes.get(node.parent_id) : undefined;
    if (parent && parent !== node) parent.children.push(node);
    else roots.push(node);
  }

  // Each campaign takes the roots it names; a sub-session it names directly
  // stays under its parent, wherever that is.
  const claimed = new Set<string>();
  const initiatives = input.initiatives
    .filter(i => i.state === 'active')
    .map<InitiativeNode>(i => {
      const campaigns = i.campaigns.map<CampaignNode>(c => {
        const sessions = c.session_ids
          .map(id => nodes.get(id))
          .filter((n): n is SessionNode => !!n && roots.includes(n));
        for (const s of sessions) claimed.add(s.id);
        return {
          id: c.id,
          title: c.title,
          planPath: c.plan_path,
          state: c.state,
          completed: c.milestones_completed,
          total: c.milestones_total,
          ...(c.current_milestone ? { currentMilestone: c.current_milestone } : {}),
          sessions,
        };
      });
      return {
        id: i.id,
        title: i.title,
        ...(i.branch ? { branch: i.branch } : {}),
        campaigns,
        inbox: campaigns.reduce((n, c) => n + sumInbox(c.sessions), 0),
      };
    });

  const unclaimed = roots.filter(r => !claimed.has(r.id));
  return {
    conversations: {
      active: conversations.filter(c => c.state === 'active').sort(byRecent),
      settled: conversations.filter(c => c.state === 'settled').sort(byRecent),
    },
    initiatives,
    otherSessions: unclaimed.filter(s => !isFinished(s.status)),
    history: unclaimed.filter(s => isFinished(s.status)),
  };
}

/** One REST session as a tree node. */
export function sessionToTreeSession(s: Session): TreeSession {
  const host = s.workspace?.host;
  const fallback = `${s.agent?.type ?? 'session'}${host ? ` on ${host}` : ''} · ${s.id.slice(0, 8)}`;
  const title = (s.prompt ?? '').split('\n')[0]!.trim() || fallback;
  const parent = s.parentSessionIds?.[0];
  return {
    id: s.id,
    title,
    status: s.status,
    inbox: s.awaiting_input ? 1 : 0,
    ...(s.agent?.type ? { agent: s.agent.type } : {}),
    ...(parent ? { parent_id: parent } : {}),
    kind: s.forkedFrom ? 'fork' : 'session',
  };
}
