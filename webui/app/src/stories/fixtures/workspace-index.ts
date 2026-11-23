/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's stand-in data for stories and tests
 * (specs/Workspace-Index.md): `workspace-index.generated.json`, which
 * `scripts/generate-workspace-index-fixture.ts` computes from this repository's
 * own `issues/`, `specs/` and `milestones/` (and the platform submodule's), and
 * the page's services over it.
 */

import type {
  WorkspaceAreqDetail,
  WorkspaceIndexSummary,
  WorkspaceIssueDetail,
} from '@agent-harbor/rest-client';

import generated from './workspace-index.generated.json';
import type { WorkspaceIndexServices } from '../../pages/workspace-index/services';

export interface GeneratedWorkspaceIndex {
  id: string;
  /** Counts over the whole checkout. */
  summary: WorkspaceIndexSummary;
  /** A sample of the issues and AREQs, every status represented, with their details. */
  issues: WorkspaceIssueDetail[];
  areqs: WorkspaceAreqDetail[];
}

export const GENERATED_WORKSPACE_INDEXES = generated as unknown as GeneratedWorkspaceIndex[];

/** This repository's index (`ws-agent-harbor`). */
export const AGENT_HARBOR_INDEX = GENERATED_WORKSPACE_INDEXES.find(
  w => w.id === 'ws-agent-harbor',
)!;

/** The platform submodule's index (`ws-platform`): no org issues and no AREQ cards. */
export const PLATFORM_INDEX = GENERATED_WORKSPACE_INDEXES.find(w => w.id === 'ws-platform');

export function generatedIndex(workspaceId: string): GeneratedWorkspaceIndex | undefined {
  return GENERATED_WORKSPACE_INDEXES.find(w => w.id === workspaceId);
}

/** The summary the switcher row shows; `null` (no counters) for a workspace with no stand-in. */
export async function standInIndexSummary(
  workspaceId: string,
): Promise<WorkspaceIndexSummary | null> {
  return generatedIndex(workspaceId)?.summary ?? null;
}

const notHosted = (workspaceId: string) =>
  new Error(`workspace ${workspaceId} is not hosted by this server`);

/** The page's API over the generated data; a workspace without data answers like a 409. */
export function standInWorkspaceIndexApi(): WorkspaceIndexServices['api'] {
  const index = (id: string) => {
    const found = generatedIndex(id);
    if (!found) throw notHosted(id);
    return found;
  };
  return {
    listIssues: async id => {
      const { summary, issues } = index(id);
      return {
        revision: summary.revision,
        computedAt: summary.computedAt,
        items: issues.map(({ text: _text, truncated: _truncated, ...issue }) => issue),
        truncated: false,
      };
    },
    getIssue: async (id, name) => {
      const issue = index(id).issues.find(i => i.name === name);
      if (!issue) throw new Error(`no issue ${name}`);
      return issue;
    },
    listAreqs: async id => {
      const { summary, areqs } = index(id);
      return {
        revision: summary.revision,
        computedAt: summary.computedAt,
        items: areqs.map(({ text: _text, section: _section, ...areq }) => areq),
        truncated: false,
        evidenceComplete: summary.areqs.evidenceComplete,
      };
    },
    getAreq: async (id, areqId) => {
      const areq = index(id).areqs.find(a => a.id === areqId);
      if (!areq) throw new Error(`no AREQ ${areqId}`);
      return areq;
    },
  };
}
