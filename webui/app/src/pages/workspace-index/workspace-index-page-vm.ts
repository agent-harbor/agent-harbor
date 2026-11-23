/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index page's ViewModel (specs/Workspace-Index.md, WSIX-AREQ4):
 * the two lists, each with its search, status filter and sort, the selected
 * item (kept in the URL as `?item=`) and its detail, and the keyboard.
 * It reaches the world only through {@link WorkspaceIndexServices}.
 */

import { createMemo, createResource, createSignal, type Accessor } from 'solid-js';
import type {
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqList,
  WorkspaceAreqStatus,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueList,
  WorkspaceIssueStatus,
} from '@agent-harbor/rest-client';

import {
  AREQ_STATUS_ORDER,
  ISSUE_STATUS_ORDER,
  LIVE_ISSUES,
  OUTSTANDING_AREQS,
  filterAreqs,
  filterIssues,
  moveSelection,
  sortAreqs,
  sortIssues,
  statusOptions,
  workspaceIndexHref,
  type AreqSort,
  type IssueSort,
  type WorkspaceIndexTab,
} from '../../viewmodel/workspace-index-vm';
import type { NavSection } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import type { WorkspaceIndexServices } from './services';

export interface WorkspaceIndexPageOptions {
  workspaceId: Accessor<string>;
  tab: Accessor<WorkspaceIndexTab>;
  /** The selected issue name or AREQ id, from `?item=`. */
  item: Accessor<string | undefined>;
}

/** What a key press did: the View focuses the search for `focus-search`. */
export type KeyOutcome = 'handled' | 'focus-search' | null;

export interface WorkspaceIndexPageVM {
  workspaceId: Accessor<string>;
  tab: Accessor<WorkspaceIndexTab>;
  setTab: (tab: WorkspaceIndexTab) => void;

  issueList: Accessor<WorkspaceIssueList | undefined>;
  areqList: Accessor<WorkspaceAreqList | undefined>;
  loading: Accessor<boolean>;
  error: Accessor<string | null>;

  query: Accessor<string>;
  setQuery: (query: string) => void;
  /** The statuses shown; empty: all. */
  statuses: Accessor<ReadonlySet<string>>;
  toggleStatus: (status: string) => void;
  showAllStatuses: () => void;
  issueStatusOptions: Accessor<Array<{ status: WorkspaceIssueStatus; count: number }>>;
  areqStatusOptions: Accessor<Array<{ status: WorkspaceAreqStatus; count: number }>>;
  issueSort: Accessor<IssueSort>;
  setIssueSort: (sort: IssueSort) => void;
  areqSort: Accessor<AreqSort>;
  setAreqSort: (sort: AreqSort) => void;

  issues: Accessor<WorkspaceIssue[]>;
  areqs: Accessor<WorkspaceAreq[]>;
  /** The rows of the current tab, as keys, in display order. */
  keys: Accessor<string[]>;

  selected: Accessor<string | undefined>;
  select: (key: string) => void;
  move: (delta: number) => void;
  issueDetail: Accessor<WorkspaceIssueDetail | undefined>;
  areqDetail: Accessor<WorkspaceAreqDetail | undefined>;
  detailLoading: Accessor<boolean>;
  detailError: Accessor<string | null>;

  onKey: (key: string, typing: boolean) => KeyOutcome;
  hrefFor: (tab: WorkspaceIndexTab, item?: string) => string;
  menuSections?: Accessor<NavSection[]> | undefined;
  workspaceSwitcher?: WorkspaceSwitcherServices | undefined;
}

const message = (error: unknown) =>
  error instanceof Error ? error.message : typeof error === 'string' ? error : 'unavailable';

export function createWorkspaceIndexPageVM(
  services: WorkspaceIndexServices,
  opts: WorkspaceIndexPageOptions,
): WorkspaceIndexPageVM {
  const [issueList] = createResource(opts.workspaceId, id => services.api.listIssues(id));
  const [areqList] = createResource(opts.workspaceId, id => services.api.listAreqs(id));
  const list = () => (opts.tab() === 'issues' ? issueList : areqList);
  // A resource read in its error state throws; these read it as absent.
  const issuesLoaded = () => (issueList.error ? undefined : issueList());
  const areqsLoaded = () => (areqList.error ? undefined : areqList());

  // Each tab keeps its own search, filter and sort while the page is open.
  const [queries, setQueries] = createSignal<Record<WorkspaceIndexTab, string>>({
    issues: '',
    areqs: '',
  });
  const [statusSets, setStatusSets] = createSignal<Record<WorkspaceIndexTab, ReadonlySet<string>>>({
    issues: new Set(LIVE_ISSUES),
    areqs: new Set(OUTSTANDING_AREQS),
  });
  const [issueSort, setIssueSort] = createSignal<IssueSort>('recorded');
  const [areqSort, setAreqSort] = createSignal<AreqSort>('id');

  const query = () => queries()[opts.tab()];
  const statuses = () => statusSets()[opts.tab()];
  const setStatuses = (next: ReadonlySet<string>) =>
    setStatusSets(prev => ({ ...prev, [opts.tab()]: next }));

  const issues = createMemo(() =>
    sortIssues(
      filterIssues(issuesLoaded()?.items ?? [], queries().issues, statusSets().issues),
      issueSort(),
    ),
  );
  const areqs = createMemo(() =>
    sortAreqs(
      filterAreqs(areqsLoaded()?.items ?? [], queries().areqs, statusSets().areqs),
      areqSort(),
    ),
  );
  const keys = createMemo(() =>
    opts.tab() === 'issues' ? issues().map(i => i.name) : areqs().map(a => a.id),
  );

  const hrefFor = (tab: WorkspaceIndexTab, item?: string) =>
    workspaceIndexHref(opts.workspaceId(), tab, item);
  const select = (key: string) => services.navigate(hrefFor(opts.tab(), key), { replace: true });
  const move = (delta: number) => {
    const next = moveSelection(keys(), opts.item(), delta);
    if (next !== undefined && next !== opts.item()) select(next);
  };
  const setTab = (tab: WorkspaceIndexTab) => {
    if (tab !== opts.tab()) services.navigate(hrefFor(tab));
  };

  const detailKey = () => {
    const item = opts.item();
    return item ? ([opts.tab(), opts.workspaceId(), item] as const) : undefined;
  };
  const [issueDetail] = createResource(
    () => (detailKey()?.[0] === 'issues' ? detailKey() : undefined),
    ([, id, name]) => services.api.getIssue(id, name),
  );
  const [areqDetail] = createResource(
    () => (detailKey()?.[0] === 'areqs' ? detailKey() : undefined),
    ([, id, areqId]) => services.api.getAreq(id, areqId),
  );
  const detail = () => (opts.tab() === 'issues' ? issueDetail : areqDetail);

  const onKey = (key: string, typing: boolean): KeyOutcome => {
    if (typing) {
      if (key === 'Escape') {
        setQueries(prev => ({ ...prev, [opts.tab()]: '' }));
        return 'handled';
      }
      return null;
    }
    switch (key) {
      case 'j':
      case 'ArrowDown':
        move(1);
        return 'handled';
      case 'k':
      case 'ArrowUp':
        move(-1);
        return 'handled';
      case '/':
        return 'focus-search';
      case 'Escape':
        if (!query()) return null;
        setQueries(prev => ({ ...prev, [opts.tab()]: '' }));
        return 'handled';
      case '[':
        setTab('issues');
        return 'handled';
      case ']':
        setTab('areqs');
        return 'handled';
      default:
        return null;
    }
  };

  return {
    workspaceId: opts.workspaceId,
    tab: opts.tab,
    setTab,
    issueList: issuesLoaded,
    areqList: areqsLoaded,
    loading: () => list().loading,
    error: () => (list().error ? message(list().error) : null),
    query,
    setQuery: q => setQueries(prev => ({ ...prev, [opts.tab()]: q })),
    statuses,
    toggleStatus: status => {
      const next = new Set(statuses());
      if (next.has(status)) next.delete(status);
      else next.add(status);
      setStatuses(next);
    },
    showAllStatuses: () => setStatuses(new Set()),
    issueStatusOptions: () => statusOptions(ISSUE_STATUS_ORDER, issuesLoaded()?.items ?? []),
    areqStatusOptions: () => statusOptions(AREQ_STATUS_ORDER, areqsLoaded()?.items ?? []),
    issueSort,
    setIssueSort,
    areqSort,
    setAreqSort,
    issues,
    areqs,
    keys,
    selected: opts.item,
    select,
    move,
    issueDetail: () => (issueDetail.error ? undefined : issueDetail()),
    areqDetail: () => (areqDetail.error ? undefined : areqDetail()),
    detailLoading: () => detail().loading,
    detailError: () => (detail().error ? message(detail().error) : null),
    onKey,
    hrefFor,
    menuSections: services.menuSections,
    workspaceSwitcher: services.workspaceSwitcher,
  };
}
