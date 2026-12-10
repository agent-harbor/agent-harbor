/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's pure helpers (specs/Workspace-Index.md): the counters'
 * words and tooltips in the workspace selector (WSIX-AREQ1, 2), the browse
 * page's links (WSIX-AREQ3), and its filter box (the sidebars' filter
 * language, over fields the index actually serves) and sort (WSIX-AREQ4).
 * Types and functions only (no SolidJS, no API client).
 */

import type {
  WorkspaceAreq,
  WorkspaceAreqStatus,
  WorkspaceIndexSummary,
  WorkspaceIssue,
  WorkspaceIssueStatus,
} from '@agent-harbor/rest-client';
import type { FilterLanguageSpec } from '@agent-harbor/webui-shared/lib/filter-language';
import type { FilterCompletionLanguage } from '@agent-harbor/webui-shared/lib/history-completion';

import {
  changesFilterValues,
  listCompletionLanguage,
  parseListQuery,
  queryAdmits,
  type FilterableItem,
} from '../components/changes-sidebar/changes-query';

export type WorkspaceIndexTab = 'issues' | 'areqs';

export const WORKSPACE_INDEX_TABS: readonly WorkspaceIndexTab[] = ['issues', 'areqs'];

export function isWorkspaceIndexTab(value: unknown): value is WorkspaceIndexTab {
  return value === 'issues' || value === 'areqs';
}

/** `/workspaces/:id/issues` or `/workspaces/:id/areqs`, with the selected item. */
export function workspaceIndexHref(
  workspaceId: string,
  tab: WorkspaceIndexTab,
  item?: string,
): string {
  const base = `/workspaces/${encodeURIComponent(workspaceId)}/${tab}`;
  return item ? `${base}?item=${encodeURIComponent(item)}` : base;
}

// -----------------------------------------------------------------------------
// Statuses
// -----------------------------------------------------------------------------

export const ISSUE_STATUS_ORDER: readonly WorkspaceIssueStatus[] = [
  'filed',
  'provisional',
  'open',
  'in_progress',
  'nonconforming',
];

export const AREQ_STATUS_ORDER: readonly WorkspaceAreqStatus[] = [
  'proposed',
  'approved',
  'planned',
  'implemented',
  'rejected',
  'superseded',
  'withdrawn',
];

/** The live issues (WSIX-AREQ5): the Issue-Files vocabulary. */
export const LIVE_ISSUES: readonly WorkspaceIssueStatus[] = [
  'filed',
  'provisional',
  'open',
  'in_progress',
];

/** The outstanding AREQs (WSIX-AREQ6). */
export const OUTSTANDING_AREQS: readonly WorkspaceAreqStatus[] = [
  'proposed',
  'approved',
  'planned',
];

const STATUS_LABELS: Record<WorkspaceIssueStatus | WorkspaceAreqStatus, string> = {
  filed: 'filed',
  provisional: 'provisional',
  open: 'open',
  in_progress: 'in progress',
  nonconforming: 'nonconforming',
  proposed: 'proposed',
  approved: 'approved',
  planned: 'planned',
  implemented: 'implemented',
  rejected: 'rejected',
  superseded: 'superseded',
  withdrawn: 'withdrawn',
};

export function statusLabel(status: WorkspaceIssueStatus | WorkspaceAreqStatus): string {
  return STATUS_LABELS[status];
}

/**
 * The tone of a status pill, as a `.chip` tone (app.css). Distinct where the
 * decision differs (WSI-26): `open`, the normal state of a listed issue, is
 * neutral, not an alarm; the three outstanding AREQ stages are three tones
 * (`proposed` waits on the operator, `approved` on a plan, `planned` on its
 * milestone).
 */
export type StatusTone =
  | 'neutral'
  | 'brand'
  | 'active'
  | 'queued'
  | 'waiting'
  | 'warning'
  | 'success'
  | 'skipped';

const STATUS_TONES: Record<WorkspaceIssueStatus | WorkspaceAreqStatus, StatusTone> = {
  filed: 'neutral',
  provisional: 'warning',
  open: 'neutral',
  in_progress: 'active',
  nonconforming: 'warning',
  proposed: 'waiting',
  approved: 'brand',
  planned: 'queued',
  implemented: 'success',
  rejected: 'skipped',
  superseded: 'skipped',
  withdrawn: 'skipped',
};

export function statusTone(status: WorkspaceIssueStatus | WorkspaceAreqStatus): StatusTone {
  return STATUS_TONES[status];
}

// -----------------------------------------------------------------------------
// The counters (WSIX-AREQ1, 2)
// -----------------------------------------------------------------------------

/** What the selector knows of one workspace's counts. */
export type WorkspaceCountsState =
  | { kind: 'loading' }
  | { kind: 'unavailable' }
  | { kind: 'ready'; summary: WorkspaceIndexSummary };

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

function breakdown<T extends string>(order: readonly T[], counts: Record<T, number>): string {
  return order
    .filter(status => (counts[status] ?? 0) > 0)
    .map(status => `${counts[status]} ${statusLabel(status as WorkspaceIssueStatus)}`)
    .join(', ');
}

export interface CounterText {
  /** The number shown. */
  value: number;
  /** The accessible name: `809 live issues`. */
  label: string;
  /** The tooltip: the number by status, and what is not counted. */
  title: string;
}

export function issueCounter(summary: WorkspaceIndexSummary): CounterText {
  const { live, byStatus, total } = summary.issues;
  const rest = total - live;
  const parts = [`${plural(live, 'live issue', 'live issues')}`];
  const by = breakdown(LIVE_ISSUES, byStatus);
  if (by) parts[0] += `: ${by}`;
  if (rest > 0) {
    parts.push(
      `${plural(rest, 'more file says', 'more files say')} fixed, resolved or similar (nonconforming, not counted)`,
    );
  }
  return {
    value: live,
    label: plural(live, 'live issue', 'live issues'),
    title: `${parts.join('. ')}. Click to browse.`,
  };
}

export function areqCounter(summary: WorkspaceIndexSummary): CounterText {
  const { outstanding, byStatus, total } = summary.areqs;
  const by = breakdown(OUTSTANDING_AREQS, byStatus);
  return {
    value: outstanding,
    label: plural(outstanding, 'outstanding AREQ', 'outstanding AREQs'),
    title: `${plural(outstanding, 'outstanding AREQ', 'outstanding AREQs')} of ${total}${by ? `: ${by}` : ''}. Click to browse.`,
  };
}

/** Compact counter digits: `1.2k` from 1,000 on, so the row keeps its width. */
export function compactCount(n: number): string {
  if (n < 1000) return String(n);
  const k = n / 1000;
  return `${k < 10 ? k.toFixed(1).replace(/\.0$/, '') : Math.round(k)}k`;
}

// -----------------------------------------------------------------------------
// The index's bound (WSI-13)
// -----------------------------------------------------------------------------

/**
 * The daemon's index holds at most this many files of each kind (issue files,
 * spec files); a list answer beyond it is marked `truncated`
 * (specs/Agentic-Issue-Tracking.md § "The Daemon's In-Memory Index").
 */
export const INDEX_FILE_LIMIT = 5000;

/** The listing's count when the answer is `truncated` (WSI-13): `809 of the first 5,000 indexed`. */
export function truncatedCount(shown: number): string {
  return `${shown} of the first ${INDEX_FILE_LIMIT.toLocaleString('en-US')} indexed`;
}

/**
 * The one-line notice under the toolbar when the answer is `truncated`
 * (WSI-13): the index stops at its bound, so no filter finds the rest. AREQ
 * cards are read from spec files, so their bound counts spec files.
 */
export function truncationNotice(tab: WorkspaceIndexTab): string {
  const files = tab === 'issues' ? 'issue files' : 'spec files';
  return `Only the first ${INDEX_FILE_LIMIT.toLocaleString('en-US')} ${files} are indexed; the workspace's other files are not indexed, so no filter can find them.`;
}

// -----------------------------------------------------------------------------
// The filter box (the sidebars' filter language) and the sort (WSIX-AREQ4)
// -----------------------------------------------------------------------------

/**
 * The issue listing's filter keys: the Issue-Files drawer's required
 * properties (`:status:`, `:area:`, `:recorded:`, `:observed_in:`).
 */
export const ISSUE_FILTER_SPEC: FilterLanguageSpec = {
  keys: ['status', 'area', 'recorded', 'observed'],
  sigils: { '!': 'status' },
  describe: {
    status: 'Status: filed, provisional, open, in_progress or nonconforming (!)',
    area: 'The :area: property',
    recorded: 'The :recorded: date, YYYY-MM-DD',
    observed: 'The :observed_in: property, <repo> @ <sha>',
  },
};

/** The AREQ listing's filter keys: what a card and its citing milestones carry. */
export const AREQ_FILTER_SPEC: FilterLanguageSpec = {
  keys: ['status', 'spec', 'milestone'],
  sigils: { '!': 'status' },
  describe: {
    status: 'Status: proposed, approved, planned, implemented, … (!)',
    spec: 'The spec file holding the card',
    milestone: 'A milestone citing it, by id or title',
  },
};

/** What the listings open filtered to: the live issues, the outstanding AREQs. */
export const DEFAULT_ISSUE_FILTER = `!${LIVE_ISSUES.join(',')}`;
export const DEFAULT_AREQ_FILTER = `!${OUTSTANDING_AREQS.join(',')}`;

type IssueKey = 'status' | 'area' | 'recorded' | 'observed';
type AreqKey = 'status' | 'spec' | 'milestone';

export function issueFilterItem(i: WorkspaceIssue): FilterableItem<IssueKey> {
  return {
    attrs: { status: [i.status], area: [i.area], recorded: [i.recorded], observed: [i.observedIn] },
    text: [i.name, i.title, i.statusText],
  };
}

export function areqFilterItem(a: WorkspaceAreq): FilterableItem<AreqKey> {
  return {
    attrs: {
      status: [a.status],
      spec: [a.specPath],
      milestone: a.milestones.flatMap(m => [m.id, m.title]),
    },
    text: [a.id, a.title, a.text, a.statusTag],
  };
}

export function filterIssues(items: readonly WorkspaceIssue[], filter: string): WorkspaceIssue[] {
  const query = parseListQuery(filter, ISSUE_FILTER_SPEC);
  return items.filter(i => queryAdmits(query, issueFilterItem(i)));
}

export function filterAreqs(items: readonly WorkspaceAreq[], filter: string): WorkspaceAreq[] {
  const query = parseListQuery(filter, AREQ_FILTER_SPEC);
  return items.filter(a => queryAdmits(query, areqFilterItem(a)));
}

/** The filter box's language over a listing's own values (the `?` menu and completion). */
export function issueFilterLanguage(items: readonly WorkspaceIssue[]): FilterCompletionLanguage {
  return listCompletionLanguage(ISSUE_FILTER_SPEC, changesFilterValues(items.map(issueFilterItem)));
}

export function areqFilterLanguage(items: readonly WorkspaceAreq[]): FilterCompletionLanguage {
  return listCompletionLanguage(AREQ_FILTER_SPEC, changesFilterValues(items.map(areqFilterItem)));
}

export type IssueSort = 'recorded' | 'title' | 'status';
export type AreqSort = 'id' | 'spec' | 'status';

export const ISSUE_SORTS: ReadonlyArray<{ value: IssueSort; label: string }> = [
  { value: 'recorded', label: 'Newest' },
  { value: 'title', label: 'Title' },
  { value: 'status', label: 'Status' },
];

export const AREQ_SORTS: ReadonlyArray<{ value: AreqSort; label: string }> = [
  { value: 'id', label: 'Id' },
  { value: 'spec', label: 'Spec file' },
  { value: 'status', label: 'Status' },
];

const byText = (a: string, b: string) => a.localeCompare(b, undefined, { sensitivity: 'base' });

export function sortIssues(items: readonly WorkspaceIssue[], sort: IssueSort): WorkspaceIssue[] {
  const rank = (s: WorkspaceIssueStatus) => ISSUE_STATUS_ORDER.indexOf(s);
  const newest = (a: WorkspaceIssue, b: WorkspaceIssue) =>
    (b.recorded ?? '').localeCompare(a.recorded ?? '') || byText(a.name, b.name);
  return [...items].sort((a, b) => {
    if (sort === 'title') return byText(a.title, b.title) || newest(a, b);
    if (sort === 'status') return rank(a.status) - rank(b.status) || newest(a, b);
    return newest(a, b);
  });
}

/** `FM-AREQ12` → `['FM', 12]`. */
const idParts = (id: string): [string, number] => {
  const [ns, n] = id.split('-AREQ');
  return [ns ?? id, Number(n)];
};

export function sortAreqs(items: readonly WorkspaceAreq[], sort: AreqSort): WorkspaceAreq[] {
  const byId = (a: WorkspaceAreq, b: WorkspaceAreq) => {
    const [na, xa] = idParts(a.id);
    const [nb, xb] = idParts(b.id);
    return byText(na, nb) || xa - xb;
  };
  const rank = (s: WorkspaceAreqStatus) => AREQ_STATUS_ORDER.indexOf(s);
  return [...items].sort((a, b) => {
    if (sort === 'spec') return byText(a.specPath, b.specPath) || a.line - b.line;
    if (sort === 'status') return rank(a.status) - rank(b.status) || byId(a, b);
    return byId(a, b);
  });
}

/** The card list's selection move, shared by every browse page. */
export { moveSelection } from '../components/browse-page/card-list-keys';
