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
 * spec `session-search-box.spec.ts`. The workspace switcher is the stories'
 * fake (`stand-ins/workspaces.ts`), because the live services hold no
 * selection to observe; the switcher itself is tested in
 * `WorkspaceSwitcher-counters.test.tsx`. The left sidebar is its stand-in over
 * the fixture tree (`stand-ins/sidebar.ts`), tested in its own suites.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';
import type { Workspace } from '@agent-harbor/rest-client';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { WorkspaceIndexPageView } from '../WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../workspace-index-page-vm';
import type { WorkspaceIndexApi } from '../services';
import {
  AGENT_HARBOR_INDEX,
  PLATFORM_INDEX,
  standInIndexSummary,
  standInWorkspaceIndexApi,
} from '../../../stand-ins/workspace-index';
import { STORY_WORKSPACES, createFakeWorkspaceSwitcher } from '../../../stand-ins/workspaces';
import type { WorkspaceSwitcherServices } from '../../../viewmodel/workspace-switcher-services';
import { isWorkspaceIndexTab, type WorkspaceIndexTab } from '../../../viewmodel/workspace-index-vm';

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

  // WSI-13: the index holds at most 5,000 files of each kind; a truncated list
  // answer says so in the count and in a notice under the toolbar.
  it('a_truncated_issue_list_shows_the_index_limit', async () => {
    const api = standInWorkspaceIndexApi();
    const live = AGENT_HARBOR_INDEX.issues.filter(i => i.status !== 'nonconforming').length;
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: true }),
    });
    await waitFor(() => expect(rows()).toHaveLength(live));
    expect(screen.getByTestId('workspace-index-count').textContent).toBe(
      `${live} of the first 5,000 indexed`,
    );
    const notice = screen.getByTestId('workspace-index-truncated');
    expect(notice.textContent).toBe(
      'Only the first 5,000 issue files are indexed: no filter can find the others.',
    );
    // Under the toolbar: after the filter box, before the card list.
    const filter = screen.getByTestId('workspace-index-filter');
    const list = screen.getByTestId('workspace-index-list');
    expect(filter.compareDocumentPosition(notice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(notice.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Control: an untruncated answer shows `N of M` and no notice.
    cleanup();
    renderPage('issues');
    await waitFor(() => expect(rows()).toHaveLength(live));
    expect(screen.getByTestId('workspace-index-count').textContent).toBe(
      `${live} of ${AGENT_HARBOR_INDEX.issues.length} issues`,
    );
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
  });

  it('wsi_13_a_truncated_areq_list_shows_the_index_limit_on_its_tab_only', async () => {
    const api = standInWorkspaceIndexApi();
    const page = renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    // AREQs are counted from the spec files the index holds (WSI-13).
    expect(screen.getByTestId('workspace-index-count').textContent).toBe(
      `${rows().length} of ${AGENT_HARBOR_INDEX.areqs.length.toLocaleString('en-US')} AREQs from the first 5,000 spec files indexed`,
    );
    expect(screen.getByTestId('workspace-index-truncated').textContent).toBe(
      'Only the first 5,000 spec files are indexed: no filter can find the others.',
    );
    // The issue list's answer is whole: its tab shows `N of M` and no notice.
    press('[');
    expect(page.tab()).toBe('issues');
    await waitFor(() =>
      expect(screen.getByTestId('workspace-index-count').textContent).toMatch(
        /^\d+ of \d+ issues$/,
      ),
    );
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
  });

  // WSI-13: AREQ cards come from spec files and can outnumber the 5,000 the
  // index holds; the count keeps the AREQ total, names the files, and never
  // reads as a fraction over the limit, in full or in its narrow form.
  it('wsi_13_a_truncated_areq_list_with_more_areqs_than_the_limit_counts_them_from_the_spec_files', async () => {
    const api = standInWorkspaceIndexApi();
    const card = (await api.listAreqs('ws-agent-harbor')).items[0]!;
    const items = Array.from({ length: 6200 }, (_, i) => ({
      ...card,
      id: `GEN-AREQ${i + 1}`,
      specPath: `specs/Generated-${Math.floor(i / 2)}.md`,
      // Ten outstanding (the default filter's), the rest done.
      status: i < 10 ? ('planned' as const) : ('implemented' as const),
      milestones: [],
    }));
    renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), items, truncated: true }),
    });
    await waitFor(() => expect(rows()).toHaveLength(10));
    const count = screen.getByTestId('workspace-index-count');
    expect(count.textContent).toBe('10 of 6,200 AREQs from the first 5,000 spec files indexed');
    // Below 1024 px the words after the numbers yield; what stays is no fraction of 5,000.
    const narrow = count.cloneNode(true) as HTMLElement;
    narrow.querySelectorAll('[class~="max-lg:sr-only"]').forEach(el => el.remove());
    expect(narrow.textContent).toBe('10 of 6,200');
    expect(count.textContent).not.toMatch(/of (the first )?5,000/);
    expect(screen.getByTestId('workspace-index-truncated').textContent).toBe(
      'Only the first 5,000 spec files are indexed: no filter can find the others.',
    );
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

// WSIX-AREQ8, WSI-47: on a workspace's own index pages the breadcrumb's
// workspace item is that workspace's, with its counters, though it is not the
// selected one; nothing on the page changes the selection.
describe('the crumb names the page workspace (WSIX-AREQ8)', () => {
  const HARBOR = STORY_WORKSPACES.find(w => w.id === 'ws-agent-harbor')!;
  const PLATFORM: Workspace = {
    id: 'ws-platform',
    name: 'platform',
    slug: 'platform',
    repoCount: 1,
    createdAt: '2026-01-15T09:00:00Z',
    isDefault: false,
  };
  const notFound = (what: string) => Object.assign(new Error(`${what} not found`), { status: 404 });

  /** The issues page of `pageId` (a signal: Back changes it) beside `switcher`. */
  function renderCrumbPage(
    pageId: string,
    switcher: WorkspaceSwitcherServices,
    api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
  ) {
    const [workspaceId, setWorkspaceId] = createSignal(pageId);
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
        { workspaceId, tab: () => 'issues', item: () => undefined },
      );
      return (
        <MetaProvider>
          <WorkspaceIndexPageView vm={vm} />
        </MetaProvider>
      );
    });
    return { setWorkspaceId };
  }

  const crumbName = () =>
    within(screen.getByTestId('workspace-index-top-bar')).getByTestId('workspace-switcher-name')
      .textContent;
  const counters = () => screen.getByTestId('workspace-crumb-counters');
  /** The crumb's issue counter, once loaded: its accessible name and its link. */
  async function issueCounter(live: number) {
    const link = await within(counters()).findByRole('link', {
      name: `${live} ${live === 1 ? 'live issue' : 'live issues'}`,
    });
    return link.getAttribute('href');
  }
  /** The row the switcher's popup marks as the selected workspace. */
  function popupCurrent() {
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    const current = within(screen.getByTestId('workspace-switcher-popup'))
      .getAllByRole('button')
      .filter(b => b.getAttribute('aria-current') === 'true');
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    return current.map(b => b.textContent);
  }

  it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
    const live = PLATFORM_INDEX!.summary.issues.live;

    // Selected A (agent-harbor); the page of B (platform).
    const switcher = createFakeWorkspaceSwitcher({
      workspaces: [HARBOR, PLATFORM],
      current: HARBOR,
    });
    const page = renderCrumbPage(PLATFORM.id, switcher);
    await waitFor(() => expect(crumbName()).toBe(PLATFORM.name));
    expect(await issueCounter(live)).toBe('/workspaces/ws-platform/issues');
    expect(
      within(counters())
        .getByRole('link', { name: /outstanding AREQ/ })
        .getAttribute('href'),
    ).toBe('/workspaces/ws-platform/areqs');
    expect(switcher.current!()?.id).toBe(HARBOR.id);
    // The ▾ still opens the popup with the selected workspace as its current row.
    expect(popupCurrent()).toHaveLength(1);
    expect(popupCurrent()[0]).toContain(HARBOR.name);

    // Back from B to A's page: the crumb names A again, with A's counters.
    page.setWorkspaceId(HARBOR.id);
    await waitFor(() => expect(crumbName()).toBe(HARBOR.name));
    expect(await issueCounter(AGENT_HARBOR_INDEX.summary.issues.live)).toBe(
      '/workspaces/ws-agent-harbor/issues',
    );
    expect(switcher.current!()?.id).toBe(HARBOR.id);
    cleanup();

    // A fresh tab: the live switcher lists no workspaces and selects none (the
    // default workspace stands for the selection); the crumb reads B by id and
    // names it, with B's counters, and opening the popup asks for B's counts.
    const summaries: string[] = [];
    renderCrumbPage(PLATFORM.id, {
      loadIndexSummary: w => {
        summaries.push(w.id);
        return standInIndexSummary(w.id);
      },
      loadWorkspace: async id => (id === PLATFORM.id ? PLATFORM : null),
    });
    await waitFor(() => expect(crumbName()).toBe(PLATFORM.name));
    expect(await issueCounter(live)).toBe('/workspaces/ws-platform/issues');
    expect(
      within(counters())
        .getByRole('link', { name: /outstanding AREQ/ })
        .getAttribute('href'),
    ).toBe('/workspaces/ws-platform/areqs');
    summaries.length = 0;
    expect(popupCurrent()).toEqual([expect.stringContaining('Agent Harbor')]);
    expect(summaries).toContain(PLATFORM.id);
    cleanup();

    // A workspace the read cannot find is named by its id.
    renderCrumbPage(PLATFORM.id, {
      loadIndexSummary: w => standInIndexSummary(w.id),
      loadWorkspace: async id => {
        throw notFound(id);
      },
    });
    await waitFor(() => expect(crumbName()).toBe(PLATFORM.id));
    expect(await issueCounter(live)).toBe('/workspaces/ws-platform/issues');
    cleanup();

    // B's index answers 404: the page's unavailable state, the crumb names B
    // with no counters, and the selection is as it was.
    const gone = createFakeWorkspaceSwitcher({
      workspaces: [HARBOR, PLATFORM],
      current: HARBOR,
      loadIndexSummary: async w => {
        if (w.id === PLATFORM.id) throw notFound(w.id);
        return standInIndexSummary(w.id);
      },
    });
    renderCrumbPage(PLATFORM.id, gone, {
      ...standInWorkspaceIndexApi(),
      listIssues: async id => {
        throw notFound(id);
      },
    });
    expect(await screen.findByTestId('workspace-index-unavailable')).toBeTruthy();
    expect(crumbName()).toBe(PLATFORM.name);
    await waitFor(() => expect(counters().getAttribute('data-state')).toBe('unavailable'));
    expect(within(counters()).queryByRole('link')).toBeNull();
    expect(gone.current!()?.id).toBe(HARBOR.id);
    cleanup();

    // Control: the page of the selected workspace A names A.
    renderCrumbPage(HARBOR.id, createFakeWorkspaceSwitcher({ workspaces: [HARBOR, PLATFORM] }));
    await waitFor(() => expect(crumbName()).toBe(HARBOR.name));
    expect(await issueCounter(AGENT_HARBOR_INDEX.summary.issues.live)).toBe(
      '/workspaces/ws-agent-harbor/issues',
    );
  });
});
