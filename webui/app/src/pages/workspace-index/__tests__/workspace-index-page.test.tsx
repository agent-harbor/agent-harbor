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
import type { Workspace } from '@agent-harbor/rest-client';

import {
  AGENT_HARBOR_INDEX,
  PLATFORM_INDEX,
  standInWorkspaceIndexApi,
} from '../../../stand-ins/workspace-index';
import { STORY_WORKSPACES } from '../../../stand-ins/workspaces';
import type { WorkspaceSwitcherServices } from '../../../viewmodel/workspace-switcher-services';
import {
  isWorkspaceIndexTab,
  workspaceIndexHref,
  type WorkspaceIndexTab,
} from '../../../viewmodel/workspace-index-vm';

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

/**
 * The crumb's workspace item on a workspace's own index page (WSIX-AREQ8,
 * WSI-47, WSI-73, TOP-60): the page's workspace, with its name and counters,
 * while the selected workspace stays as it was.
 */
describe('the crumb on a workspace index page', () => {
  const A = STORY_WORKSPACES.find(w => w.id === 'ws-agent-harbor')!;
  const B: Workspace = {
    id: 'ws-platform',
    name: 'platform',
    slug: 'platform',
    repoCount: 1,
    createdAt: '2026-11-01T00:00:00Z',
    isDefault: false,
  };
  /** B's counts differ from A's (A's are this repository's own). */
  const B_SUMMARY = {
    ...PLATFORM_INDEX!.summary,
    workspaceId: B.id,
    issues: { ...PLATFORM_INDEX!.summary.issues, live: 7 },
    areqs: { ...PLATFORM_INDEX!.summary.areqs, outstanding: 3 },
  };

  /** The page for `pageWorkspace` with A selected; `switches` records every selection change. */
  function renderCrumbPage(
    pageWorkspace: () => string,
    api = standInWorkspaceIndexApi(),
    bSummary: () => Promise<typeof B_SUMMARY | null> = async () => B_SUMMARY,
  ) {
    const [current, setCurrent] = createSignal<Workspace>(A);
    const switches: string[] = [];
    const switcher: WorkspaceSwitcherServices = {
      workspaces: () => [A, B],
      current,
      onSwitch: workspace => {
        switches.push(workspace.id);
        setCurrent(workspace);
      },
      loadIndexSummary: async workspace =>
        workspace.id === A.id
          ? AGENT_HARBOR_INDEX.summary
          : workspace.id === B.id
            ? bSummary()
            : null,
    };
    render(() => {
      const navigate = () => {};
      const vm = createWorkspaceIndexPageVM(
        {
          api,
          navigate,
          workspaceSwitcher: switcher,
          sidebar: createStandInWorkspaceSidebarServices({
            tree: createFixtureHomeApi(),
            navigate,
            pollMs: 0,
          }),
        },
        { workspaceId: pageWorkspace, tab: () => 'issues', item: () => undefined },
      );
      return (
        <MetaProvider>
          <WorkspaceIndexPageView vm={vm} />
        </MetaProvider>
      );
    });
    return { current, switches };
  }

  const trigger = () => screen.getByTestId('workspace-switcher-trigger');
  const crumbCounter = (which: 'issues' | 'areqs') =>
    within(screen.getByTestId('workspace-crumb-counters')).getByTestId(
      `workspace-counter-${which}`,
    );

  /** The crumb names `ws` and shows its counters, linking to its pages. */
  async function expectCrumbNames(ws: Workspace, live: number, outstanding: number) {
    expect(trigger().getAttribute('aria-label')).toBe(`Workspace: ${ws.name}`);
    expect(screen.getByTestId('workspace-switcher-name').textContent).toBe(ws.name);
    // The digits exactly: B's 3 is a substring of A's 430.
    await waitFor(() => expect(crumbCounter('issues').textContent?.trim()).toBe(String(live)));
    expect(crumbCounter('areqs').textContent?.trim()).toBe(String(outstanding));
    expect(crumbCounter('issues').getAttribute('href')).toBe(workspaceIndexHref(ws.id, 'issues'));
    expect(crumbCounter('areqs').getAttribute('href')).toBe(workspaceIndexHref(ws.id, 'areqs'));
  }

  /** The popup's current row is the selected workspace. */
  function expectSelected(ws: Workspace) {
    fireEvent.click(trigger());
    const popup = screen.getByTestId('workspace-switcher-popup');
    const currentRows = within(popup)
      .getAllByRole('button')
      .filter(b => b.getAttribute('aria-current') === 'true');
    expect(currentRows).toHaveLength(1);
    expect(currentRows[0]!.textContent).toContain(ws.name);
    fireEvent.keyDown(document, { key: 'Escape' });
  }

  it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
    // A fresh tab on B's page: no selection change came first.
    const { current, switches } = renderCrumbPage(() => B.id);
    await expectCrumbNames(B, 7, 3);
    expect(current().id).toBe(A.id);
    expectSelected(A);
    expect(switches).toEqual([]);
  });

  it('names the page workspace again after Back from B to A', async () => {
    const [page, setPage] = createSignal(B.id);
    const { current, switches } = renderCrumbPage(page);
    await expectCrumbNames(B, 7, 3);
    setPage(A.id);
    await expectCrumbNames(
      A,
      AGENT_HARBOR_INDEX.summary.issues.live,
      AGENT_HARBOR_INDEX.summary.areqs.outstanding,
    );
    expect(current().id).toBe(A.id);
    expect(switches).toEqual([]);
  });

  it("names B and keeps A selected when B's index answers 404", async () => {
    const notFound = Object.assign(new Error('404 Not Found'), { status: 404 });
    const api: WorkspaceIndexApi = {
      ...standInWorkspaceIndexApi(),
      listIssues: () => Promise.reject(notFound),
      listAreqs: () => Promise.reject(notFound),
    };
    const { current, switches } = renderCrumbPage(() => B.id, api);
    expect(await screen.findByTestId('workspace-index-retry')).toBeTruthy();
    await expectCrumbNames(B, 7, 3);
    expect(current().id).toBe(A.id);
    expect(switches).toEqual([]);
  });

  it("shows no counters, not the selected workspace's, when B's counts cannot be had", async () => {
    const { current } = renderCrumbPage(
      () => B.id,
      standInWorkspaceIndexApi(),
      () => Promise.reject(new Error('404 Not Found')),
    );
    expect(trigger().getAttribute('aria-label')).toBe(`Workspace: ${B.name}`);
    const counters = screen.getByTestId('workspace-crumb-counters');
    await waitFor(() => expect(counters.getAttribute('data-state')).toBe('unavailable'));
    expect(within(counters).queryByTestId('workspace-counter-issues')).toBeNull();
    expect(within(counters).queryByTestId('workspace-counter-areqs')).toBeNull();
    expect(counters.textContent?.trim()).toBe('');
    expect(current().id).toBe(A.id);
  });

  it('control: the page of the selected workspace names it', async () => {
    const { current } = renderCrumbPage(() => A.id);
    await expectCrumbNames(
      A,
      AGENT_HARBOR_INDEX.summary.issues.live,
      AGENT_HARBOR_INDEX.summary.areqs.outstanding,
    );
    expect(current().id).toBe(A.id);
    expectSelected(A);
  });
});
