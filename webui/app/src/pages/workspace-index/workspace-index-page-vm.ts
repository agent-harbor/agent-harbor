/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index page's ViewModel (specs/Workspace-Index.md, WSIX-AREQ4):
 * the task page's layout (the left sidebar, the centre column, the right
 * sidebar), the two listings with their filter box and sort, the selected item
 * (kept in the URL as `?item=`) and its detail, the top bar's global search,
 * and the keyboard. The detail shows in the right sidebar; opening an item (a
 * click on its card, Enter) while that sidebar is hidden opens it (the
 * operator, 2026-11-24: "This should just open the sidebar").
 * It reaches the world only through {@link WorkspaceIndexServices}.
 */

import { createMemo, createResource, createSignal, type Accessor } from 'solid-js';
import {
  createShownSidebars,
  createSidebarPreference,
} from '@agent-harbor/webui-shared/lib/sidebar-preference';
import { sidebarsStartHidden } from '@agent-harbor/webui-shared/lib/shell-layout';
import type {
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqList,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueList,
} from '@agent-harbor/rest-client';
import type { SearchCompletion } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import type { FilterCompletionLanguage } from '@agent-harbor/webui-shared/lib/history-completion';

import { createWorkspaceSidebarVM } from '../../components/sidebar/workspace-sidebar-vm';
import { treeSearchCompletions } from '../../components/sidebar/tree-search';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';
import {
  DEFAULT_AREQ_FILTER,
  DEFAULT_ISSUE_FILTER,
  areqFilterLanguage,
  filterAreqs,
  filterIssues,
  issueFilterLanguage,
  moveSelection,
  sortAreqs,
  sortIssues,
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
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
}

/** What a key press did: the View focuses the filter box for `focus-filter`. */
export type KeyOutcome = 'handled' | 'focus-filter' | null;

/** The server does not host the workspace's checkout (`409`): retrying cannot help. */
const notHosted = (error: unknown) =>
  typeof error === 'object' && error !== null && (error as { status?: unknown }).status === 409;

const message = (error: unknown) =>
  error instanceof Error ? error.message : typeof error === 'string' ? error : 'unavailable';

export function createWorkspaceIndexPageVM(
  services: WorkspaceIndexServices,
  opts: WorkspaceIndexPageOptions,
) {
  const [issueList, { refetch: refetchIssues }] = createResource(opts.workspaceId, id =>
    services.api.listIssues(id),
  );
  const [areqList, { refetch: refetchAreqs }] = createResource(opts.workspaceId, id =>
    services.api.listAreqs(id),
  );
  // A resource read in its error state throws; these read it as absent.
  const issuesLoaded = (): WorkspaceIssueList | undefined =>
    issueList.error ? undefined : issueList();
  const areqsLoaded = (): WorkspaceAreqList | undefined =>
    areqList.error ? undefined : areqList();
  const list = () => (opts.tab() === 'issues' ? issueList : areqList);

  // The task page's layout: the left sidebar is its task list, the right one
  // its files column, here the selected item's contents.
  // As the user keeps them on every page (TOP-66, `ui.sidebar.*`). A window
  // too narrow for both sidebars beside the centre starts with both hidden
  // (the cards alone), and the width hides them without changing the choice;
  // widening shows them again (shell-layout.ts, WUI-SH-12).
  const sidebars = createShownSidebars(
    createSidebarPreference('left', opts.sidebars?.left),
    createSidebarPreference('right', opts.sidebars?.right),
    !opts.sidebars && sidebarsStartHidden(),
  );
  const treeVisible = sidebars.left.shown;
  const setTreeVisible = sidebars.left.set;
  const detailVisible = sidebars.right.shown;
  const setDetailVisible = sidebars.right.set;
  const [fullWidth, setFullWidth] = createSignal<'left' | 'right' | null>(null);
  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: treeVisible(),
      initialFilesVisible: detailVisible(),
    });
  const sidebar = createWorkspaceSidebarVM(services.sidebar, {
    selection: () => null,
    fullWidth: () => fullWidth() === 'left',
  });

  // Each tab keeps its own filter and sort while the page is open.
  const [filters, setFilters] = createSignal<Record<WorkspaceIndexTab, string>>({
    issues: DEFAULT_ISSUE_FILTER,
    areqs: DEFAULT_AREQ_FILTER,
  });
  const [issueSort, setIssueSort] = createSignal<IssueSort>('recorded');
  const [areqSort, setAreqSort] = createSignal<AreqSort>('id');
  const filter = () => filters()[opts.tab()];
  const setFilter = (text: string) => setFilters(prev => ({ ...prev, [opts.tab()]: text }));

  const issues = createMemo(() =>
    sortIssues(filterIssues(issuesLoaded()?.items ?? [], filters().issues), issueSort()),
  );
  const areqs = createMemo(() =>
    sortAreqs(filterAreqs(areqsLoaded()?.items ?? [], filters().areqs), areqSort()),
  );
  const keys = createMemo(() =>
    opts.tab() === 'issues' ? issues().map(i => i.name) : areqs().map(a => a.id),
  );
  const filterLanguage = createMemo<FilterCompletionLanguage>(() =>
    opts.tab() === 'issues'
      ? issueFilterLanguage(issuesLoaded()?.items ?? [])
      : areqFilterLanguage(areqsLoaded()?.items ?? []),
  );

  const hrefFor = (tab: WorkspaceIndexTab, item?: string) =>
    workspaceIndexHref(opts.workspaceId(), tab, item);
  const select = (key: string | undefined) =>
    services.navigate(hrefFor(opts.tab(), key), { replace: true });
  /** Moves the selection; `columns` rows at a time for the grid's up and down. */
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

  /**
   * Opens an item: selects it and shows the right sidebar with its contents,
   * whether or not the sidebar was shown (WSIX-AREQ4, amended 2026-11-24: no
   * accordion). A maximized left sidebar is restored so the contents show.
   */
  const open = (key: string) => {
    if (key !== opts.item()) select(key);
    if (fullWidth() === 'left') setFullWidth(null);
    setDetailVisible(true);
  };

  /**
   * A key press. `typing` is a key typed into a field; `columns` is how many
   * cards a grid row holds (1 in the single-column list).
   */
  const onKey = (key: string, typing: boolean, columns = 1): KeyOutcome => {
    if (typing) return null;
    switch (key) {
      case 'j':
      case 'ArrowRight':
        move(1);
        return 'handled';
      case 'k':
      case 'ArrowLeft':
        move(-1);
        return 'handled';
      case 'ArrowDown':
        move(columns);
        return 'handled';
      case 'ArrowUp':
        move(-columns);
        return 'handled';
      case '/':
        return 'focus-filter';
      case 'Enter': {
        // The selected card's Enter (the View passes it only from the list).
        const item = opts.item();
        if (!item) return null;
        open(item);
        return 'handled';
      }
      case 'Escape':
        if (!opts.item()) return null;
        select(undefined);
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

  const vm = {
    workspaceId: opts.workspaceId,
    tab: opts.tab,
    setTab,
    issueList: issuesLoaded,
    areqList: areqsLoaded,
    loading: () => list().loading,
    error: () => (list().error ? message(list().error) : null),
    /** Why the listing is missing: the server does not host the checkout, or the request failed. */
    unavailable: (): 'not-hosted' | 'failed' | null =>
      list().error ? (notHosted(list().error) ? 'not-hosted' : 'failed') : null,
    /** Asks for the current tab's listing again (after a failed request). */
    retry: () => void (opts.tab() === 'issues' ? refetchIssues() : refetchAreqs()),
    /** The workspace's name, as the switcher knows it (the page's id otherwise). */
    workspaceName: () =>
      services.workspaceSwitcher?.workspaces?.().find(w => w.id === opts.workspaceId())?.name ??
      opts.workspaceId(),

    filter,
    setFilter,
    filterLanguage,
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
    issueDetail: (): WorkspaceIssueDetail | undefined =>
      issueDetail.error ? undefined : issueDetail(),
    areqDetail: (): WorkspaceAreqDetail | undefined =>
      areqDetail.error ? undefined : areqDetail(),
    detailLoading: () => detail().loading,
    detailError: () => (detail().error ? message(detail().error) : null),
    open,

    layout,
    sidebar,
    toggleTree: () => setTreeVisible(v => !v),
    toggleDetail: () => setDetailVisible(v => !v),
    /** The shell hid a sidebar for the width; the user's choice stays. */
    hideSidebar: sidebars.onSidebarHide,
    /** The window is wide enough again: what the width hid shows again. */
    sidebarsFit: sidebars.onSidebarsFit,
    fullWidth,
    setFullWidth,

    /** The top bar's global search: the conversations and sessions, as on the home page. */
    searchCompletions: (query: string): Promise<SearchCompletion[]> =>
      treeSearchCompletions(services.sidebar.tree, query),
    openSearchCompletion: (completion: SearchCompletion) => services.navigate(completion.id),

    onKey,
    hrefFor,
    menuSections: services.menuSections as Accessor<NavSection[]> | undefined,
    workspaceSwitcher: services.workspaceSwitcher as WorkspaceSwitcherServices | undefined,
  };
  return vm;
}

export type WorkspaceIndexPageVM = ReturnType<typeof createWorkspaceIndexPageVM>;
export type { WorkspaceAreq, WorkspaceIssue };
