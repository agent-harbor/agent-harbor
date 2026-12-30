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
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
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

const STATUS_LABELS: Record<WorkspaceIssueStatus | WorkspaceAreqStatus, Msg> = {
  filed: t({ ctx: 'issue status' })`filed`,
  provisional: t({ ctx: 'issue status' })`provisional`,
  open: t({ ctx: 'issue status' })`open`,
  in_progress: t({ ctx: 'issue status' })`in progress`,
  nonconforming: t({ ctx: 'issue status' })`nonconforming`,
  proposed: t({ ctx: 'AREQ status' })`proposed`,
  approved: t({ ctx: 'AREQ status' })`approved`,
  planned: t({ ctx: 'AREQ status' })`planned`,
  implemented: t({ ctx: 'AREQ status' })`implemented`,
  rejected: t({ ctx: 'AREQ status' })`rejected`,
  superseded: t({ ctx: 'AREQ status' })`superseded`,
  withdrawn: t({ ctx: 'AREQ status' })`withdrawn`,
};

export function statusLabel(status: WorkspaceIssueStatus | WorkspaceAreqStatus): string {
  // A status this client does not know is shown as the server wrote it.
  return format(STATUS_LABELS[status] ?? verbatim(status));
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

function breakdown<T extends string>(order: readonly T[], counts: Record<T, number>): string {
  return order
    .filter(status => (counts[status] ?? 0) > 0)
    .map(status => {
      const count = counts[status];
      const label = statusLabel(status as WorkspaceIssueStatus);
      return format(
        t({
          comment: 'One entry of a counter tooltip breakdown: a count and a status, "3 open".',
        })`${count} ${label}`,
      );
    })
    .join(', ');
}

/** `809 live issues`. */
function liveIssuesLabel(count: number): string {
  return format(tn('{$count} live issue', '{$count} live issues', { count }));
}

/** The remainder sentence of the issue counter's tooltip. */
function notCountedSentence(count: number): string {
  return format(
    tn(
      '{$count} more file says fixed, resolved or similar (nonconforming, not counted)',
      '{$count} more files say fixed, resolved or similar (nonconforming, not counted)',
      { count },
    ),
  );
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
  const label = liveIssuesLabel(live);
  const by = breakdown(LIVE_ISSUES, byStatus);
  const count = live;
  // The first sentence: the count, with its breakdown by status when there is one.
  const head = by
    ? format(
        tn(
          '{$count} live issue: {$by}',
          '{$count} live issues: {$by}',
          { count, by },
          {
            comment: 'by is a breakdown by status, such as "12 filed, 3 open".',
          },
        ),
      )
    : label;
  let title: string;
  if (rest > 0) {
    const more = notCountedSentence(rest);
    title = format(
      t({
        comment:
          'A counter tooltip: head and more are the sentences that precede the call to action.',
      })`${head}. ${more}. Click to browse.`,
    );
  } else {
    title = format(
      t({
        comment: 'A counter tooltip: head is the sentence that precedes the call to action.',
      })`${head}. Click to browse.`,
    );
  }
  return { value: live, label, title };
}

export function areqCounter(summary: WorkspaceIndexSummary): CounterText {
  const { outstanding, byStatus, total } = summary.areqs;
  const by = breakdown(OUTSTANDING_AREQS, byStatus);
  const count = outstanding;
  const title = by
    ? format(
        tn(
          '{$count} outstanding AREQ of {$total}: {$by}. Click to browse.',
          '{$count} outstanding AREQs of {$total}: {$by}. Click to browse.',
          { count, total, by },
          { comment: 'total is the number of all AREQs; by is a breakdown such as "2 proposed".' },
        ),
      )
    : format(
        tn(
          '{$count} outstanding AREQ of {$total}. Click to browse.',
          '{$count} outstanding AREQs of {$total}. Click to browse.',
          { count, total },
          { comment: 'total is the number of all AREQs.' },
        ),
      );
  return {
    value: outstanding,
    label: format(tn('{$count} outstanding AREQ', '{$count} outstanding AREQs', { count })),
    title,
  };
}

/** Compact counter digits: `1.2k` from 1,000 on, so the row keeps its width. */
export function compactCount(n: number): string {
  if (n < 1000) return String(n);
  const k = n / 1000;
  return `${k < 10 ? k.toFixed(1).replace(/\.0$/, '') : Math.round(k)}k`;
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
  // Getters: the descriptions are read when the `?` menu renders, in the
  // locale current then. Status values and property names are filter syntax.
  describe: {
    get status() {
      return format(
        t({
          comment:
            'Filter help. The status values and (!) are filter syntax: keep them as written.',
        })`Status: filed, provisional, open, in_progress or nonconforming (!)`,
      );
    },
    get area() {
      return format(t({ comment: 'Filter help; :area: is a property name.' })`The :area: property`);
    },
    get recorded() {
      return format(
        t({
          comment: 'Filter help; :recorded: is a property name and YYYY-MM-DD the date format.',
        })`The :recorded: date, YYYY-MM-DD`,
      );
    },
    get observed() {
      return format(
        t({
          comment: 'Filter help; :observed_in: is a property name, <repo> @ <sha> its value shape.',
        })`The :observed_in: property, <repo> @ <sha>`,
      );
    },
  },
};

/** The AREQ listing's filter keys: what a card and its citing milestones carry. */
export const AREQ_FILTER_SPEC: FilterLanguageSpec = {
  keys: ['status', 'spec', 'milestone'],
  sigils: { '!': 'status' },
  describe: {
    get status() {
      return format(
        t({
          comment:
            'Filter help. The status values and (!) are filter syntax: keep them as written.',
        })`Status: proposed, approved, planned, implemented, … (!)`,
      );
    },
    get spec() {
      return format(t`The spec file holding the card`);
    },
    get milestone() {
      return format(t`A milestone citing it, by id or title`);
    },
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

// The labels are getters, formatted in the locale current when the menu renders.
export const ISSUE_SORTS: ReadonlyArray<{ value: IssueSort; label: string }> = [
  {
    value: 'recorded',
    get label() {
      return format(t({ ctx: 'sort order' })`Newest`);
    },
  },
  {
    value: 'title',
    get label() {
      return format(t({ ctx: 'sort order' })`Title`);
    },
  },
  {
    value: 'status',
    get label() {
      return format(t({ ctx: 'sort order' })`Status`);
    },
  },
];

export const AREQ_SORTS: ReadonlyArray<{ value: AreqSort; label: string }> = [
  {
    value: 'id',
    get label() {
      return format(t({ ctx: 'sort order' })`Id`);
    },
  },
  {
    value: 'spec',
    get label() {
      return format(t({ ctx: 'sort order' })`Spec file`);
    },
  },
  {
    value: 'status',
    get label() {
      return format(t({ ctx: 'sort order' })`Status`);
    },
  },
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

const REQ_ID_RE = /^([A-Z0-9-]+)-A?REQ(\d+)$/;

/** `FM-REQ12` (or legacy `FM-AREQ12`) → `['FM', 12]`. */
const idParts = (id: string): [string, number] => {
  const match = REQ_ID_RE.exec(id);
  return match ? [match[1]!, Number(match[2])] : [id, Number.NaN];
};

export function sortAreqs(items: readonly WorkspaceAreq[], sort: AreqSort): WorkspaceAreq[] {
  const byId = (a: WorkspaceAreq, b: WorkspaceAreq) => {
    const [na, xa] = idParts(a.id);
    const [nb, xb] = idParts(b.id);
    return byText(na, nb) || (Number.isNaN(xa - xb) ? byText(a.id, b.id) : xa - xb);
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
