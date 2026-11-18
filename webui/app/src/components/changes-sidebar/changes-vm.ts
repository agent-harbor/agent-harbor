/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure view-model of the changes sidebar (RS-AREQ9..RS-AREQ14): the tabs, the
 * three AREQ blocks, the scope groups and the tab it opens on. No fetching and
 * no DOM, so every rule is unit-tested without rendering.
 */

import {
  AREQ_STAGE_ORDER,
  type Areq,
  type AreqChangeKind,
  type AreqStage,
  type BranchChanges,
  type FileChange,
  type ReviewRecord,
} from './changes-api';
import type { BranchGrouping, UndeliveredGrouping } from './changes-config';

export type SidebarTabId = 'areqs' | 'spec' | 'tests' | 'implementation' | 'code';

export interface SidebarTab {
  id: SidebarTabId;
  label: string;
}

/** RS-AREQ9: AREQs, Spec Changes, Tests, Implementation Details, Code. */
export function sidebarTabs(options: { keepImplementationDetails: boolean }): SidebarTab[] {
  const tabs: SidebarTab[] = [
    { id: 'areqs', label: 'AREQs' },
    { id: 'spec', label: 'Spec Changes' },
    { id: 'tests', label: 'Tests' },
    { id: 'implementation', label: 'Implementation Details' },
    { id: 'code', label: 'Code' },
  ];
  return options.keepImplementationDetails ? tabs : tabs.filter(t => t.id !== 'implementation');
}

/** Stages of an approved AREQ the operator has not yet seen shipped (FM-AREQ44). */
const UNDELIVERED_STAGES: ReadonlySet<AreqStage> = new Set([
  'approved',
  'planned',
  'implemented',
  'reviewed',
  'merged_into_agents',
  'landed_on_mainline',
]);

export function splitAreqs(all: readonly Areq[]): { needsApproval: Areq[]; undelivered: Areq[] } {
  return {
    needsApproval: all.filter(a => a.stage === 'proposed'),
    undelivered: all.filter(a => UNDELIVERED_STAGES.has(a.stage)),
  };
}

export interface UndeliveredGroup {
  /** The stage, or the initiative name (`''` for AREQs without one). */
  key: string;
  items: Areq[];
}

export function undeliveredGroups(
  items: readonly Areq[],
  by: UndeliveredGrouping,
): UndeliveredGroup[] {
  const groups = new Map<string, Areq[]>();
  for (const item of items) {
    const key = by === 'stage' ? item.stage : (item.initiative ?? '');
    const bucket = groups.get(key);
    if (bucket) bucket.push(item);
    else groups.set(key, [item]);
  }
  const keys = [...groups.keys()];
  if (by === 'stage') {
    keys.sort(
      (a, b) => AREQ_STAGE_ORDER.indexOf(a as AreqStage) - AREQ_STAGE_ORDER.indexOf(b as AreqStage),
    );
  } else {
    // Named initiatives alphabetically, the catch-all last.
    keys.sort((a, b) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b)));
  }
  return keys.map(key => ({ key, items: groups.get(key) ?? [] }));
}

export interface ScopedAreq {
  id: string;
  change: AreqChangeKind;
  path: string;
  /** The ledger's AREQ, when it knows this id. */
  areq?: Areq;
}

/** RS-AREQ9 block 2, "In this scope": the record's AREQ changes joined to the ledger. */
export function areqsInScope(record: ReviewRecord, ledger: readonly Areq[]): ScopedAreq[] {
  // A record names `<NS>-AREQ<n>`; the ledger's key is `<repo>:<ID>`, so join on the entry's id.
  const byId = new Map<string, Areq>();
  for (const a of ledger) if (a.id && !byId.has(a.id)) byId.set(a.id, a);
  return record.areq_changes.map(change => {
    const areq = byId.get(change.id);
    return { id: change.id, change: change.change, path: change.path, ...(areq ? { areq } : {}) };
  });
}

export interface ScopeGroup {
  key: string;
  label: string;
  /** e.g. the repository and the session working on the branch. */
  subtitle: string;
  /** Manager scope only: working, waiting for review, landing. */
  stageLabel?: string;
  record: ReviewRecord;
}

export type ScopeData =
  | { kind: 'manager'; branches: readonly BranchChanges[] }
  | { kind: 'branch'; branch: BranchChanges };

const STAGE_LABELS = {
  working: 'working',
  waiting_for_review: 'waiting for review',
  landing: 'landing',
} as const;

/**
 * RS-AREQ10: the main Manager conversation groups by EVERY active branch the
 * Manager created; a branch session groups per milestone (default) or commit.
 */
export function scopeGroups(data: ScopeData, grouping: BranchGrouping): ScopeGroup[] {
  if (data.kind === 'manager') {
    return data.branches.map(b => ({
      key: b.branch,
      label: b.branch,
      subtitle: [b.repo, b.sessionAlias ?? b.sessionId].filter(Boolean).join(' · '),
      stageLabel: STAGE_LABELS[b.stage],
      record: b.record,
    }));
  }
  const grouped = grouping === 'commit' ? data.branch.byCommit : data.branch.byMilestone;
  if (grouped.length === 0) {
    return [
      {
        key: data.branch.branch,
        label: data.branch.branch,
        subtitle: data.branch.repo,
        record: data.branch.record,
      },
    ];
  }
  return grouped.map(g => ({
    key: g.key,
    label: g.label,
    subtitle: g.kind === 'commit' ? g.key.slice(0, 7) : g.key,
    record: g.record,
  }));
}

export function filesForTab(record: ReviewRecord, tab: SidebarTabId): FileChange[] {
  switch (tab) {
    case 'spec':
      return record.spec_files;
    case 'tests':
      return record.test_files;
    case 'implementation':
      return record.implementation_files;
    case 'code':
      return [
        ...record.spec_files,
        ...record.test_files,
        ...record.implementation_files,
        ...record.other_files,
      ];
    case 'areqs':
      return [];
  }
}

export function tabHasContent(groups: readonly ScopeGroup[], tab: SidebarTabId): boolean {
  return groups.some(g =>
    tab === 'areqs' ? g.record.areq_changes.length > 0 : filesForTab(g.record, tab).length > 0,
  );
}

/**
 * RS-AREQ13: open on what needs the operator, else on the first tab with
 * content. (The "Needs you" strip sits above the tabs, so it is not a tab.)
 */
export function chooseInitialTab(input: {
  needsApproval: number;
  groups: readonly ScopeGroup[];
}): SidebarTabId {
  if (input.needsApproval > 0) return 'areqs';
  const order: SidebarTabId[] = ['areqs', 'spec', 'tests', 'implementation', 'code'];
  return order.find(tab => tabHasContent(input.groups, tab)) ?? 'areqs';
}

/** Compact age of an AREQ in its stage: `3d`, `5h`, `15m`; empty for an unreadable time. */
export function ageInStage(since: string | null | undefined, now: number): string {
  if (!since) return '';
  const ms = now - Date.parse(since);
  if (!Number.isFinite(ms) || ms < 0) return '';
  const minutes = Math.floor(ms / 60_000);
  if (minutes >= 60 * 24) return `${Math.floor(minutes / (60 * 24))}d`;
  if (minutes >= 60) return `${Math.floor(minutes / 60)}h`;
  return `${minutes}m`;
}

export function stageLabel(stage: AreqStage): string {
  return stage.replace(/_/g, ' ');
}
