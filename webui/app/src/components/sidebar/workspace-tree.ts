/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure reads of the workspace tree (`pages/home/home-tree.ts`) for the left
 * sidebar: how many sessions under a row are still active (the row's count
 * pill), the session forest flattened with its depths (the indented tree a pill
 * opens), whether a forest holds a session (the highlight of the selection's
 * collapsed ancestors), and the plans the progress popup draws from the tree's
 * own records, the record a session card draws, and a session row after a
 * lifecycle change. No framework imports beyond the l10n runtime that names the
 * placeholder milestones and deliverables.
 */

import type {
  MilestoneProgressResponse,
  Session,
  SessionLifecycleEvent,
} from '@agent-harbor/rest-client';

import {
  sumPlanProgress,
  type Milestone,
  type PlanProgress,
} from '@agent-harbor/webui-shared/viewmodel/milestone-vm';
import { sessionHandleDisplay } from '@agent-harbor/webui-shared/lib/session-handle';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { SessionInfo } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import {
  isFinished,
  type CampaignNode,
  type InitiativeNode,
  type SessionNode,
} from '../../pages/home/home-tree';
import type { TreeSession } from '../../pages/home/types';

/** The sessions of a forest with their depth below it, parents before their children. */
export function flattenSessions(
  nodes: readonly SessionNode[],
  depth = 0,
): { node: SessionNode; depth: number }[] {
  return nodes.flatMap(node => [{ node, depth }, ...flattenSessions(node.children, depth + 1)]);
}

/** The sessions of a forest that are not finished, in tree order. */
export function activeSessions(nodes: readonly SessionNode[]): SessionNode[] {
  return flattenSessions(nodes)
    .map(entry => entry.node)
    .filter(node => !isFinished(node.status));
}

/** How many sessions a forest holds, at every depth (a row's sub-session count). */
export function countSessions(nodes: readonly SessionNode[]): number {
  return flattenSessions(nodes).length;
}

/** Whether `id` is a session of the forest. */
export function forestHas(nodes: readonly SessionNode[], id: string | undefined): boolean {
  if (!id) return false;
  return nodes.some(node => node.id === id || forestHas(node.children, id));
}

/** Every session of a branch's row: its campaigns' and its own. */
export function initiativeSessions(initiative: InitiativeNode): SessionNode[] {
  return [
    ...initiative.campaigns.flatMap(campaign => campaign.sessions),
    ...(initiative.sessions ?? []),
  ];
}

/** The progress a session reports (`null`: none, or a plan of no milestones). */
export function sessionProgress(node: Pick<SessionNode, 'progress'>): PlanProgress | null {
  const p = node.progress;
  if (!p || p.total <= 0) return null;
  return {
    milestones: { done: p.completed, total: p.total },
    ...(p.deliverables && p.deliverables.total > 0 ? { deliverables: p.deliverables } : {}),
  };
}

/** A campaign's progress from its record in the tree. */
export function campaignProgress(campaign: CampaignNode): PlanProgress {
  return {
    milestones: { done: campaign.completed, total: campaign.total },
    ...(campaign.deliverables && campaign.deliverables.total > 0
      ? { deliverables: campaign.deliverables }
      : {}),
  };
}

/**
 * A branch's progress over its campaigns (`sumPlanProgress`: deliverables
 * when every campaign's record has them, else milestones); `null` without one.
 */
export function initiativeProgress(initiative: InitiativeNode): PlanProgress | null {
  return sumPlanProgress(initiative.campaigns.map(campaignProgress));
}

/**
 * The progress of a plan-less branch's sessions, summed over those that report
 * one (`null`: none does, and the row draws no pie).
 */
export function sessionsProgress(nodes: readonly SessionNode[]): PlanProgress | null {
  return sumPlanProgress(
    flattenSessions(nodes)
      .map(entry => sessionProgress(entry.node))
      .filter((p): p is PlanProgress => p !== null),
  );
}

/** The forest as the progress popup's session graph draws it. */
export function sessionInfos(nodes: readonly SessionNode[]): SessionInfo[] {
  return flattenSessions(nodes).map(({ node, depth }) => ({
    id: node.id,
    name: node.title,
    parentIds: node.parentId ? [node.parentId] : [],
    depth,
    status: node.status,
    hasChildren: node.children.length > 0,
  }));
}

/** What the progress popup draws: the milestones and the one under way. */
export interface ProgressPlan {
  milestones: Milestone[];
  /** The id of the milestone under way, among `milestones`. */
  currentMilestone?: string;
  /**
   * The overall progress, for a plan known by its counts (whose `milestones`
   * list no deliverables, or list campaigns); absent: from `milestones`.
   */
  progress?: PlanProgress;
}

/**
 * A plan known only by its counts (a campaign's record, a session's progress):
 * `completed` done milestones, then the one under way (named when the record
 * names it), then the planned rest.
 */
export function planFromCounts(input: {
  completed: number;
  total: number;
  deliverables?: { done: number; total: number } | undefined;
  running: boolean;
  current?: string | undefined;
}): ProgressPlan {
  const milestones = Array.from({ length: Math.max(0, input.total) }, (_, index): Milestone => {
    const id = `m${index + 1}`;
    const isCurrent = index === input.completed;
    const number = index + 1;
    return {
      id,
      title:
        isCurrent && input.current
          ? input.current
          : format(
              t({
                comment:
                  'Placeholder title of a milestone known only by its count; number is its 1-based position',
              })`Milestone ${number}`,
            ),
      status:
        index < input.completed
          ? 'completed'
          : isCurrent && input.running
            ? 'in_progress'
            : 'planned',
      deliverables: [],
    };
  });
  const current = milestones[input.completed];
  return {
    milestones,
    ...(current && input.running ? { currentMilestone: current.id } : {}),
    progress: {
      milestones: { done: input.completed, total: input.total },
      ...(input.deliverables && input.deliverables.total > 0
        ? { deliverables: input.deliverables }
        : {}),
    },
  };
}

/** A campaign's plan from its record in the tree. */
export function campaignPlan(campaign: CampaignNode): ProgressPlan {
  return planFromCounts({
    completed: campaign.completed,
    total: campaign.total,
    deliverables: campaign.deliverables,
    running: campaign.state === 'running',
    current: campaign.currentMilestone,
  });
}

/**
 * An initiative's plan: one milestone per campaign, with the campaign's counts
 * (its milestones and deliverables, which its record counts but does not list)
 * and the milestone under way.
 */
export function initiativePlan(initiative: InitiativeNode): ProgressPlan {
  const milestones = initiative.campaigns.map(
    (campaign): Milestone => ({
      id: campaign.id,
      title: campaign.title,
      status:
        campaign.total > 0 && campaign.completed >= campaign.total
          ? 'completed'
          : campaign.state === 'running'
            ? 'in_progress'
            : 'planned',
      deliverables: [],
      progress: campaignProgress(campaign),
      ...(campaign.currentMilestone && campaign.completed < campaign.total
        ? { current: campaign.currentMilestone }
        : {}),
    }),
  );
  const current = initiative.campaigns.find(campaign => campaign.state === 'running');
  const progress = initiativeProgress(initiative);
  return {
    milestones,
    ...(current ? { currentMilestone: current.id } : {}),
    ...(progress ? { progress } : {}),
  };
}

const MILESTONE_STATUSES: readonly Milestone['status'][] = [
  'planned',
  'in_progress',
  'completed',
  'blocked',
];

/**
 * The plan of `GET /api/v1/tasks/{id}/milestones`: the file whose path ends with
 * `planPath` when one is named, else the first. The API sends deliverable counts
 * only, so each deliverable is numbered.
 */
export function planFromMilestonesResponse(
  response: MilestoneProgressResponse | null | undefined,
  planPath?: string,
): ProgressPlan | null {
  const files = response?.files ?? [];
  const file = (planPath ? files.find(f => f.path.endsWith(planPath)) : undefined) ?? files[0];
  if (!file || (planPath && !file.path.endsWith(planPath))) return null;
  return {
    milestones: file.milestones.map(milestone => ({
      id: milestone.id,
      title: milestone.title,
      status: MILESTONE_STATUSES.includes(milestone.status as Milestone['status'])
        ? (milestone.status as Milestone['status'])
        : 'planned',
      deliverables: Array.from({ length: milestone.deliverables.total }, (_, index) => {
        const number = index + 1;
        const total = milestone.deliverables.total;
        return {
          text: format(
            t({
              comment:
                'Placeholder text of a deliverable the API only counts; number is its 1-based position, total the count',
            })`Deliverable ${number} of ${total}`,
          ),
          done: index < milestone.deliverables.done,
        };
      }),
    })),
    ...(file.currentMilestone ? { currentMilestone: file.currentMilestone } : {}),
  };
}

/**
 * The record the dashboard's session card draws for a tree session: the REST
 * record the tree was read from, else one built from the tree's own fields (a
 * fixture session), with nothing invented beyond its id, title, status and agent.
 */
export function sessionCardRecord(node: {
  id: string;
  title: string;
  status: string;
  agent?: string;
  inbox?: number;
  record?: Session;
}): Session {
  if (node.record) return node.record;
  return {
    id: node.id,
    status: node.status as Session['status'],
    prompt: node.title,
    createdAt: '',
    updatedAt: '',
    ...(node.agent ? { agent: { type: node.agent, version: '' } } : {}),
    ...(node.inbox ? { awaiting_input: true } : {}),
    recent_events: [],
  } as unknown as Session;
}

/**
 * A session row after one lifecycle change (OBS-M16): its status, its last
 * activity and its card's record follow the change; so does its handle when
 * the frame carries one (a rename is published as a change with the status
 * unchanged, SH-AREQ8 and WSID-AREQ1), and a frame without one keeps the
 * handle the row has. The title, parent, branch and the rest stay as read. A
 * change that moves none of these (an executor change replayed) returns the
 * same row, so nothing redraws.
 */
export function applyLifecycleChange(row: TreeSession, event: SessionLifecycleEvent): TreeSession {
  const lastActivityAt = event.updatedAt ?? event.endedAt ?? event.at;
  const handle = sessionHandleDisplay(event);
  const handleMoved =
    handle !== undefined &&
    (row.handle?.text !== handle.text || row.handle.superseded !== handle.superseded);
  if (
    !handleMoved &&
    row.status === event.status &&
    (!lastActivityAt || row.lastActivityAt === lastActivityAt)
  )
    return row;
  const record = row.record
    ? {
        ...row.record,
        status: event.status,
        ...(event.updatedAt ? { updatedAt: event.updatedAt } : {}),
        ...(event.endedAt ? { ended_at: event.endedAt } : {}),
        ...(handleMoved ? { handle: event.handle } : {}),
      }
    : undefined;
  return {
    ...row,
    status: event.status,
    ...(lastActivityAt ? { lastActivityAt } : {}),
    ...(handleMoved ? { handle } : {}),
    ...(record ? { record } : {}),
  };
}
