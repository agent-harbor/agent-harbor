/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure reads of the workspace tree (`pages/home/home-tree.ts`) for the left
 * sidebar: how many sessions under a row are still active (the row's count
 * pill), the session forest flattened with its depths (the indented tree a pill
 * opens), whether a forest holds a session (the highlight of the selection's
 * collapsed ancestors), and the plans the progress popup draws from the tree's
 * own records, and the record a session card draws. No framework imports.
 */

import type { MilestoneProgressResponse, Session } from '@agent-harbor/rest-client';

import type { Milestone } from '../../viewmodel/milestone-vm';
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm';
import {
  isFinished,
  type CampaignNode,
  type InitiativeNode,
  type SessionNode,
} from '../../pages/home/home-tree';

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

/**
 * The progress of a plan-less branch's sessions, summed over those that report
 * one (`null`: none does, and the row draws no pie).
 */
export function sessionsProgress(
  nodes: readonly SessionNode[],
): { completed: number; total: number } | null {
  const reporting = flattenSessions(nodes)
    .map(entry => entry.node.progress)
    .filter((p): p is { completed: number; total: number } => !!p && p.total > 0);
  if (reporting.length === 0) return null;
  return reporting.reduce(
    (sum, p) => ({ completed: sum.completed + p.completed, total: sum.total + p.total }),
    { completed: 0, total: 0 },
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
}

/**
 * A plan known only by its counts (a campaign's record, a session's progress):
 * `completed` done milestones, then the one under way (named when the record
 * names it), then the planned rest.
 */
export function planFromCounts(input: {
  completed: number;
  total: number;
  running: boolean;
  current?: string | undefined;
}): ProgressPlan {
  const milestones = Array.from({ length: Math.max(0, input.total) }, (_, index): Milestone => {
    const id = `m${index + 1}`;
    const isCurrent = index === input.completed;
    return {
      id,
      title: isCurrent && input.current ? input.current : `Milestone ${index + 1}`,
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
  return { milestones, ...(current && input.running ? { currentMilestone: current.id } : {}) };
}

/** A campaign's plan from its record in the tree. */
export function campaignPlan(campaign: CampaignNode): ProgressPlan {
  return planFromCounts({
    completed: campaign.completed,
    total: campaign.total,
    running: campaign.state === 'running',
    current: campaign.currentMilestone,
  });
}

/** An initiative's plan: one milestone per campaign, its deliverables the campaign's milestones. */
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
      deliverables: Array.from({ length: campaign.total }, (_, index) => ({
        text:
          index === campaign.completed && campaign.currentMilestone
            ? campaign.currentMilestone
            : `Milestone ${index + 1} of ${campaign.total}`,
        done: index < campaign.completed,
      })),
    }),
  );
  const current = initiative.campaigns.find(campaign => campaign.state === 'running');
  return { milestones, ...(current ? { currentMilestone: current.id } : {}) };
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
      deliverables: Array.from({ length: milestone.deliverables.total }, (_, index) => ({
        text: `Deliverable ${index + 1} of ${milestone.deliverables.total}`,
        done: index < milestone.deliverables.done,
      })),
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
