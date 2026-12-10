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

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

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
  EMPTY_INDEX_SUMMARY,
  STORY_WORKSPACES,
  createFakeWorkspaceSwitcher,
} from '../../../stand-ins/workspaces';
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

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}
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

  /** The count as a screen reader reads it: without its narrow-width short form. */
  const spokenCount = () => {
    const count = screen.getByTestId('workspace-index-count').cloneNode(true) as HTMLElement;
    count.querySelectorAll('[aria-hidden="true"]').forEach(hidden => hidden.remove());
    return count.textContent;
  };

  it('a_truncated_issue_list_shows_the_index_limit', async () => {
    const logPath = writeTestLog(
      'workspace-index-truncated-list',
      [
        'api=stand-in over the generated index; the issue list answer says truncated: true',
        'expected=the count reads "N of the first 5,000 indexed" and a notice says the other files are not indexed (WSI-13)',
        'control=the same list untruncated reads "N of M" with no notice',
      ].join('\n'),
    );
    const api = standInWorkspaceIndexApi();
    renderPageWith({
      ...api,
      listIssues: async id => ({ ...(await api.listIssues(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length, `log: ${logPath}`).toBeGreaterThan(0));
    const shown = rows().length;
    expect(spokenCount(), `log: ${logPath}`).toBe(
      `${shown.toLocaleString('en-US')} of the first 5,000 indexed issues`,
    );
    // Below 1024 px a sighted reader sees the short form, `N of M+`.
    const issueTotal = (await api.listIssues('ws-agent-harbor')).items.length;
    expect(
      screen.getByTestId('workspace-index-count').querySelector('[aria-hidden="true"]')
        ?.textContent,
      `log: ${logPath}`,
    ).toBe(` of ${issueTotal.toLocaleString('en-US')}+`);
    const notice = screen.getByTestId('workspace-index-truncated');
    expect(notice.textContent, `log: ${logPath}`).toMatch(/other issue files are not indexed/);
    expect(notice.textContent, `log: ${logPath}`).toMatch(/no filter can find them/);
    cleanup();

    // The AREQ list stops at the limit's spec files, not at a number of AREQs.
    const areqTotal = (await api.listAreqs('ws-agent-harbor')).items.length;
    renderPageWith({
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    await waitFor(() => expect(rows().length, `log: ${logPath}`).toBeGreaterThan(0));
    fireEvent.click(screen.getByTestId('workspace-index-tab-areqs'));
    await waitFor(() =>
      expect(screen.queryByTestId('workspace-index-truncated'), `log: ${logPath}`).not.toBeNull(),
    );
    expect(spokenCount(), `log: ${logPath}`).toBe(`${rows().length} of ${areqTotal} indexed AREQs`);
    const areqNotice = screen.getByTestId('workspace-index-truncated').textContent ?? '';
    expect(areqNotice, `log: ${logPath}`).toMatch(/first 5,000 spec files/);
    expect(areqNotice, `log: ${logPath}`).toMatch(/AREQs in this workspace's other spec files/);
    expect(areqNotice, `log: ${logPath}`).not.toMatch(/AREQ files/);
    cleanup();

    // Control: the same answer, not truncated.
    renderPageWith(api);
    await waitFor(() => expect(rows().length, `log: ${logPath}`).toBeGreaterThan(0));
    const total = (await api.listIssues('ws-agent-harbor')).items.length;
    expect(screen.getByTestId('workspace-index-count').textContent, `log: ${logPath}`).toBe(
      `${rows().length} of ${total} issues`,
    );
    expect(screen.queryByTestId('workspace-index-truncated'), `log: ${logPath}`).toBeNull();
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

describe('the crumb of a workspace index page (WSIX-AREQ8, WSI-47)', () => {
  const [A, B] = [STORY_WORKSPACES[0]!, STORY_WORKSPACES[1]!];
  /** Each workspace's own live-issue count, so the crumb's counters say whose they are. */
  const LIVE: Record<string, number> = { [A.id]: 7, [B.id]: 3 };
  const summaryOf = (id: string) => ({
    ...EMPTY_INDEX_SUMMARY,
    workspaceId: id,
    issues: { ...EMPTY_INDEX_SUMMARY.issues, live: LIVE[id] ?? 0 },
  });

  /** The page for `pageId` with A selected in the switcher; `pageId` can change (Back). */
  function renderCrumbPage(
    initialPage: string,
    api: WorkspaceIndexApi = standInWorkspaceIndexApi(),
  ) {
    const [pageId, setPageId] = createSignal(initialPage);
    const switches: string[] = [];
    const switcher = createFakeWorkspaceSwitcher({
      current: A,
      loadIndexSummary: async workspace => summaryOf(workspace.id),
    });
    const onSwitch = switcher.onSwitch!;
    render(() => {
      const vm = createWorkspaceIndexPageVM(
        {
          api,
          navigate: () => {},
          workspaceSwitcher: {
            ...switcher,
            onSwitch: workspace => {
              switches.push(workspace.id);
              onSwitch(workspace);
            },
          },
          sidebar: createStandInWorkspaceSidebarServices({
            tree: createFixtureHomeApi(),
            navigate: () => {},
            pollMs: 0,
          }),
        },
        { workspaceId: pageId, tab: () => 'issues', item: () => undefined },
      );
      return (
        <MetaProvider>
          <WorkspaceIndexPageView vm={vm} />
        </MetaProvider>
      );
    });
    return { setPageId, switches, selected: () => switcher.current!()!.id };
  }

  const crumbName = () => screen.getByTestId('workspace-switcher-name').textContent;
  const crumbIssues = () =>
    within(screen.getByTestId('workspace-crumb-counters')).getByTestId('workspace-counter-issues');
  /** The popup's current row: the selected workspace. */
  const popupCurrent = () => {
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    const row = within(screen.getByTestId('workspace-switcher-popup'))
      .getAllByRole('button')
      .find(button => button.getAttribute('aria-current') === 'true');
    const name = row?.textContent ?? '';
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    return name;
  };

  it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
    const log = `log: ${writeTestLog(
      'workspace-index-crumb',
      [
        `selected=${A.id}; page=${B.id}, then Back to ${A.id}; then ${B.id} answering 404`,
        "expected=the crumb names the page's workspace with its counters; the selection stays A",
      ].join('\n'),
    )}`;
    const page = renderCrumbPage(B.id);
    expect(crumbName(), log).toBe(B.name);
    expect(screen.getByTestId('workspace-switcher-trigger').getAttribute('aria-label'), log).toBe(
      `Workspace: ${B.name}`,
    );
    await waitFor(() =>
      expect(crumbIssues().getAttribute('href'), log).toBe(`/workspaces/${B.id}/issues`),
    );
    expect(crumbIssues().textContent, log).toContain(String(LIVE[B.id]));
    // The selection is unchanged: the popup's current row is A, and nothing switched.
    expect(popupCurrent(), log).toContain(A.name);
    expect(page.selected(), log).toBe(A.id);
    expect(page.switches, log).toEqual([]);

    // Back to A's page: A again, its counters.
    page.setPageId(A.id);
    expect(crumbName(), log).toBe(A.name);
    await waitFor(() =>
      expect(crumbIssues().getAttribute('href'), log).toBe(`/workspaces/${A.id}/issues`),
    );
    expect(crumbIssues().textContent, log).toContain(String(LIVE[A.id]));
    expect(page.selected(), log).toBe(A.id);
    cleanup();

    // B's index answers 404: the page's unavailable state, the crumb still B's, A still selected.
    const missing = Object.assign(new Error('Not Found'), { status: 404 });
    const refused = renderCrumbPage(B.id, {
      ...standInWorkspaceIndexApi(),
      listIssues: async () => {
        throw missing;
      },
    });
    await waitFor(() =>
      expect(screen.queryByTestId('workspace-index-unavailable'), log).not.toBeNull(),
    );
    expect(crumbName(), log).toBe(B.name);
    expect(refused.selected(), log).toBe(A.id);
    expect(refused.switches, log).toEqual([]);
  });

  it("the selected workspace's page names it (control)", async () => {
    const log = `log: ${writeTestLog(
      'workspace-index-crumb-control',
      [`selected=${A.id}; page=${A.id}`, 'expected=the crumb and the popup name A'].join('\n'),
    )}`;
    renderCrumbPage(A.id);
    expect(crumbName(), log).toBe(A.name);
    await waitFor(() =>
      expect(crumbIssues().getAttribute('href'), log).toBe(`/workspaces/${A.id}/issues`),
    );
    expect(popupCurrent(), log).toContain(A.name);
  });
});
