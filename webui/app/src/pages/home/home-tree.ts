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

import type { MilestoneProgressResponse, Session } from '@agent-harbor/rest-client';

import type { TaskListItemProps } from '../../components/task-details/TaskListItem';

import type {
  CampaignState,
  ConversationState,
  Initiative,
  ConversationSummary,
  TreeSession,
} from './types';

export interface ConversationNode {
  id: string;
  title: string;
  state: ConversationState;
  unread: boolean;
  /** What waits on the operator in it: proposed AREQs and open feedback requests. */
  badge: number;
  origin: ConversationSummary['origin'];
  lastActivityAt: string;
  settledAt: string | null;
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
  state: Initiative['state'];
  /** Undelivered AREQs whose record names it. */
  undeliveredAreqs: number;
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
  'reclaimed',
]);

export const isFinished = (status: string) => FINISHED.has(status);

/** Settled ones newest-settled first, as the server lists them. */
const bySettled = (a: ConversationNode, b: ConversationNode) =>
  (b.settledAt ?? '').localeCompare(a.settledAt ?? '');

const byRecent = (a: ConversationNode, b: ConversationNode) =>
  b.lastActivityAt.localeCompare(a.lastActivityAt);

function toConversationNode(c: ConversationSummary): ConversationNode {
  return {
    id: c.id,
    title: c.title,
    state: c.state,
    unread: c.unread,
    badge: c.waiting.proposedAreqs + (c.waiting.feedbackRequests ?? 0),
    origin: c.origin,
    lastActivityAt: c.lastActivityAt,
    settledAt: c.settledAt,
  };
}

function sumInbox(nodes: SessionNode[]): number {
  return nodes.reduce((n, s) => n + s.inbox + sumInbox(s.children), 0);
}

export function buildHomeTree(input: {
  conversations: ConversationSummary[];
  initiatives: Initiative[];
  sessions: TreeSession[];
}): HomeTree {
  const conversations = input.conversations
    .filter(c => c.state !== 'hidden')
    .map(toConversationNode);

  // Sessions as a forest: a session hangs under its first listed parent.
  const nodes = new Map<string, SessionNode>();
  for (const s of input.sessions) nodes.set(s.id, { ...s, children: [] });
  // A session whose parent chain leads back to itself is a root: records can
  // disagree, and a cycle must not hide its sessions.
  const inCycle = (node: SessionNode) => {
    const seen = new Set<string>([node.id]);
    for (let p = node.parentId; p !== undefined; p = nodes.get(p)?.parentId) {
      if (seen.has(p)) return p === node.id;
      if (!nodes.has(p)) return false;
      seen.add(p);
    }
    return false;
  };
  const roots: SessionNode[] = [];
  for (const node of nodes.values()) {
    const parent = node.parentId ? nodes.get(node.parentId) : undefined;
    if (parent && !inCycle(node)) parent.children.push(node);
    else roots.push(node);
  }

  // Each campaign takes the roots it names; a sub-session it names directly
  // stays under its parent, wherever that is.
  const claimed = new Set<string>();
  const initiatives = input.initiatives
    .filter(i => i.state !== 'completed')
    .map<InitiativeNode>(i => {
      const campaigns = i.campaigns.map<CampaignNode>(c => {
        const sessions = c.sessionIds
          .map(id => nodes.get(id))
          // A session named by two plans' AREQ records is shown once, under the first.
          .filter((n): n is SessionNode => !!n && roots.includes(n) && !claimed.has(n.id));
        for (const s of sessions) claimed.add(s.id);
        return {
          id: c.id,
          title: c.title,
          planPath: c.planPath,
          state: c.state,
          completed: c.milestonesCompleted,
          total: c.milestonesTotal,
          ...(c.currentMilestone ? { currentMilestone: c.currentMilestone } : {}),
          sessions,
        };
      });
      return {
        id: i.id,
        title: i.title,
        state: i.state,
        undeliveredAreqs: i.undeliveredAreqs,
        campaigns,
        inbox: campaigns.reduce((n, c) => n + sumInbox(c.sessions), 0),
      };
    });

  const unclaimed = roots.filter(r => !claimed.has(r.id));
  return {
    conversations: {
      active: conversations.filter(c => c.state === 'active').sort(byRecent),
      settled: conversations.filter(c => c.state === 'settled').sort(bySettled),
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
    ...(parent ? { parentId: parent } : {}),
    kind: s.forkedFrom ? 'fork' : 'session',
  };
}

/**
 * A campaign as the task page's milestone progress (one `.milestones.org`
 * file), for `MilestoneProgressBar`: the campaign records carry the counts and
 * the current milestone, not the milestones themselves.
 */
export function campaignAsMilestoneProgress(c: CampaignNode): MilestoneProgressResponse {
  return {
    taskId: '',
    files: [
      {
        path: c.planPath,
        title: c.title,
        status: c.state,
        milestones: [],
        summary: {
          totalMilestones: c.total,
          completedMilestones: c.completed,
          progressPercent: c.total > 0 ? Math.round((c.completed / c.total) * 100) : 0,
          ...(c.currentMilestone ? { currentMilestoneTitle: c.currentMilestone } : {}),
        },
      },
    ],
    pendingFeedback: [],
  };
}

const TASK_LIST_STATUS: Record<string, TaskListItemProps['status']> = {
  running: 'running',
  provisioning: 'provisioning',
  queued: 'queued',
  paused: 'paused',
  pausing: 'paused',
  resuming: 'running',
  stopping: 'stopping',
  // Dormant and resumable, so shown as paused rather than cancelled.
  stopped: 'paused',
  interrupted: 'paused',
  paused_by_budget: 'paused',
  cancelled: 'cancelled',
  completed: 'completed',
  finished: 'completed',
  reclaimed: 'completed',
  failed: 'failed',
};

/** A session's status as the task page's list item shows it. */
export function taskListStatus(status: string): TaskListItemProps['status'] {
  return TASK_LIST_STATUS[status] ?? 'queued';
}
