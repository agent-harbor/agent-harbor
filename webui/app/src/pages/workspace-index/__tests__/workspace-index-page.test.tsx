/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's browse page (specs/Workspace-Index.md, WSIX-AREQ4):
 * the production View and ViewModel over this repository's own generated
 * index, with navigation captured the way the route's router would apply it.
 *
 * Mock justification: the page's API is the stand-in over the generated data
 * (`stand-ins/workspace-index.ts`), because the REST endpoints are not
 * implemented yet (Workspace-Index.md § Implementation Status); the client's
 * request construction is tested in js-libs/rest-client. The top bar search
 * box is given no session search here (its sources are the tree's
 * conversations), since only its shortcuts are tested; the box itself is
 * tested in `SessionSearchBox.test.tsx` and, on this page, in the Playwright
 * spec `session-search-box.spec.ts`.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { WorkspaceIndexPageView } from '../WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../workspace-index-page-vm';
import type { WorkspaceIndexApi } from '../services';
import { AGENT_HARBOR_INDEX, standInWorkspaceIndexApi } from '../../../stand-ins/workspace-index';
import {
  isWorkspaceIndexTab,
  workspaceIndexHref,
  type WorkspaceIndexTab,
} from '../../../viewmodel/workspace-index-vm';
import {
  EMPTY_INDEX_SUMMARY,
  STORY_WORKSPACES,
  createFakeWorkspaceSwitcher,
} from '../../../stand-ins/workspaces';
import type { Workspace } from '@agent-harbor/rest-client';

function renderPage(
  tab: WorkspaceIndexTab,
  item?: string,
  workspaceId = 'ws-agent-harbor',
  sidebars?: { left?: boolean; right?: boolean },
  api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
) {
  const [currentTab, setTab] = createSignal(tab);
  const [currentItem, setItem] = createSignal(item);
  const visits: string[] = [];
  render(() => {
    const navigate = (path: string) => {
      visits.push(path);
      const url = new URL(path, 'http://test.local');
      const segment = url.pathname.split('/').pop();
      if (isWorkspaceIndexTab(segment)) setTab(segment);
      setItem(url.searchParams.get('item') ?? undefined);
    };
    const vm = createWorkspaceIndexPageVM(
      {
        api,
        navigate,
        sidebar: createStandInWorkspaceSidebarServices({
          tree: createFixtureHomeApi(),
          navigate,
          pollMs: 0,
        }),
      },
      {
        workspaceId: () => workspaceId,
        tab: currentTab,
        item: currentItem,
        ...(sidebars ? { sidebars } : {}),
      },
    );
    return (
      <MetaProvider>
        <WorkspaceIndexPageView vm={vm} />
      </MetaProvider>
    );
  });
  return { visits, item: currentItem, tab: currentTab };
}

/** The issues tab of this repository's workspace over `api`. */
const renderPageWith = (api: WorkspaceIndexApi) =>
  renderPage('issues', undefined, 'ws-agent-harbor', undefined, api);

const rows = () => screen.queryAllByTestId('workspace-index-row');
const press = (key: string) => fireEvent.keyDown(document, { key });
const filterInput = () => screen.getByTestId('workspace-index-filter-input') as HTMLInputElement;

afterEach(cleanup);

describe('workspace index page', () => {
  it('wsix_areq4_opens_on_the_live_issues_with_the_filter_written_out', async () => {
    renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    const live = AGENT_HARBOR_INDEX.issues.filter(i => i.status !== 'nonconforming');
    expect(rows()).toHaveLength(live.length);
    expect(filterInput().value).toBe('!filed,provisional,open,in_progress');
  });

  it('wsix_areq4_the_filter_box_narrows_the_listing', async () => {
    renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    fireEvent.input(filterInput(), { target: { value: '!nonconforming' } });
    await waitFor(() =>
      expect(rows()).toHaveLength(
        AGENT_HARBOR_INDEX.issues.filter(i => i.status === 'nonconforming').length,
      ),
    );
  });

  it('wsix_areq4_the_top_bar_search_is_the_global_search', async () => {
    renderPage('issues');
    const top = screen.getByTestId('workspace-index-top-bar');
    expect(within(top).getByTestId('session-search')).toBeTruthy();
    expect(within(top).queryByTestId('workspace-index-filter-input')).toBeNull();
  });

  it('hss_areq9_the_search_shortcuts_focus_the_top_bar_box_and_not_the_listing', async () => {
    const page = renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(1));
    const input = within(screen.getByTestId('workspace-index-top-bar')).getByTestId(
      'session-search-input',
    ) as HTMLInputElement;
    expect(input.placeholder.endsWith('Type ? for help')).toBe(true);
    // Ctrl+K is not the listing's `k` (the previous card).
    fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true });
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe('');
    expect(page.item()).toBeUndefined();
    input.blur();
    fireEvent.keyDown(document.body, { key: 'K', ctrlKey: true, shiftKey: true });
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe('title:');
    // Not in the listing's filter box: its keys are its own.
    const filter = filterInput();
    filter.focus();
    fireEvent.keyDown(filter, { key: 'k', ctrlKey: true });
    expect(document.activeElement).toBe(filter);
  });

  it('wsix_areq4_keyboard_moves_the_selection_and_the_sidebar_shows_the_file', async () => {
    const page = renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(1));
    press('j');
    const first = page.item();
    expect(first).toBeDefined();
    press('j');
    expect(page.item()).not.toBe(first);
    press('k');
    expect(page.item()).toBe(first);
    expect(page.visits.at(-1)).toBe(
      `/workspaces/ws-agent-harbor/issues?item=${encodeURIComponent(first!)}`,
    );
    const sidebar = screen.getByTestId('workspace-index-detail');
    const detail = await within(sidebar).findByTestId('workspace-index-issue-detail');
    const issue = AGENT_HARBOR_INDEX.issues.find(i => i.name === first)!;
    expect(within(detail).getAllByRole('heading', { level: 2 })[0]!.textContent).toBe(issue.title);
  });

  it('wsix_areq4_slash_focuses_the_filter_and_brackets_switch_tabs', async () => {
    const page = renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    press('/');
    expect(document.activeElement).toBe(filterInput());
    (document.activeElement as HTMLElement).blur();
    press(']');
    expect(page.tab()).toBe('areqs');
    press('[');
    expect(page.tab()).toBe('issues');
  });

  it('wsix_areq4_an_areq_shows_its_card_its_milestones_and_its_spec_section', async () => {
    const areq = AGENT_HARBOR_INDEX.areqs.find(
      a => a.status === 'planned' && a.milestones.length > 0,
    )!;
    renderPage('areqs', areq.id);
    const detail = await screen.findByTestId('workspace-index-areq-detail');
    expect(within(detail).getByText(`${areq.specPath}:${areq.line}`)).toBeTruthy();
    expect(within(detail).getByText(areq.milestones[0]!.id)).toBeTruthy();
    expect(within(detail).getByText(/Spec section:/)).toBeTruthy();
  });

  it('wsix_areq4_without_the_right_sidebar_a_click_on_a_card_opens_the_sidebar_with_it', async () => {
    const issue = AGENT_HARBOR_INDEX.issues.find(i => i.status === 'open')!;
    const page = renderPage('issues', undefined, 'ws-agent-harbor', { left: false, right: false });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.queryByTestId('workspace-index-detail')).toBeNull();
    const card = document.getElementById(
      `wsix-card-${issue.name.replace(/[^A-Za-z0-9_-]/g, '_')}`,
    )!;
    fireEvent.click(card);
    expect(page.item()).toBe(issue.name);
    // The right sidebar opens with the item; nothing opens in the list.
    const sidebar = await screen.findByTestId('workspace-index-detail');
    expect(await within(sidebar).findByTestId('workspace-index-issue-detail')).toBeTruthy();
    expect(within(screen.getByTestId('workspace-index-list')).queryByRole('article')).toBeNull();
    // A second click on the selected card keeps it selected and the sidebar open.
    fireEvent.click(card);
    expect(page.item()).toBe(issue.name);
    expect(screen.getByTestId('workspace-index-detail')).toBeTruthy();
  });

  it('wsix_areq4_enter_on_the_selected_card_opens_the_sidebar_only_from_the_list', async () => {
    const areq = AGENT_HARBOR_INDEX.areqs[0]!;
    renderPage('areqs', areq.id, 'ws-agent-harbor', { right: false });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.queryByTestId('workspace-index-detail')).toBeNull();
    // Enter elsewhere (here the document body) is not the list's.
    press('Enter');
    expect(screen.queryByTestId('workspace-index-detail')).toBeNull();
    const list = screen.getByTestId('workspace-index-list');
    list.focus();
    fireEvent.keyDown(list, { key: 'Enter' });
    const sidebar = await screen.findByTestId('workspace-index-detail');
    expect(await within(sidebar).findByTestId('workspace-index-areq-detail')).toBeTruthy();
  });

  it('wsi_45_says_so_when_the_server_does_not_host_the_workspace', async () => {
    renderPage('issues', undefined, 'ws-elsewhere');
    const notice = await screen.findByTestId('workspace-index-unavailable');
    expect(within(notice).getByText(/does not host the checkout of ws-elsewhere/)).toBeTruthy();
    // A 409 cannot be retried; the count and the hint are absent, the filter disabled.
    expect(within(notice).queryByTestId('workspace-index-retry')).toBeNull();
    expect(screen.getByTestId('workspace-index-count').textContent).toBe('');
    expect(screen.queryByText(/or move with j and k/)).toBeNull();
    expect(filterInput().matches(':disabled')).toBe(true);
  });

  it('wsi_45_offers_retry_when_the_request_failed', async () => {
    let calls = 0;
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => {
        calls += 1;
        if (calls === 1) throw new Error('network down');
        return api.listIssues(id);
      },
    });
    fireEvent.click(await screen.findByTestId('workspace-index-retry'));
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(/^\d+ of \d+ issues$/);
  });

  it('a_truncated_issue_list_shows_the_index_limit', async () => {
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    // WSI-13: the count says the list is the index's first 5,000 files.
    expect(screen.getByTestId('workspace-index-count').textContent).toBe(
      `${rows().length} of the first 5,000 indexed`,
    );
    const notice = screen.getByTestId('workspace-index-truncated');
    expect(notice.textContent).toMatch(/other files are not indexed/);
    expect(notice.textContent).toMatch(/no filter can find them/);
    // Under the toolbar, above the cards.
    const toolbar = screen.getByTestId('workspace-index-filter-input').closest('fieldset')!;
    expect(toolbar.compareDocumentPosition(notice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(
      notice.compareDocumentPosition(screen.getByTestId('workspace-index-list')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('a truncated AREQ list keeps its total, and the notice follows the tab', async () => {
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    // The issues answer is whole: no notice.
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
    fireEvent.click(screen.getByTestId('workspace-index-tab-areqs'));
    await waitFor(() =>
      expect(screen.getByTestId('workspace-index-count').textContent).toMatch(
        /^\d+ of \d+ AREQs in the first 5,000 indexed files$/,
      ),
    );
    expect(screen.getByTestId('workspace-index-truncated')).toBeTruthy();
    fireEvent.click(screen.getByTestId('workspace-index-tab-issues'));
    await waitFor(() => expect(screen.queryByTestId('workspace-index-truncated')).toBeNull());
  });

  it('an untruncated list shows N of M and no index-limit notice', async () => {
    renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(/^\d+ of \d+ issues$/);
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
  });

  it('wsi_42_shows_card_skeletons_and_no_count_while_loading', async () => {
    renderPageWith({
      ...standInWorkspaceIndexApi(),
      listIssues: () => new Promise(() => {}),
    });
    expect(await screen.findByTestId('workspace-index-loading')).toBeTruthy();
    expect(screen.getByTestId('workspace-index-count').textContent).toBe('');
    expect(screen.queryByText(/or move with j and k/)).toBeNull();
  });
});

// The crumb names the page's workspace (WSIX-AREQ8, WSI-47, WSI-73, TOP-60):
// the Verification test of WBG-M14, its variants and its control.
describe('a_workspace_index_page_names_its_own_workspace_in_the_crumb', () => {
  const A = STORY_WORKSPACES[0]!; // ws-agent-harbor, the selected workspace
  const B = STORY_WORKSPACES[1]!; // ws-client-projects

  /** A workspace's counts, told apart by their numbers: `live` issues, `outstanding` AREQs. */
  const summary = (workspaceId: string, live: number, outstanding: number) => ({
    ...EMPTY_INDEX_SUMMARY,
    workspaceId,
    issues: {
      ...EMPTY_INDEX_SUMMARY.issues,
      live,
      total: live,
      byStatus: { ...EMPTY_INDEX_SUMMARY.issues.byStatus, open: live, nonconforming: 0 },
    },
    areqs: {
      ...EMPTY_INDEX_SUMMARY.areqs,
      outstanding,
      total: outstanding,
      byStatus: { ...EMPTY_INDEX_SUMMARY.areqs.byStatus, approved: outstanding, implemented: 0 },
    },
  });
  const COUNTS: Record<string, ReturnType<typeof summary>> = {
    [A.id]: summary(A.id, 11, 22),
    [B.id]: summary(B.id, 3, 4),
  };

  /** The rejection of a workspace the operator cannot read. */
  const notFound = () =>
    Promise.reject(Object.assign(new Error('workspace not found'), { status: 404 }));

  /**
   * The page for workspace `pageId` (a signal: Back changes it in place, as
   * the route's params do) while A is selected in the switcher, over `api`;
   * the index of each workspace in `unreadable` answers 404.
   */
  function renderCrumbPage(
    pageId: string,
    api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
    unreadable: string[] = [],
  ) {
    const [workspaceId, setWorkspaceId] = createSignal(pageId);
    const switcher = createFakeWorkspaceSwitcher({
      current: A,
      loadIndexSummary: workspace =>
        unreadable.includes(workspace.id)
          ? notFound()
          : Promise.resolve(COUNTS[workspace.id] ?? null),
    });
    render(() => {
      const vm = createWorkspaceIndexPageVM(
        {
          api,
          navigate: () => undefined,
          workspaceSwitcher: switcher,
          sidebar: createStandInWorkspaceSidebarServices({
            tree: createFixtureHomeApi(),
            navigate: () => undefined,
            pollMs: 0,
          }),
        },
        { workspaceId, tab: () => 'issues', item: () => undefined },
      );
      return (
        <MetaProvider>
          <WorkspaceIndexPageView vm={vm} />
        </MetaProvider>
      );
    });
    return { switcher, setWorkspaceId };
  }

  const trigger = () => screen.getByTestId('workspace-switcher-trigger');
  const crumbCounters = () => screen.getByTestId('workspace-crumb-counters');

  /** The crumb names `workspace`. */
  async function expectCrumbNames(workspace: Workspace) {
    await waitFor(() =>
      expect(trigger().getAttribute('aria-label')).toBe(`Workspace: ${workspace.name}`),
    );
    expect(screen.getByTestId('workspace-switcher-name').textContent).toBe(workspace.name);
  }

  /** The crumb names `workspace` and shows its counts, each a link to its own pages. */
  async function expectCrumbFor(workspace: Workspace) {
    await expectCrumbNames(workspace);
    const counts = COUNTS[workspace.id]!;
    const issues = await within(crumbCounters()).findByTestId('workspace-counter-issues');
    const areqs = within(crumbCounters()).getByTestId('workspace-counter-areqs');
    await waitFor(() => expect(issues.textContent).toContain(String(counts.issues.live)));
    expect(areqs.textContent).toContain(String(counts.areqs.outstanding));
    expect(issues.closest('a')?.getAttribute('href')).toBe(
      workspaceIndexHref(workspace.id, 'issues'),
    );
    expect(areqs.closest('a')?.getAttribute('href')).toBe(
      workspaceIndexHref(workspace.id, 'areqs'),
    );
  }

  /** The switcher's selection is still A, and its popup marks A as the current row. */
  function expectSelectionStaysA(switcher: ReturnType<typeof createFakeWorkspaceSwitcher>) {
    expect(switcher.current?.()?.id).toBe(A.id);
    fireEvent.click(trigger());
    const popup = screen.getByTestId('workspace-switcher-popup');
    const current = within(popup)
      .getAllByRole('button')
      .filter(row => row.getAttribute('aria-current') === 'true');
    expect(current.map(row => row.textContent)).toEqual([expect.stringContaining(A.name)]);
    fireEvent.keyDown(document, { key: 'Escape' });
  }

  it("in a fresh tab on B's page (no selection change before it)", async () => {
    const { switcher } = renderCrumbPage(B.id);
    await expectCrumbFor(B);
    expectSelectionStaysA(switcher);
  });

  it("after Back from B's page to A's and forward again, the crumb follows the page", async () => {
    const { switcher, setWorkspaceId } = renderCrumbPage(B.id);
    await expectCrumbFor(B);
    setWorkspaceId(A.id);
    await expectCrumbFor(A);
    setWorkspaceId(B.id);
    await expectCrumbFor(B);
    expectSelectionStaysA(switcher);
  });

  it("with B's index answering 404: the page's unavailable state, B named without counters, A selected", async () => {
    const api = standInWorkspaceIndexApi();
    const { switcher } = renderCrumbPage(
      B.id,
      { ...api, listIssues: notFound, listAreqs: notFound },
      [B.id],
    );
    expect(await screen.findByTestId('workspace-index-unavailable')).toBeTruthy();
    await expectCrumbNames(B);
    // The counts cannot be had: nothing, not `0` nor A's (WSIX-AREQ2, TOP-62).
    await waitFor(() => expect(crumbCounters().dataset['state']).toBe('unavailable'));
    expect(within(crumbCounters()).queryByTestId('workspace-counters')).toBeNull();
    expectSelectionStaysA(switcher);
  });

  it("a counter link in the popup leads to B's page without selecting B", async () => {
    const { switcher } = renderCrumbPage(A.id);
    await expectCrumbFor(A);
    fireEvent.click(trigger());
    const rowB = within(screen.getByTestId('workspace-switcher-popup'))
      .getAllByTestId('workspace-switcher-row')
      .find(row => row.textContent?.includes(B.name))!;
    const link = (await within(rowB).findByTestId('workspace-counter-issues')).closest('a')!;
    expect(link.getAttribute('href')).toBe(workspaceIndexHref(B.id, 'issues'));
    fireEvent.click(link);
    expect(switcher.current?.()?.id).toBe(A.id);
  });

  it("control: the selected workspace's own page names it", async () => {
    const { switcher } = renderCrumbPage(A.id);
    await expectCrumbFor(A);
    expectSelectionStaysA(switcher);
  });
});
