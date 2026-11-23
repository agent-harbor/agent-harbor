/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's browse page (specs/Workspace-Index.md, WSIX-AREQ4):
 * the production View and ViewModel over this repository's own generated
 * index, with navigation captured the way the route's router would apply it.
 *
 * Mock justification: the page's API is the stand-in over the generated data
 * (`stories/fixtures/workspace-index.ts`), because the REST endpoints are not
 * implemented yet (Workspace-Index.md § Implementation Status); the client's
 * request construction is tested in js-libs/rest-client.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { WorkspaceIndexPageView } from '../WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../workspace-index-page-vm';
import {
  AGENT_HARBOR_INDEX,
  standInWorkspaceIndexApi,
} from '../../../stories/fixtures/workspace-index';
import { isWorkspaceIndexTab, type WorkspaceIndexTab } from '../../../viewmodel/workspace-index-vm';

function renderPage(tab: WorkspaceIndexTab, item?: string, workspaceId = 'ws-agent-harbor') {
  const [currentTab, setTab] = createSignal(tab);
  const [currentItem, setItem] = createSignal(item);
  const visits: string[] = [];
  render(() => {
    const vm = createWorkspaceIndexPageVM(
      {
        api: standInWorkspaceIndexApi(),
        navigate: path => {
          visits.push(path);
          const url = new URL(path, 'http://test.local');
          const segment = url.pathname.split('/').pop();
          if (isWorkspaceIndexTab(segment)) setTab(segment);
          setItem(url.searchParams.get('item') ?? undefined);
        },
      },
      { workspaceId: () => workspaceId, tab: currentTab, item: currentItem },
    );
    return (
      <MetaProvider>
        <WorkspaceIndexPageView vm={vm} />
      </MetaProvider>
    );
  });
  return { visits, item: currentItem, tab: currentTab };
}

const rows = () => screen.queryAllByTestId('workspace-index-row');
const press = (key: string) => fireEvent.keyDown(document, { key });

afterEach(cleanup);

describe('workspace index page', () => {
  it('wsix_areq4_the_issue_tab_opens_on_live_issues_newest_first', async () => {
    renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    const live = AGENT_HARBOR_INDEX.issues.filter(i => i.status !== 'nonconforming');
    expect(rows()).toHaveLength(live.length);
    expect(screen.getByTestId('workspace-index-shown').textContent).toContain(
      `${live.length} of ${AGENT_HARBOR_INDEX.issues.length} issues shown`,
    );
    // The nonconforming files are one click away.
    fireEvent.click(screen.getByTestId('workspace-index-status-nonconforming'));
    expect(rows()).toHaveLength(AGENT_HARBOR_INDEX.issues.length);
  });

  it('wsix_areq4_searches_and_sorts', async () => {
    renderPage('areqs');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    fireEvent.input(screen.getByTestId('workspace-index-search'), {
      target: { value: 'WSIX-AREQ' },
    });
    const shown = rows().map(r => r.textContent ?? '');
    expect(shown.length).toBeGreaterThan(0);
    expect(shown.every(t => t.includes('WSIX-AREQ'))).toBe(true);
    // Status sorts proposed before anything else in the lifecycle.
    fireEvent.input(screen.getByTestId('workspace-index-search'), { target: { value: '' } });
    fireEvent.change(screen.getByTestId('workspace-index-sort'), { target: { value: 'status' } });
    expect(rows()[0]!.textContent).toContain('proposed');
  });

  it('wsix_areq4_keyboard_moves_the_selection_and_shows_the_detail', async () => {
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
    const detail = await screen.findByTestId('workspace-index-issue-detail');
    const issue = AGENT_HARBOR_INDEX.issues.find(i => i.name === first)!;
    expect(within(detail).getAllByRole('heading', { level: 2 })[0]!.textContent).toBe(issue.title);
    expect(within(detail).getByText(issue.path)).toBeTruthy();
  });

  it('wsix_areq4_slash_focuses_the_search_and_brackets_switch_tabs', async () => {
    const page = renderPage('issues');
    await waitFor(() => expect(rows().length).toBeGreaterThan(0));
    press('/');
    expect(document.activeElement).toBe(screen.getByTestId('workspace-index-search'));
    (document.activeElement as HTMLElement).blur();
    press(']');
    expect(page.tab()).toBe('areqs');
    press('[');
    expect(page.tab()).toBe('issues');
  });

  it('wsix_areq4_an_areq_shows_its_spec_context_milestones_and_evidence', async () => {
    const areq = AGENT_HARBOR_INDEX.areqs.find(
      a => a.status === 'planned' && a.evidence.length > 0,
    )!;
    renderPage('areqs', areq.id);
    const detail = await screen.findByTestId('workspace-index-areq-detail');
    expect(within(detail).getByText(`${areq.specPath}:${areq.line}`)).toBeTruthy();
    expect(within(detail).getByText(areq.milestones[0]!.id)).toBeTruthy();
    expect(
      within(screen.getByTestId('workspace-index-evidence')).getByText(areq.evidence[0]!.path),
    ).toBeTruthy();
    expect(within(detail).getByText(/Spec context:/)).toBeTruthy();
  });

  it('says so when the server does not host the workspace', async () => {
    renderPage('issues', undefined, 'ws-elsewhere');
    expect(await screen.findByText(/not available for this workspace/)).toBeTruthy();
  });
});
