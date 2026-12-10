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
import { afterEach, describe, expect, it, vi } from 'vitest';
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

  it('wsi_42_shows_card_skeletons_and_no_count_while_loading', async () => {
    renderPageWith({
      ...standInWorkspaceIndexApi(),
      listIssues: () => new Promise(() => {}),
    });
    expect(await screen.findByTestId('workspace-index-loading')).toBeTruthy();
    expect(screen.getByTestId('workspace-index-count').textContent).toBe('');
    expect(screen.queryByText(/or move with j and k/)).toBeNull();
  });

  // WSI-13: the index holds at most 5,000 files of each kind; a truncated
  // list answer says so in the count and in a notice under the toolbar.
  it('a_truncated_issue_list_shows_the_index_limit', async () => {
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(
      /^\d+ of the first 5,000 indexed issues$/,
    );
    const notice = screen.getByTestId('workspace-index-truncated');
    expect(notice.textContent).toMatch(/other files are not indexed/);
    // It sits under the toolbar, above the listing.
    expect(
      notice.compareDocumentPosition(screen.getByTestId('workspace-index-filter-input')) &
        Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
    expect(
      notice.compareDocumentPosition(screen.getByTestId('workspace-index-list')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('a truncated AREQ list counts its spec files, not its AREQs, against the limit', async () => {
    const api = standInWorkspaceIndexApi();
    renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(
      /^[\d,]+ AREQs in the first 5,000 spec files$/,
    );
    expect(screen.getByTestId('workspace-index-truncated').textContent).toMatch(
      /first 5,000 spec files/,
    );
  });

  it('a truncated AREQ list of one names one AREQ', async () => {
    const api = standInWorkspaceIndexApi();
    renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => {
        const list = await api.listAreqs(id);
        // One outstanding AREQ, which the default filter shows.
        const one = list.items.filter(a => a.status === 'planned').slice(0, 1);
        return { ...list, items: one, truncated: true };
      },
    });
    await waitFor(() => expect(rows().length).toBe(1));
    expect(screen.getByTestId('workspace-index-count').textContent).toBe(
      '1 AREQ in the first 5,000 spec files',
    );
  });

  it('an_untruncated_issue_list_shows_n_of_m_and_no_index_limit_notice', async () => {
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: false }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(/^\d+ of \d+ issues$/);
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
  });
});

/**
 * WSIX-AREQ8 (specs/Workspace-Index.md), WSI-47, WSI-73, TOP-60: a workspace's
 * index page names its own workspace in the crumb, with its counters, while
 * the selected workspace (the switcher's) stays as it was.
 */
describe('a workspace index page and the selected workspace', () => {
  const workspace = (id: string, name: string): Workspace => ({
    id,
    name,
    slug: id,
    repoCount: 1,
    createdAt: '',
    isDefault: false,
  });
  /** The selected workspace A (the platform's index) and the page's workspace B (this repository's). */
  const A = workspace(PLATFORM_INDEX!.id, 'Platform');
  const B = workspace(AGENT_HARBOR_INDEX.id, 'Agent Harbor');

  function renderSelected(
    pageWorkspace: () => string,
    api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
  ) {
    const [selected, setSelected] = createSignal<Workspace>(A);
    const onSwitch = vi.fn((next: Workspace) => setSelected(next));
    render(() => {
      const navigate = () => {};
      const vm = createWorkspaceIndexPageVM(
        {
          api,
          navigate,
          sidebar: createStandInWorkspaceSidebarServices({
            tree: createFixtureHomeApi(),
            navigate,
            pollMs: 0,
          }),
          workspaceSwitcher: {
            workspaces: () => [A, B],
            current: selected,
            onSwitch,
            loadIndexSummary: w => standInIndexSummary(w.id),
          },
        },
        { workspaceId: pageWorkspace, tab: () => 'issues', item: () => undefined },
      );
      return (
        <MetaProvider>
          <WorkspaceIndexPageView vm={vm} />
        </MetaProvider>
      );
    });
    return { selected, onSwitch };
  }

  const crumbName = () => screen.getByTestId('workspace-switcher-name').textContent;
  const crumbCounterLinks = () =>
    [
      ...screen.getByTestId('workspace-crumb-counters').querySelectorAll<HTMLAnchorElement>('a'),
    ].map(a => a.getAttribute('href'));

  /** The crumb names `expected`, with its counters linking to its own pages. */
  async function expectCrumbNames(expected: Workspace) {
    expect(crumbName()).toBe(expected.name);
    await waitFor(() =>
      expect(screen.getByTestId('workspace-crumb-counters').dataset['state']).toBe('ready'),
    );
    const links = crumbCounterLinks();
    expect(links.length).toBeGreaterThan(0);
    for (const href of links) expect(href).toMatch(new RegExp(`^/workspaces/${expected.id}/`));
  }

  it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
    const { selected, onSwitch } = renderSelected(() => B.id);
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    await expectCrumbNames(B);
    // B's counters: its live issues, not A's.
    const counters = screen.getByTestId('workspace-crumb-counters');
    expect(counters.textContent).toContain(String(AGENT_HARBOR_INDEX.summary.issues.live));
    // The selection is A still, and the popup's current row is A.
    expect(selected().id).toBe(A.id);
    expect(onSwitch).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    const current = within(screen.getByTestId('workspace-switcher-popup'))
      .getAllByTestId('workspace-switcher-row')
      .find(row => row.querySelector('[aria-current="true"]'));
    expect(current?.textContent).toContain(A.name);
  });

  it('after Back from B to A, the page names A, and the selection never changed', async () => {
    const [page, setPage] = createSignal(A.id);
    const { selected, onSwitch } = renderSelected(page);
    // A (the platform's index) has no org issues: its page lists none.
    await expectCrumbNames(A);
    setPage(B.id); // a counter link to B's page
    await expectCrumbNames(B);
    setPage(A.id); // Back
    await expectCrumbNames(A);
    expect(selected().id).toBe(A.id);
    expect(onSwitch).not.toHaveBeenCalled();
  });

  it("a page whose workspace's index answers 404 shows its unavailable state and keeps the selection", async () => {
    const api = standInWorkspaceIndexApi();
    const { selected, onSwitch } = renderSelected(() => B.id, {
      ...api,
      listIssues: async () => {
        throw Object.assign(new Error('workspace not found'), { status: 404 });
      },
    });
    expect(await screen.findByTestId('workspace-index-unavailable')).toBeTruthy();
    expect(crumbName()).toBe(B.name);
    expect(selected().id).toBe(A.id);
    expect(onSwitch).not.toHaveBeenCalled();
  });
});
