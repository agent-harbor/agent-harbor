/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's left tree (specs/WebUI-PRD.md, WHOME-AREQ2): Manager
 * conversations (active newest first, then settled); the active branches; and
 * the finished sessions ("History"). Computed from records alone, with no LLM
 * call (FM-AREQ11).
 *
 * Active branches (the operator, 2026-11-18): every live session goes under
 * its workspace branch (its repository and `vcs.branch`). A branch that has
 * plans (initiatives, whose campaigns carry `branch`) is ONE row: the plans'
 * title, the branch name, one progress indicator per campaign, each
 * expandable to the campaign's sessions and their sub-sessions, forks and
 * observed sub-agents (FM-AREQ20), and the branch's other sessions. A branch
 * with sessions and no plan is titled by its name. A session with no known
 * branch goes under its working directory ("~/ah (no branch)").
 *
 * The rows' order follows the inbox (the operator, 2026-11-19: "The ordering
 * should roughly follow the inbox priorities if possible"): the most urgent
 * inbox priority of a session waiting under the row (the effective priority
 * that orders `GET /api/v1/inbox` and the InboxContext), then the number of
 * sessions waiting, then the branch's name, a stable key, never the latest
 * activity ("I don't want constant fights between which branch has the latest
 * activity"). {@link calmBranchOrder} keeps that order calm between reads.
 */

import type { Session, SessionPriority } from '@agent-harbor/rest-client';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { sessionHandleDisplay } from '@agent-harbor/webui-shared/lib/session-handle';

import type { TaskListItemProps } from '@agent-harbor/webui-shared/components/task-details/TaskListItem';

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
  /** Milestones completed and in all. */
  completed: number;
  total: number;
  /** Deliverables checked and in all, when the record has them. */
  deliverables?: { done: number; total: number };
  currentMilestone?: string;
  sessions: SessionNode[];
}

/**
 * One row of the Active branches group: a branch with its plans (an
 * initiative, or the initiatives sharing the branch) and its live sessions; a
 * branch with sessions and no plan; or the sessions of a working directory
 * with no known branch. The name stays `InitiativeNode`, the REST type's.
 */
export interface InitiativeNode {
  id: string;
  title: string;
  state: Initiative['state'];
  /** Undelivered AREQs whose record names it. */
  undeliveredAreqs: number;
  campaigns: CampaignNode[];
  /** Sessions waiting on the operator anywhere under it. */
  inbox: number;
  /**
   * `plan`: a branch with plans (the default); `branch`: a branch with
   * sessions and no plan; `workdir`: sessions with no known branch.
   */
  kind?: 'plan' | 'branch' | 'workdir';
  /** The workspace branch, when known (the second, muted line of a plan's row). */
  branch?: string;
  /** The branch's repository name, when known. */
  repo?: string;
  /**
   * The branch as the row names it: `branch (repo)` when another row has a
   * branch of the same name in another repository, else absent (the name alone).
   */
  branchLabel?: string;
  /** The branch's live sessions no campaign names (absent: none). */
  sessions?: SessionNode[];
  /** The most recent activity of a session under it (ISO 8601; absent: none known). */
  lastActivityAt?: string;
  /**
   * The most urgent inbox priority of a session waiting under it (absent:
   * none waits): what orders the rows.
   */
  inboxPriority?: SessionPriority;
  /** How many sessions under it wait on the operator (inbox items). */
  waiting?: number;
}

export interface HomeTree {
  conversations: { active: ConversationNode[]; settled: ConversationNode[] };
  /** The Active branches group. */
  initiatives: InitiativeNode[];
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

/** A forest's sessions, depth first. */
function flatten(nodes: SessionNode[]): SessionNode[] {
  return nodes.flatMap(n => [n, ...flatten(n.children)]);
}

function sumInbox(nodes: SessionNode[]): number {
  return nodes.reduce((n, s) => n + s.inbox + sumInbox(s.children), 0);
}

/** The latest `lastActivityAt` of a forest ('' when none is known). */
export function latestActivity(nodes: SessionNode[]): string {
  return nodes.reduce((latest, s) => {
    const own = s.lastActivityAt ?? '';
    const below = latestActivity(s.children);
    const best = own > below ? own : below;
    return best > latest ? best : latest;
  }, '');
}

/** A repository's name, whether a URL (`https://…/agent-harbor.git`) or a plan's `repo`. */
export function repoName(repo: string | null | undefined): string {
  if (!repo) return '';
  const last = repo.replace(/\/+$/, '').split(/[/:]/).pop() ?? '';
  return last.replace(/\.git$/, '');
}

/** A working directory as the sidebar names it: the home directory as `~`. */
export function workdirLabel(dir: string | undefined): string {
  if (!dir) return format(t`Unknown directory`);
  return dir.replace(/^\/(?:home|Users)\/[^/]+(?=\/|$)/, '~');
}

/** A row of sessions in a directory with no branch: "~/ah (no branch)". */
function noBranchTitle(dir: string): string {
  return format(
    t({
      comment: 'dir: a working directory, e.g. ~/ah; its sessions have no branch',
    })`${dir} (no branch)`,
  );
}

/**
 * A session's title when its prompt is empty: its agent, its host, its short
 * id ("claude on build-host · 1a2b3c4d").
 */
function sessionFallbackTitle(
  agentType: string | undefined,
  host: string | undefined,
  shortId: string,
): string {
  const agent = agentType ?? format(t({ comment: 'A session whose agent is unknown' })`session`);
  return host
    ? format(
        t({
          comment:
            'agent: the agent’s type, e.g. claude; host: a machine’s name; shortId: a session id',
        })`${agent} on ${host} · ${shortId}`,
      )
    : format(
        t({
          comment: 'agent: the agent’s type, e.g. claude; shortId: a session id',
        })`${agent} · ${shortId}`,
      );
}

/** The branch an initiative's campaigns agree on (`null`: none, or they disagree). */
function initiativeBranch(i: Initiative): { repo: string; branch: string } | null {
  const branches = new Set(i.campaigns.map(c => c.branch ?? ''));
  const repos = new Set(i.campaigns.map(c => repoName(c.repo)));
  const [branch] = [...branches];
  if (branches.size !== 1 || !branch) return null;
  return { repo: repos.size === 1 ? [...repos][0]! : '', branch };
}

/** Whether a session's branch is a plan's: the same branch, and the same repository when both name one. */
const sameBranch = (a: { repo: string; branch: string }, b: { repo: string; branch: string }) =>
  a.branch === b.branch && (!a.repo || !b.repo || a.repo === b.repo);

/** The inbox's levels, most urgent first; a row with none waiting comes after them all. */
const PRIORITY_RANK: Record<SessionPriority, number> = { urgent: 0, high: 1, normal: 2, low: 3 };

/** A row's priority class: its inbox priority's rank, or 4 when nothing waits under it. */
export function branchPriorityClass(row: Pick<InitiativeNode, 'inboxPriority'>): number {
  return row.inboxPriority ? PRIORITY_RANK[row.inboxPriority] : 4;
}

/** The name a row sorts by: its branch as shown, else its title. */
const branchSortName = (row: InitiativeNode) => row.branchLabel ?? row.branch ?? row.title;

/**
 * The Active branches' order: the inbox priority class, then the number of
 * sessions waiting (more first), then branches before working directories,
 * then the branch's name.
 */
export function compareBranchRows(a: InitiativeNode, b: InitiativeNode): number {
  return (
    branchPriorityClass(a) - branchPriorityClass(b) ||
    (b.waiting ?? 0) - (a.waiting ?? 0) ||
    // Branches before the working directories with no known branch.
    Number(a.kind === 'workdir') - Number(b.kind === 'workdir') ||
    branchSortName(a).localeCompare(branchSortName(b)) ||
    a.id.localeCompare(b.id)
  );
}

/** How long the Active branches keep their order while no row's priority class changes. */
export const BRANCH_RESORT_MS = 60_000;

/** What {@link calmBranchOrder} remembers between two builds of the tree. */
export interface BranchOrderState {
  /** The rows' ids, in the order shown. */
  order: string[];
  /** When the rows were last sorted (ms). */
  sortedAt: number;
  /** Each row's priority class when last seen. */
  classes: ReadonlyMap<string, number>;
}

/**
 * The order to show `rows` (sorted by {@link compareBranchRows}) in, calmly
 * (the operator, 2026-11-19: "The reordering of branch rows should be slow"):
 * the previous order is kept until {@link BRANCH_RESORT_MS} have passed since
 * the last sort, or a row's priority class changes (a session starts waiting,
 * or its priority changes), and only then re-sorted. Meanwhile a new row goes
 * in at its sorted place among the kept ones, and a row that is gone leaves.
 * Pure: `previous` is the last call's state.
 */
export function calmBranchOrder(
  rows: readonly InitiativeNode[],
  previous: BranchOrderState | null,
  now: number,
): { rows: InitiativeNode[]; state: BranchOrderState } {
  const sorted = [...rows].sort(compareBranchRows);
  const classes = new Map(rows.map(r => [r.id, branchPriorityClass(r)]));
  const classChanged =
    previous !== null &&
    rows.some(r => {
      const before = previous.classes.get(r.id);
      return before !== undefined && before !== classes.get(r.id);
    });
  let order: string[];
  let sortedAt: number;
  if (previous === null || classChanged || now - previous.sortedAt >= BRANCH_RESORT_MS) {
    order = sorted.map(r => r.id);
    sortedAt = now;
  } else {
    const present = new Set(rows.map(r => r.id));
    order = previous.order.filter(id => present.has(id));
    const kept = new Set(order);
    const rank = new Map(sorted.map((r, i) => [r.id, i]));
    for (const row of sorted) {
      if (kept.has(row.id)) continue;
      // Before the first kept row that sorts after it.
      const at = order.findIndex(id => rank.get(id)! > rank.get(row.id)!);
      order.splice(at < 0 ? order.length : at, 0, row.id);
      kept.add(row.id);
    }
    sortedAt = previous.sortedAt;
  }
  const byId = new Map(rows.map(r => [r.id, r]));
  return {
    rows: order.map(id => byId.get(id)!),
    state: { order, sortedAt, classes },
  };
}

export function buildHomeTree(input: {
  conversations: ConversationSummary[];
  initiatives: Initiative[];
  sessions: TreeSession[];
  /**
   * The inbox priority (the effective one, which orders the inbox) of a
   * session waiting on the operator; absent or `undefined`: a session whose
   * badge counts waiting requests is taken at `normal`.
   */
  inboxPriority?: (sessionId: string) => SessionPriority | undefined;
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
  const plans = input.initiatives
    .filter(i => i.state !== 'completed')
    .map(i => {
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
          ...(c.deliverablesTotal !== undefined && c.deliverablesTotal > 0
            ? {
                deliverables: {
                  done: c.deliverablesCompleted ?? 0,
                  total: c.deliverablesTotal,
                },
              }
            : {}),
          ...(c.currentMilestone ? { currentMilestone: c.currentMilestone } : {}),
          sessions,
        };
      });
      return { initiative: i, campaigns, where: initiativeBranch(i) };
    });

  // One row per branch: the initiatives sharing a branch are merged into one.
  const rows: InitiativeNode[] = [];
  const planRows: { where: { repo: string; branch: string }; node: InitiativeNode }[] = [];
  for (const { initiative: i, campaigns, where } of plans) {
    const shared = where ? planRows.find(r => sameBranch(r.where, where)) : undefined;
    if (shared) {
      const node = shared.node;
      node.title = `${node.title} · ${i.title}`;
      node.campaigns.push(...campaigns);
      node.undeliveredAreqs += i.undeliveredAreqs;
      if (i.state === 'running') node.state = 'running';
      continue;
    }
    const node: InitiativeNode = {
      id: i.id,
      title: i.title,
      state: i.state,
      undeliveredAreqs: i.undeliveredAreqs,
      campaigns,
      inbox: 0,
      kind: 'plan',
      ...(where ? { branch: where.branch } : {}),
      ...(where?.repo ? { repo: where.repo } : {}),
    };
    rows.push(node);
    if (where) planRows.push({ where, node });
  }

  // The live sessions no campaign names go under their branch: a plan's row,
  // else a row of their own per branch, else one per working directory.
  const loose = new Map<string, InitiativeNode>();
  const history: SessionNode[] = [];
  for (const root of roots) {
    if (claimed.has(root.id)) continue;
    if (isFinished(root.status)) {
      history.push(root);
      continue;
    }
    const where = root.branch ? { repo: repoName(root.repo), branch: root.branch } : null;
    const plan = where ? planRows.find(r => sameBranch(r.where, where))?.node : undefined;
    if (plan) {
      (plan.sessions ??= []).push(root);
      continue;
    }
    const key = where ? `branch\0${where.repo}\0${where.branch}` : `dir\0${root.workdir ?? ''}`;
    let row = loose.get(key);
    if (!row) {
      row = where
        ? {
            id: `branch:${where.repo ? `${where.repo}:` : ''}${where.branch}`,
            title: where.branch,
            state: 'running',
            undeliveredAreqs: 0,
            campaigns: [],
            inbox: 0,
            kind: 'branch',
            branch: where.branch,
            ...(where.repo ? { repo: where.repo } : {}),
            sessions: [],
          }
        : {
            id: `workdir:${root.workdir ?? ''}`,
            title: noBranchTitle(workdirLabel(root.workdir)),
            state: 'running',
            undeliveredAreqs: 0,
            campaigns: [],
            inbox: 0,
            kind: 'workdir',
            sessions: [],
          };
      loose.set(key, row);
    }
    row.sessions!.push(root);
  }
  rows.push(...loose.values());

  // The same branch name in two repositories: each row names its repository.
  const branchRows = new Map<string, number>();
  for (const row of rows) {
    if (row.branch) branchRows.set(row.branch, (branchRows.get(row.branch) ?? 0) + 1);
  }
  for (const row of rows) {
    if (!row.branch || !row.repo || (branchRows.get(row.branch) ?? 0) < 2) continue;
    row.branchLabel = `${row.branch} (${row.repo})`;
    if (row.kind === 'branch') row.title = row.branchLabel;
  }

  for (const row of rows) {
    const forests = [...row.campaigns.map(c => c.sessions), row.sessions ?? []];
    row.inbox = forests.reduce((n, f) => n + sumInbox(f), 0);
    const latest = forests.reduce((l, f) => {
      const a = latestActivity(f);
      return a > l ? a : l;
    }, '');
    if (latest) row.lastActivityAt = latest;
    // The sessions waiting under it, and the most urgent of their inbox priorities.
    let waiting = 0;
    let best: SessionPriority | undefined;
    for (const session of forests.flatMap(f => flatten(f))) {
      const level = input.inboxPriority?.(session.id) ?? (session.inbox > 0 ? 'normal' : undefined);
      if (!level) continue;
      waiting += 1;
      if (!best || PRIORITY_RANK[level] < PRIORITY_RANK[best]) best = level;
    }
    row.waiting = waiting;
    if (best) row.inboxPriority = best;
  }
  const initiatives = [...rows].sort(compareBranchRows);

  return {
    conversations: {
      active: conversations.filter(c => c.state === 'active').sort(byRecent),
      settled: conversations.filter(c => c.state === 'settled').sort(bySettled),
    },
    initiatives,
    history,
  };
}

/** One REST session as a tree node. */
export function sessionToTreeSession(s: Session): TreeSession {
  const host = s.workspace?.host;
  const fallback = sessionFallbackTitle(s.agent?.type, host, s.id.slice(0, 8));
  const title = (s.prompt ?? '').split('\n')[0]!.trim() || fallback;
  const parent = s.parentSessionIds?.[0];
  const handle = sessionHandleDisplay(s);
  const branch = s.vcs?.branch || undefined;
  const repo = s.vcs?.repo_url || undefined;
  const workdir = s.workspace?.mountPath || s.workspace?.host || undefined;
  const lastActivityAt = s.updatedAt || s.createdAt || undefined;
  return {
    id: s.id,
    title,
    status: s.status,
    inbox: s.awaiting_input ? 1 : 0,
    ...(s.agent?.type ? { agent: s.agent.type } : {}),
    ...(parent ? { parentId: parent } : {}),
    ...(handle ? { handle } : {}),
    ...(branch ? { branch } : {}),
    ...(repo ? { repo } : {}),
    ...(workdir ? { workdir } : {}),
    ...(lastActivityAt ? { lastActivityAt } : {}),
    kind: s.forkedFrom ? 'fork' : 'session',
    record: s,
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
