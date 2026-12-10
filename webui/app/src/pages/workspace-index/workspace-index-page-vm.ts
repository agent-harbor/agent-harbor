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

import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  on,
  onCleanup,
  type Accessor,
} from 'solid-js';
import type {
  Workspace,
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqList,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueList,
} from '@agent-harbor/rest-client';
import type { FilterCompletionLanguage } from '@agent-harbor/webui-shared/lib/history-completion';

import { createBrowseShellVM } from '../../components/browse-page/browse-shell-vm';
import { cardListKey, type KeyOutcome } from '../../components/browse-page/card-list-keys';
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
import { pageWorkspace, resolveWorkspaces } from '../../viewmodel/workspace-switcher-services';
import type { WorkspaceIndexServices } from './services';

export interface WorkspaceIndexPageOptions {
  workspaceId: Accessor<string>;
  tab: Accessor<WorkspaceIndexTab>;
  /** The selected issue name or AREQ id, from `?item=`. */
  item: Accessor<string | undefined>;
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
}

export type { KeyOutcome };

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
  /** The current tab's loaded answer; absent while it loads the first time or failed. */
  const loaded = (): WorkspaceIssueList | WorkspaceAreqList | undefined =>
    opts.tab() === 'issues' ? issuesLoaded() : areqsLoaded();

  // The page's workspace, which the crumb names though it may not be the
  // selected one (WSIX-AREQ8): the switcher's entry, else the one read by id.
  const switcher = services.workspaceSwitcher;
  const listedWorkspaces = () => resolveWorkspaces(switcher).workspaces;
  // A signal, not a resource: the read never suspends the page, and the crumb
  // names the id until (or unless) it answers.
  const [readWorkspace, setReadWorkspace] = createSignal<Pick<Workspace, 'id' | 'name'> | null>(
    null,
  );
  createEffect(
    on(opts.workspaceId, id => {
      const load = switcher?.loadWorkspace;
      if (!load || listedWorkspaces().some(w => w.id === id)) return;
      let current = true;
      onCleanup(() => (current = false));
      // A rejection (404, 409) leaves the id as the name.
      void Promise.resolve()
        .then(() => load(id))
        .then(
          found => current && setReadWorkspace(found),
          () => undefined,
        );
    }),
  );
  const shownWorkspace = createMemo(() =>
    pageWorkspace(listedWorkspaces(), opts.workspaceId(), readWorkspace()),
  );

  // The task page's layout: the left sidebar is its task list, the right one
  // its files column, here the selected item's contents (browse-shell-vm.ts).
  const shell = createBrowseShellVM(services, opts.sidebars ? { sidebars: opts.sidebars } : {});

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
    shell.showContents();
  };

  /**
   * A key press. `typing` is a key typed into a field; `columns` is how many
   * cards a grid row holds (1 in the single-column list).
   */
  const onKey = (key: string, typing: boolean, columns = 1): KeyOutcome => {
    const listed = cardListKey(key, typing, columns, {
      move,
      // The selected card's Enter (the View passes it only from the list).
      open: () => {
        const item = opts.item();
        if (item) open(item);
        return !!item;
      },
      clear: () => {
        if (!opts.item()) return false;
        select(undefined);
        return true;
      },
      filter: true,
    });
    if (listed !== undefined) return listed;
    switch (key) {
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
    /**
     * The current tab's list answer stopped at the index's bound
     * (`truncated`, WSI-13): other files of the workspace are not indexed.
     */
    truncated: () => loaded()?.truncated === true,
    /** The current tab's loaded answer (its `items` are the count's total). */
    loaded,
    loading: () => list().loading,
    error: () => (list().error ? message(list().error) : null),
    /** Why the listing is missing: the server does not host the checkout, or the request failed. */
    unavailable: (): 'not-hosted' | 'failed' | null =>
      list().error ? (notHosted(list().error) ? 'not-hosted' : 'failed') : null,
    /** Asks for the current tab's listing again (after a failed request). */
    retry: () => void (opts.tab() === 'issues' ? refetchIssues() : refetchAreqs()),
    pageWorkspace: shownWorkspace,
    /** The workspace's name, as the crumb names it (WSIX-AREQ8). */
    workspaceName: () => shownWorkspace().name,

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

    ...shell,

    onKey,
    hrefFor,
  };
  return vm;
}

export type WorkspaceIndexPageVM = ReturnType<typeof createWorkspaceIndexPageVM>;
export type { WorkspaceAreq, WorkspaceIssue };
