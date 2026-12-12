/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure view-model of the changes sidebar (RS-AREQ9..RS-AREQ14): the tabs, the
 * three AREQ blocks, the scope groups and the tab it opens on. No fetching and
 * no DOM, so every rule is unit-tested without rendering.
 *
 * Labels are formatted in the current locale (specs/Localization.md § WebUI);
 * the filter language's values (`status:waiting for review`) and the text sent
 * to the Manager stay English (§ Never-localized outputs).
 */

import type { CommentDestination } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  AREQ_STAGE_ORDER,
  type Areq,
  type AreqChangeKind,
  type AreqStage,
  type BranchChanges,
  type FileChange,
  type MilestoneReview,
  type ReviewRecord,
} from './changes-api';
import type { BranchGrouping, UndeliveredGrouping } from './changes-config';
import {
  clauseAdmits,
  isEmptyChangesQuery,
  parseChangesQuery,
  queryAdmits,
  wordsMatch,
  type FilterableItem,
} from './changes-query';

export type SidebarTabId = 'areqs' | 'spec' | 'tests' | 'implementation' | 'code';

export interface SidebarTab {
  id: SidebarTabId;
  label: string;
  /** The label where the five full ones do not fit on one row (RSB-3). */
  short: string;
}

/**
 * RS-AREQ9's categories, with the operator's short labels and order
 * (2026-11-19: "AReqs, Specs, Implementation Details, Tests, Code"; the
 * first renamed "Requirements" the same day).
 */
export function sidebarTabs(options: { keepImplementationDetails: boolean }): SidebarTab[] {
  const specs = format(t({ ctx: 'changes tab' })`Specs`);
  const tests = format(t({ ctx: 'changes tab' })`Tests`);
  const code = format(t({ ctx: 'changes tab' })`Code`);
  const tabs: SidebarTab[] = [
    {
      id: 'areqs',
      label: format(t({ ctx: 'changes tab' })`Requirements`),
      short: format(t({ ctx: 'changes tab, short', comment: 'short for Requirements' })`Reqs`),
    },
    { id: 'spec', label: specs, short: specs },
    {
      id: 'implementation',
      label: format(t({ ctx: 'changes tab' })`Implementation Details`),
      short: format(
        t({ ctx: 'changes tab, short', comment: 'short for Implementation Details' })`Impl.`,
      ),
    },
    { id: 'tests', label: tests, short: tests },
    { id: 'code', label: code, short: code },
  ];
  return options.keepImplementationDetails ? tabs : tabs.filter(tab => tab.id !== 'implementation');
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

/** The AREQ's active branch; older ledgers still send `initiative`. */
export function areqActiveBranch(a: Pick<Areq, 'activeBranch' | 'initiative'>): string | null {
  return a.activeBranch ?? a.initiative ?? null;
}

export function undeliveredGroups(
  items: readonly Areq[],
  by: UndeliveredGrouping,
): UndeliveredGroup[] {
  const groups = new Map<string, Areq[]>();
  for (const item of items) {
    const key = by === 'stage' ? item.stage : (areqActiveBranch(item) ?? '');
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
  /** The branch the group is part of (the Specs tab opens its documents from it). */
  branch?: BranchChanges;
}

export type ScopeData =
  | { kind: 'manager'; branches: readonly BranchChanges[] }
  | { kind: 'branch'; branch: BranchChanges };

/** A branch stage as a filter value and a status tone's key: English in every locale. */
const STAGE_LABELS = {
  working: 'working',
  waiting_for_review: 'waiting for review',
  landing: 'landing',
} as const;

/** A scope group's stage label ({@link STAGE_LABELS}) as the person reads it. */
export function scopeStageText(label: string): string {
  switch (label) {
    case STAGE_LABELS.working:
      return format(t({ ctx: 'branch stage' })`working`);
    case STAGE_LABELS.waiting_for_review:
      return format(t({ ctx: 'branch stage' })`waiting for review`);
    case STAGE_LABELS.landing:
      return format(t({ ctx: 'branch stage' })`landing`);
    default:
      return label;
  }
}

/** An AREQ change kind as its chip's word. */
export function changeKindLabel(kind: AreqChangeKind): string {
  switch (kind) {
    case 'added':
      return format(t({ ctx: 'AREQ change' })`added`);
    case 'modified':
      return format(t({ ctx: 'AREQ change' })`modified`);
    case 'removed':
      return format(t({ ctx: 'AREQ change' })`removed`);
  }
}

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
      branch: b,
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
        branch: data.branch,
      },
    ];
  }
  return grouped.map(g => ({
    key: g.key,
    label: g.label,
    subtitle: g.kind === 'commit' ? g.key.slice(0, 7) : g.key,
    record: g.record,
    branch: data.branch,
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

export function tabHasContent(
  groups: readonly ScopeGroup[],
  tab: SidebarTabId,
  milestones: readonly MilestoneReview[] = [],
): boolean {
  if (tab === 'tests' && milestones.some(m => m.verifications.length > 0)) return true;
  if (
    tab === 'implementation' &&
    milestones.some(m => m.implementationDetails !== '' || m.keySourceFiles.length > 0)
  ) {
    return true;
  }
  return groups.some(g =>
    tab === 'areqs' ? g.record.areq_changes.length > 0 : filesForTab(g.record, tab).length > 0,
  );
}

/**
 * RS-AREQ13: open on what needs the operator, else on the first tab with
 * content, else on `fallback` (AREQs by default; the task page's Code, whose
 * own diff view has content the scope's record may lack). (The "Needs you"
 * strip sits above the tabs, so it is not a tab.)
 */
export function chooseInitialTab(input: {
  needsApproval: number;
  groups: readonly ScopeGroup[];
  milestones?: readonly MilestoneReview[];
  fallback?: SidebarTabId;
}): SidebarTabId {
  if (input.needsApproval > 0) return 'areqs';
  const order: SidebarTabId[] = ['areqs', 'spec', 'tests', 'implementation', 'code'];
  return (
    order.find(tab => tabHasContent(input.groups, tab, input.milestones)) ??
    input.fallback ??
    'areqs'
  );
}

/** The spec files of a scope with a one-line summary each (the Spec Changes tab). */
export interface SpecFileSummary {
  file: FileChange;
  /** The AREQs this file adds, changes or removes. */
  areqs: { id: string; change: AreqChangeKind }[];
  summary: string;
  wideBlastRadius: boolean;
}

/**
 * A spec file's summary: the one its source wrote, else what its AREQ changes
 * and its diff say ("Adds RS-AREQ9, RS-AREQ10; changes RS-AREQ1 · +12 −3").
 */
export function specSummary(
  file: FileChange,
  areqs: readonly { id: string; change: AreqChangeKind }[],
): string {
  if (file.summary) return file.summary;
  const verb = (kind: AreqChangeKind, ids: string): string => {
    switch (kind) {
      case 'added':
        return format(t({ comment: 'ids: a list of AREQ IDs' })`Adds ${ids}`);
      case 'modified':
        return format(t({ comment: 'ids: a list of AREQ IDs' })`Changes ${ids}`);
      case 'removed':
        return format(t({ comment: 'ids: a list of AREQ IDs' })`Removes ${ids}`);
    }
  };
  const parts = (['added', 'modified', 'removed'] as const)
    .map(kind => {
      const ids = areqs.filter(a => a.change === kind).map(a => a.id);
      return ids.length > 0 ? verb(kind, ids.join(', ')) : '';
    })
    .filter(Boolean);
  const counts = patchLineCounts(file.patch);
  const lines = file.patch ? `+${counts.added} −${counts.removed}` : '';
  const what =
    parts.length > 0
      ? parts.join('; ')
      : file.status === 'added'
        ? format(t`New spec file`)
        : file.status === 'deleted'
          ? format(t`Spec file removed`)
          : format(t`Prose changes, no AREQ changed`);
  return [what, lines].filter(Boolean).join(' · ');
}

export function specFileSummaries(record: ReviewRecord): SpecFileSummary[] {
  const wide = new Set(record.wide_blast_radius.map(f => f.path));
  return uniqueFiles(record.spec_files).map(file => {
    const areqs = record.areq_changes
      .filter(a => a.path === file.path)
      .map(a => ({ id: a.id, change: a.change }));
    return { file, areqs, summary: specSummary(file, areqs), wideBlastRadius: wide.has(file.path) };
  });
}

/** Verification counts of a set of milestones (the Tests tab's header and count). */
export function verificationCounts(milestones: readonly MilestoneReview[]): {
  passing: number;
  failing: number;
  pending: number;
  added: number;
} {
  const c = { passing: 0, failing: 0, pending: 0, added: 0 };
  for (const m of milestones) {
    for (const v of m.verifications) {
      c[v.status] += 1;
      if (v.added) c.added += 1;
    }
  }
  return c;
}

/** Compact age of an AREQ in its stage: `3d`, `5h`, `15m`; empty for an unreadable time. */
export function ageInStage(since: string | null | undefined, now: number): string {
  if (!since) return '';
  const ms = now - Date.parse(since);
  if (!Number.isFinite(ms) || ms < 0) return '';
  const minutes = Math.floor(ms / 60_000);
  if (minutes >= 60 * 24) {
    const days = Math.floor(minutes / (60 * 24));
    return format(t({ comment: 'an age in days, abbreviated' })`${days}d`);
  }
  if (minutes >= 60) {
    const hours = Math.floor(minutes / 60);
    return format(t({ comment: 'an age in hours, abbreviated' })`${hours}h`);
  }
  return format(t({ comment: 'an age in minutes, abbreviated' })`${minutes}m`);
}

/** An AREQ stage as the person reads it (`merged_into_agents` → "merged into agents"). */
export function stageLabel(stage: AreqStage): string {
  switch (stage) {
    case 'proposed':
      return format(t({ ctx: 'AREQ stage' })`proposed`);
    case 'approved':
      return format(t({ ctx: 'AREQ stage' })`approved`);
    case 'planned':
      return format(t({ ctx: 'AREQ stage' })`planned`);
    case 'implemented':
      return format(t({ ctx: 'AREQ stage' })`implemented`);
    case 'reviewed':
      return format(t({ ctx: 'AREQ stage' })`reviewed`);
    case 'merged_into_agents':
      // `agents` is the integration branch's name.
      return format(
        t({ ctx: 'AREQ stage', comment: '"agents" is a branch name' })`merged into agents`,
      );
    case 'landed_on_mainline':
      return format(t({ ctx: 'AREQ stage' })`landed on mainline`);
    case 'shipped':
      return format(t({ ctx: 'AREQ stage' })`shipped`);
    default:
      // A stage a newer server sends: its own words.
      return (stage as string).replace(/_/g, ' ');
  }
}

/**
 * A milestone's or a verification's status in words (`In progress`): the
 * known ones translated, any other as the file writes it.
 */
export function statusText(status: string): string {
  switch (status) {
    case 'passing':
      return format(t({ ctx: 'verification status' })`Passing`);
    case 'failing':
      return format(t({ ctx: 'verification status' })`Failing`);
    case 'pending':
      return format(t({ ctx: 'verification status' })`Pending`);
    case 'planned':
      return format(t({ ctx: 'milestone status' })`Planned`);
    case 'in_progress':
      return format(t({ ctx: 'milestone status' })`In progress`);
    case 'completed':
      return format(t({ ctx: 'milestone status' })`Completed`);
    case 'partially_completed':
      return format(t({ ctx: 'milestone status' })`Partially completed`);
    case 'superseded':
      return format(t({ ctx: 'milestone status' })`Superseded`);
    case 'blocked':
      return format(t({ ctx: 'milestone status' })`Blocked`);
    default: {
      const words = status.replace(/[_-]+/g, ' ').trim();
      return words.charAt(0).toUpperCase() + words.slice(1);
    }
  }
}

/** A changed file's status in words (`added`, `modified`, `deleted`). */
export function fileStatusText(status: FileChange['status']): string {
  switch (status) {
    case 'added':
      return format(t({ ctx: 'file status' })`added`);
    case 'modified':
      return format(t({ ctx: 'file status' })`modified`);
    case 'deleted':
      return format(t({ ctx: 'file status' })`deleted`);
    default:
      return status;
  }
}

/** The heading of a list of changed files (the sidebar's file tabs and their popups). */

export function changedFilesHeading(): string {
  return format(t`Changed files`);
}

/** Where a comment to the Manager goes: this conversation, or a new one. */
export function commentDestination(inConversation: boolean): CommentDestination {
  return inConversation ? 'this-conversation' : 'new-conversation';
}

// ---------------------------------------------------------------------------
// AREQ card text
// ---------------------------------------------------------------------------

/** A Markdown block that keeps its own line breaks (list item, quote, fence, table). */
const KEEPS_BREAK = /^\s*([-*+]\s|\d+[.)]\s|>|```|\||#)/;

/**
 * The AREQ body as paragraphs with the spec file's hard line breaks undone: the
 * lines of one paragraph join with a space, so the card soft-wraps to its own
 * width. Blank lines separate paragraphs; list items, quotes, tables and code
 * fences keep their breaks (a fenced block is passed through verbatim).
 */
export function reflowParagraphs(text: string): string[] {
  const paragraphs: string[] = [];
  let current: string[] = [];
  let inFence = false;
  const flush = () => {
    if (current.length > 0) paragraphs.push(current.join(inFence ? '\n' : ' '));
    current = [];
  };
  for (const raw of text.replace(/\r\n?/g, '\n').split('\n')) {
    const line = raw.trimEnd();
    if (line.trimStart().startsWith('```')) {
      if (!inFence) {
        flush();
        inFence = true;
        current.push(line);
      } else {
        current.push(line);
        paragraphs.push(current.join('\n'));
        current = [];
        inFence = false;
      }
      continue;
    }
    if (inFence) {
      current.push(raw);
      continue;
    }
    if (line.trim() === '') {
      flush();
      continue;
    }
    if (KEEPS_BREAK.test(line)) {
      // A list item starts its own block; its wrapped continuation lines join it.
      flush();
      current.push(line.trim());
      continue;
    }
    current.push(line.trim());
  }
  flush();
  return paragraphs;
}

/** The whole AREQ body on one soft-wrapped run, for the clamped excerpt and the editor. */
export function reflowText(text: string): string {
  return reflowParagraphs(text).join('\n\n');
}

/** Words in an AREQ body (the card shows a word count when it is clamped). */
export function wordCount(text: string): number {
  return text.split(/\s+/).filter(Boolean).length;
}

// ---------------------------------------------------------------------------
// Range comments sent to the Manager
// ---------------------------------------------------------------------------

export type CommentTarget =
  | { kind: 'areq'; key: string; title: string; field: 'title' | 'text' }
  | { kind: 'diff'; path: string; lines?: { from: number; to: number }; branch?: string };

/**
 * The operator turn a range comment becomes (POST …/conversations/{id}/turns):
 * what was selected, quoted, then the comment. The AREQ key or the file and
 * lines name the range, so the Manager can find it without the screen. Text
 * for an agent: English in every locale (specs/Localization.md § Never-localized
 * outputs).
 */
export function managerCommentText(input: {
  target: CommentTarget;
  quote: string;
  comment: string;
}): string {
  const target = input.target;
  const where =
    target.kind === 'areq'
      ? `AREQ ${target.key} ("${target.title}"), ${target.field === 'title' ? 'its title' : 'its text'}`
      : `${target.path}${
          target.lines
            ? target.lines.from === target.lines.to
              ? `, line ${target.lines.from}`
              : `, lines ${target.lines.from}–${target.lines.to}`
            : ''
        }${target.branch ? ` on branch ${target.branch}` : ''}`;

  const quoted = input.quote
    .trim()
    .split('\n')
    .map(l => `> ${l}`)
    .join('\n');
  return `Comment on ${where}:\n\n${quoted}\n\n${input.comment.trim()}`;
}

// ---------------------------------------------------------------------------
// Files for the task page's diff components
// ---------------------------------------------------------------------------

/** Lines added and removed by a unified diff. */
export function patchLineCounts(patch: string | undefined): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const line of (patch ?? '').split('\n')) {
    if (line.startsWith('+') && !line.startsWith('+++')) added += 1;
    else if (line.startsWith('-') && !line.startsWith('---')) removed += 1;
  }
  return { added, removed };
}

/** A review-record file as the task page's `ModifiedFile` (FileDiff, ModifiedFiles). */
export function toModifiedFile(file: FileChange): {
  id: string;
  path: string;
  status: string;
  linesAdded: number;
  linesRemoved: number;
} {
  const counts = patchLineCounts(file.patch);
  return {
    id: file.path,
    path: file.path,
    status: file.status,
    linesAdded: counts.added,
    linesRemoved: counts.removed,
  };
}

/** The same path listed twice in one group (spec and wide blast radius) shows once. */
export function uniqueFiles(files: readonly FileChange[]): FileChange[] {
  const seen = new Set<string>();
  return files.filter(f => (seen.has(f.path) ? false : (seen.add(f.path), true)));
}

// ---------------------------------------------------------------------------
// The filter box (the operator, 2026-11-19: "a filter control at the top of the
// sidebars"), in the filter language the left sidebar's search speaks
// (`changes-query.ts`)
// ---------------------------------------------------------------------------

/** Whether `fields` contain every free word of `query` (an empty one: always). */
export function matchesFilter(query: string, ...fields: (string | null | undefined)[]): boolean {
  return wordsMatch(parseChangesQuery(query).words, { attrs: {}, text: fields });
}

/** What an AREQ offers the filter. */
export function areqFilterItem(a: Areq): FilterableItem {
  return {
    attrs: {
      status: [a.stage],
      repo: [a.repo],
      path: [a.specPath],
      milestone: a.milestones.flatMap(m => [m.id, m.file]),
      agent: a.sessions,
    },
    text: [a.key, a.id, a.title, a.text, areqActiveBranch(a)],
  };
}

/** What a scope group offers the filter (its files are matched one by one). */
export function groupFilterItem(g: ScopeGroup, branch?: string): FilterableItem {
  return {
    attrs: {
      branch: [branch ?? g.label],
      repo: [g.subtitle],
      agent: [g.subtitle],
      milestone: [g.key, g.label],
      ...(g.stageLabel ? { status: [g.stageLabel] } : {}),
    },
    text: [g.label, g.subtitle],
  };
}

/** What a milestone offers the filter. */
export function milestoneFilterItem(m: MilestoneReview): FilterableItem {
  return {
    attrs: {
      milestone: [m.id, m.title],
      status: [m.status, ...m.verifications.map(v => v.status)],
      path: [m.file, ...m.keySourceFiles, ...m.verifications.map(v => v.file)],
      ...(m.branch ? { branch: [m.branch] } : {}),
    },
    text: [m.title, m.implementationDetails, ...m.verifications.map(v => v.name)],
  };
}

/** The AREQs the filter admits. */
export function filterAreqs(areqs: readonly Areq[], query: string): Areq[] {
  const q = parseChangesQuery(query);
  return isEmptyChangesQuery(q) ? [...areqs] : areqs.filter(a => queryAdmits(q, areqFilterItem(a)));
}

/**
 * The scope's groups narrowed to what the filter admits: a group whose own
 * values fail a clause shows nothing; otherwise its files (by `path:` and the
 * free words, unless the group's label has them) and AREQ changes that match.
 */
export function filterScopeGroups(
  groups: readonly ScopeGroup[],
  query: string,
  branch?: string,
): ScopeGroup[] {
  const q = parseChangesQuery(query);
  if (isEmptyChangesQuery(q)) return [...groups];
  const fileClauses = q.clauses.filter(c => c.key === 'path');
  const groupClauses = q.clauses.filter(c => c.key !== 'path');
  return groups.map(g => {
    const item = groupFilterItem(g, branch);
    const admitted = groupClauses.every(c => clauseAdmits(c, item));
    const wholeGroup = wordsMatch(q.words, { attrs: {}, text: item.text });
    const fileAdmitted = (path: string) =>
      admitted &&
      fileClauses.every(c => clauseAdmits(c, { attrs: { path: [path] }, text: [] })) &&
      (wholeGroup || wordsMatch(q.words, { attrs: {}, text: [path] }));
    const files = (list: FileChange[]) => list.filter(f => fileAdmitted(f.path));
    const r = g.record;
    return {
      ...g,
      record: {
        areq_changes: r.areq_changes.filter(c => fileAdmitted(c.path) || fileAdmitted(c.id)),
        wide_blast_radius: files(r.wide_blast_radius),
        spec_files: files(r.spec_files),
        test_files: files(r.test_files),
        implementation_files: files(r.implementation_files),
        other_files: files(r.other_files),
      },
    };
  });
}

/** The milestones the filter admits. */
export function filterMilestones(
  milestones: readonly MilestoneReview[],
  query: string,
): MilestoneReview[] {
  const q = parseChangesQuery(query);
  return isEmptyChangesQuery(q)
    ? [...milestones]
    : milestones.filter(m => queryAdmits(q, milestoneFilterItem(m)));
}

/**
 * The text an AREQ card's Comment button sends to the Manager (the operator,
 * 2026-11-18): the selected text quoted, `Regarding "<quote>": <comment>`, or
 * with no selection a comment about the whole AREQ. English in every locale,
 * as {@link managerCommentText}.
 */

export function areqCommentText(input: {
  areq: Pick<Areq, 'key' | 'title'>;
  quote: string | null;
  comment: string;
}): string {
  const quote = input.quote?.replace(/\s+/g, ' ').trim();
  const comment = input.comment.trim();
  return quote
    ? `Regarding "${quote}": ${comment}`
    : `Regarding AREQ ${input.areq.key} ("${input.areq.title}"): ${comment}`;
}
