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
import { createSignal, type Accessor } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { WorkspaceIndexPageView } from '../WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../workspace-index-page-vm';
import type { WorkspaceIndexApi } from '../services';
import { AGENT_HARBOR_INDEX, standInWorkspaceIndexApi } from '../../../stand-ins/workspace-index';
import {
  issueCounter,
  isWorkspaceIndexTab,
  type WorkspaceIndexTab,
} from '../../../viewmodel/workspace-index-vm';
import type { WorkspaceSwitcherServices } from '../../../viewmodel/workspace-switcher-services';
import {
  EMPTY_INDEX_SUMMARY,
  STORY_WORKSPACES,
  createFakeWorkspaceSwitcher,
} from '../../../stand-ins/workspaces';
import { standInIndexSummary } from '../../../stand-ins/workspace-index';

function renderPage(
  tab: WorkspaceIndexTab,
  item?: string,
  workspaceId: string | Accessor<string> = 'ws-agent-harbor',
  sidebars?: { left?: boolean; right?: boolean },
  api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
  workspaceSwitcher?: WorkspaceSwitcherServices,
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
        ...(workspaceSwitcher ? { workspaceSwitcher } : {}),
      },
      {
        workspaceId: typeof workspaceId === 'string' ? () => workspaceId : workspaceId,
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

  // WSI-13: the index holds at most 5,000 files of each kind; a truncated
  // answer's count and a notice under the toolbar say so.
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
    expect(notice.textContent).toMatch(/first 5,000 issue files/);
    expect(notice.textContent).toMatch(
      /other issue files are not indexed, so no filter can find them/,
    );
  });

  it('a_complete_issue_list_shows_its_total_and_no_index_notice', async () => {
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: false }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(/^\d+ of \d+ issues$/);
    expect(screen.queryByTestId('workspace-index-truncated')).toBeNull();
  });

  it('a_truncated_areq_list_keeps_its_total_and_names_spec_files_in_its_notice', async () => {
    const api = standInWorkspaceIndexApi();
    renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    // An AREQ is a card in a spec file: the limit counts files, so the count keeps its total.
    expect(screen.getByTestId('workspace-index-count').textContent).toMatch(/^\d+ of \d+ AREQs$/);
    expect(screen.getByTestId('workspace-index-truncated').textContent).toMatch(
      /first 5,000 spec files/,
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

  describe('the crumb names the page’s own workspace (WSIX-AREQ8, WSI-47, TOP-60)', () => {
    // The selected workspace A is Client Projects; the page is for workspace
    // B, agent-harbor (this repository's index). Each has its own counts, so
    // the crumb's counters tell whose they are.
    const [AGENT_HARBOR, CLIENT_PROJECTS, OPEN_SOURCE] = STORY_WORKSPACES as [
      (typeof STORY_WORKSPACES)[number],
      (typeof STORY_WORKSPACES)[number],
      (typeof STORY_WORKSPACES)[number],
    ];
    const CLIENT_SUMMARY = { ...EMPTY_INDEX_SUMMARY, workspaceId: CLIENT_PROJECTS.id };

    /** A switcher with A selected that records every change of selection. */
    function selectedClientProjects() {
      const switches: string[] = [];
      const fake = createFakeWorkspaceSwitcher({
        current: CLIENT_PROJECTS,
        loadIndexSummary: async workspace =>
          workspace.id === CLIENT_PROJECTS.id
            ? CLIENT_SUMMARY
            : workspace.id === AGENT_HARBOR.id
              ? standInIndexSummary(AGENT_HARBOR.id)
              : null,
      });
      const switcher: WorkspaceSwitcherServices = {
        ...fake,
        onSwitch: workspace => {
          switches.push(workspace.id);
          fake.onSwitch?.(workspace);
        },
      };
      return { switcher, switches };
    }

    const crumbTrigger = () =>
      within(screen.getByTestId('workspace-index-top-bar')).getByRole('button', {
        name: /^Workspace: /,
      });
    const crumbIssues = () =>
      within(
        within(screen.getByTestId('workspace-index-top-bar')).getByTestId(
          'workspace-crumb-counters',
        ),
      ).getByTestId('workspace-counter-issues');

    /** The crumb names `workspace`, with its counters, linked to its pages. */
    async function expectCrumbNames(workspace: { id: string; name: string }) {
      await waitFor(() =>
        expect(crumbTrigger().getAttribute('aria-label')).toBe(`Workspace: ${workspace.name}`),
      );
      const summary =
        workspace.id === CLIENT_PROJECTS.id
          ? CLIENT_SUMMARY
          : await standInIndexSummary(AGENT_HARBOR.id);
      if (!summary) throw new Error('the stand-in has no counts for agent-harbor');
      await waitFor(() =>
        expect(crumbIssues().getAttribute('aria-label')).toBe(issueCounter(summary).label),
      );
      expect(crumbIssues().getAttribute('href')).toBe(`/workspaces/${workspace.id}/issues`);
    }

    /** The popup still marks the selected workspace as its current row. */
    function expectPopupCurrent(name: string) {
      fireEvent.click(crumbTrigger());
      const current = screen
        .getAllByTestId('workspace-switcher-row')
        .map(row => row.querySelector('[aria-current="true"]'))
        .filter(Boolean);
      expect(current.map(button => button?.textContent)).toEqual([expect.stringContaining(name)]);
      fireEvent.click(crumbTrigger());
    }

    it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
      // A fresh tab: the page is opened on B with no prior change of selection.
      const { switcher, switches } = selectedClientProjects();
      renderPage('issues', undefined, AGENT_HARBOR.id, undefined, undefined, switcher);
      await waitFor(() => expect(rows().length).toBeGreaterThan(0));
      await expectCrumbNames(AGENT_HARBOR);
      expect(switcher.current?.()?.id).toBe(CLIENT_PROJECTS.id);
      expectPopupCurrent(CLIENT_PROJECTS.name);
      expect(switches).toEqual([]);
    });

    it('the_crumb_follows_the_page_back_to_the_selected_workspace_and_forward_again', async () => {
      const { switcher, switches } = selectedClientProjects();
      const [pageWorkspace, setPageWorkspace] = createSignal(AGENT_HARBOR.id);
      renderPage('issues', undefined, pageWorkspace, undefined, undefined, switcher);
      await expectCrumbNames(AGENT_HARBOR);
      // Back, to A's own index.
      setPageWorkspace(CLIENT_PROJECTS.id);
      await expectCrumbNames(CLIENT_PROJECTS);
      // Forward, to B's again.
      setPageWorkspace(AGENT_HARBOR.id);
      await expectCrumbNames(AGENT_HARBOR);
      expect(switcher.current?.()?.id).toBe(CLIENT_PROJECTS.id);
      expect(switches).toEqual([]);
    });

    it('a_page_whose_index_answers_404_names_its_workspace_and_keeps_the_selection', async () => {
      // The stand-in API hosts only agent-harbor: Open Source's index is a 404.
      const { switcher, switches } = selectedClientProjects();
      renderPage('issues', undefined, OPEN_SOURCE.id, undefined, undefined, switcher);
      expect(await screen.findByTestId('workspace-index-unavailable')).toBeTruthy();
      await waitFor(() =>
        expect(crumbTrigger().getAttribute('aria-label')).toBe(`Workspace: ${OPEN_SOURCE.name}`),
      );
      expect(switcher.current?.()?.id).toBe(CLIENT_PROJECTS.id);
      expectPopupCurrent(CLIENT_PROJECTS.name);
      expect(switches).toEqual([]);
    });

    it('the_page_for_the_selected_workspace_names_it_control', async () => {
      const { switcher, switches } = selectedClientProjects();
      renderPage('issues', undefined, CLIENT_PROJECTS.id, undefined, undefined, switcher);
      await expectCrumbNames(CLIENT_PROJECTS);
      expect(switches).toEqual([]);
    });
  });
});
