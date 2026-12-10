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

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { WorkspaceIndexPageView } from '../WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../workspace-index-page-vm';
import type { WorkspaceIndexApi } from '../services';
import {
  AGENT_HARBOR_INDEX,
  standInIndexSummary,
  standInWorkspaceIndexApi,
} from '../../../stand-ins/workspace-index';
import {
  isWorkspaceIndexTab,
  workspaceIndexHref,
  type WorkspaceIndexTab,
} from '../../../viewmodel/workspace-index-vm';
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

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

// ---- per-test log file (the WSI-13 tests write what the page showed) ----------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-workspace-index-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  cleanup();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

/** The daemon's index holds at most this many files of each kind (Agentic-Issue-Tracking.md). */
const INDEX_LIMIT = 5000;

/**
 * The stand-in's issue list answered as an index that hit its limit: the
 * repository's issues padded to {@link INDEX_LIMIT} with `nonconforming`
 * ones, which the default filter hides, so only the live cards render.
 */
function issueListAnswer(truncated: boolean): WorkspaceIndexApi {
  const api = standInWorkspaceIndexApi();
  return {
    ...api,
    listIssues: async id => {
      const list = await api.listIssues(id);
      if (!truncated) return list;
      const pad = list.items.find(i => i.status === 'nonconforming') ?? list.items[0]!;
      const padding = Array.from({ length: INDEX_LIMIT - list.items.length }, (_, n) => ({
        ...pad,
        name: `zz-padding-${n}.org`,
        status: 'nonconforming' as const,
      }));
      return { ...list, items: [...list.items, ...padding], truncated: true };
    },
  };
}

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
    renderPageWith(issueListAnswer(true));
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    const live = AGENT_HARBOR_INDEX.issues.filter(i => i.status !== 'nonconforming').length;
    const count = screen.getByTestId('workspace-index-count').textContent ?? '';
    const notice = screen.queryByTestId('workspace-index-truncated');
    log(`count: ${count}`);
    log(`notice: ${notice?.textContent ?? '(none)'}`);
    expect(rows()).toHaveLength(live);
    expect(count).toBe(`${live} of the first 5,000 indexed issues`);
    expect(notice?.textContent).toMatch(/other files are not indexed, so no filter can find them/);
  });

  it.fails('a_truncated_areq_list_counts_spec_files_not_areqs', async () => {
    // The AREQ list is truncated when the workspace has more spec files than
    // the index reads; its items are cards, several to a file, so their count
    // is no number of files.
    const api = standInWorkspaceIndexApi();
    renderPage('areqs', undefined, 'ws-agent-harbor', undefined, {
      ...api,
      listAreqs: async id => ({ ...(await api.listAreqs(id)), truncated: true }),
    });
    const notice = await screen.findByTestId('workspace-index-truncated');
    const cards = (await api.listAreqs('ws-agent-harbor')).items.length;
    log(`cards: ${cards}`);
    log(`notice: ${notice.textContent ?? ''}`);
    expect(notice.textContent).toMatch(/spec files/);
    expect(notice.textContent).not.toMatch(/AREQ files/);
    expect(notice.textContent).not.toContain(cards.toLocaleString('en-US'));
    expect(notice.textContent).toMatch(/not indexed, so no filter can find them/);
  });

  it('an_untruncated_issue_list_shows_n_of_m_and_no_notice', async () => {
    renderPageWith(issueListAnswer(false));
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    const count = screen.getByTestId('workspace-index-count').textContent ?? '';
    log(`count: ${count}`);
    expect(count).toBe(`${rows().length} of ${AGENT_HARBOR_INDEX.issues.length} issues`);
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

// ---- the crumb names the page's own workspace (WSIX-AREQ8, WSI-47) ----------------

const workspace = (id: string, name: string): Workspace => ({
  id,
  name,
  slug: id,
  repoCount: 1,
  createdAt: '2026-11-01T00:00:00Z',
  isDefault: false,
});
/** The selected workspace: another one, whose counters differ from the page's. */
const SELECTED = workspace('ws-client-projects', 'Client Projects');
/** The page's workspace: the one the stand-in index serves. */
const PAGE = workspace('ws-agent-harbor', 'Agent Harbor');

/** The page at `workspaceId()`, with a switcher whose selected workspace is {@link SELECTED}. */
function renderWithSwitcher(workspaceId: () => string, api = standInWorkspaceIndexApi()) {
  const switched: string[] = [];
  const pageSummary = standInIndexSummary(PAGE.id);
  const loadIndexSummary = async (w: Workspace): Promise<WorkspaceIndexSummary | null> => {
    const summary = await pageSummary;
    if (!summary) return null;
    // The selected workspace's counts differ from the page's in every number.
    if (w.id === SELECTED.id) {
      return {
        ...summary,
        workspaceId: SELECTED.id,
        issues: { ...summary.issues, live: summary.issues.live + 101 },
        areqs: { ...summary.areqs, outstanding: summary.areqs.outstanding + 101 },
      };
    }
    return w.id === PAGE.id ? summary : null;
  };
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
          workspaces: () => [SELECTED, PAGE],
          current: () => SELECTED,
          onSwitch: w => switched.push(w.id),
          loadIndexSummary,
        },
      },
      { workspaceId, tab: () => 'issues', item: () => undefined },
    );
    return (
      <MetaProvider>
        <WorkspaceIndexPageView vm={vm} />
      </MetaProvider>
    );
  });
  return { switched };
}

/** What the crumb's workspace item shows: its name and its counters' links. */
async function crumb() {
  const name = screen.getByTestId('workspace-switcher-name').textContent ?? '';
  const label = screen.getByTestId('workspace-switcher-trigger').getAttribute('aria-label') ?? '';
  const counters = await screen.findByTestId('workspace-crumb-counters');
  await waitFor(() => expect(counters.dataset['state']).not.toBe('loading'));
  const links = [...counters.querySelectorAll('a')].map(a => a.getAttribute('href') ?? '');
  const text = counters.textContent ?? '';
  log(
    `crumb: name=${name} label=${label} counters=${counters.dataset['state']} ${text} ${links.join(' ')}`,
  );
  return { name, label, links, text, state: counters.dataset['state'] };
}

/** The switcher popup's current row, by its name. */
function selectedRow(): string {
  fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
  const current = screen
    .getAllByTestId('workspace-switcher-row')
    .map(row => row.querySelector('button'))
    .find(button => button?.getAttribute('aria-current') === 'true');
  const name = current?.textContent ?? '';
  log(`popup current row: ${name}`);
  fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
  return name;
}

describe("the crumb names the page's workspace (WSIX-AREQ8)", () => {
  it('a_workspace_index_page_names_its_own_workspace_in_the_crumb', async () => {
    // Opened in a fresh tab (or by a pasted URL): nothing switched before.
    const { switched } = renderWithSwitcher(() => PAGE.id);
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    const shown = await crumb();
    expect(shown.name).toBe(PAGE.name);
    expect(shown.label).toBe(`Workspace: ${PAGE.name}`);
    expect(shown.links).toEqual([
      workspaceIndexHref(PAGE.id, 'issues'),
      workspaceIndexHref(PAGE.id, 'areqs'),
    ]);
    const summary = (await standInIndexSummary(PAGE.id))!;
    expect(shown.text).toContain(String(summary.issues.live));
    // The selection stays where it was.
    expect(selectedRow()).toContain(SELECTED.name);
    expect(switched).toEqual([]);
  });

  it("names each page's workspace in turn, Back included, and never switches", async () => {
    const [id, setId] = createSignal(PAGE.id);
    const { switched } = renderWithSwitcher(id);
    expect((await crumb()).name).toBe(PAGE.name);
    // Back to the selected workspace's page, then forward again.
    setId(SELECTED.id);
    await waitFor(() =>
      expect(screen.getByTestId('workspace-switcher-name').textContent ?? '').toBe(SELECTED.name),
    );
    setId(PAGE.id);
    await waitFor(() =>
      expect(screen.getByTestId('workspace-switcher-name').textContent).toBe(PAGE.name),
    );
    expect((await crumb()).links[0]).toBe(workspaceIndexHref(PAGE.id, 'issues'));
    expect(switched).toEqual([]);
  });

  it('names a workspace whose index answers 404, shows the unavailable state, keeps the selection', async () => {
    const api = standInWorkspaceIndexApi();
    const { switched } = renderWithSwitcher(() => PAGE.id, {
      ...api,
      listIssues: async () => {
        throw Object.assign(new Error('workspace not found'), { status: 404 });
      },
    });
    expect(await screen.findByTestId('workspace-index-unavailable')).toBeTruthy();
    expect((await crumb()).name).toBe(PAGE.name);
    expect(selectedRow()).toContain(SELECTED.name);
    expect(switched).toEqual([]);
  });

  it("the selected workspace's own page names it (control)", async () => {
    const { switched } = renderWithSwitcher(() => SELECTED.id, {
      ...standInWorkspaceIndexApi(),
      listIssues: async () => ({
        revision: 'r1',
        computedAt: '2026-12-01T00:00:00Z',
        items: [],
        truncated: false,
      }),
    });
    const shown = await crumb();
    expect(shown.name).toBe(SELECTED.name);
    expect(shown.links[0]).toBe(workspaceIndexHref(SELECTED.id, 'issues'));
    expect(selectedRow()).toContain(SELECTED.name);
    expect(switched).toEqual([]);
  });
});
