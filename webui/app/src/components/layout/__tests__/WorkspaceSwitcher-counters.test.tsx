/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace selector's counters (specs/Workspace-Index.md, WSIX-AREQ1 to
 * WSIX-AREQ3): asked for when the popup opens, a skeleton while they load,
 * nothing when they cannot be had, a known zero shown, and a counter that
 * links to the browse page and closes the popup without switching.
 *
 * The counts come from this repository's generated index; the loader is the
 * component's own prop, so no service is replaced.
 */

import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

import { WorkspaceSwitcher } from '../WorkspaceSwitcher';
import { PageTitleCrumbs } from '../PageWorkspaceSwitcher';
import { AGENT_HARBOR_INDEX, PLATFORM_INDEX } from '../../../stand-ins/workspace-index';

const ws = (id: string, name: string, isDefault = false): Workspace => ({
  id,
  name,
  slug: name,
  repoCount: 1,
  createdAt: '2026-01-01T00:00:00Z',
  isDefault,
});

const HARBOR = ws('ws-agent-harbor', 'agent-harbor', true);
const PLATFORM = ws('ws-platform', 'platform');
const LOADING = ws('ws-loading', 'Loading');
const GONE = ws('ws-gone', 'Not hosted');

const never = <T,>() => new Promise<T>(() => {});

function open(load: (w: Workspace) => Promise<WorkspaceIndexSummary | null>, onSwitch = vi.fn()) {
  render(() => (
    <WorkspaceSwitcher
      workspaces={[HARBOR, PLATFORM, LOADING, GONE]}
      currentWorkspace={HARBOR}
      onSwitch={onSwitch}
      loadIndexSummary={load}
    />
  ));
  fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
  return onSwitch;
}

const row = (name: string) =>
  screen.getAllByTestId('workspace-switcher-row').find(r => r.textContent?.includes(name))!;

const loader = (w: Workspace) =>
  w.id === HARBOR.id
    ? Promise.resolve(AGENT_HARBOR_INDEX.summary)
    : w.id === PLATFORM.id
      ? Promise.resolve(PLATFORM_INDEX!.summary)
      : w.id === LOADING.id
        ? never<WorkspaceIndexSummary>()
        : Promise.reject(new Error('409 not hosted'));

afterEach(cleanup);

describe('workspace selector counters', () => {
  it('wsix_areq1_each_row_names_its_live_issues_and_outstanding_areqs', async () => {
    open(loader);
    const harbor = row('agent-harbor');
    const issues = await within(harbor).findByRole('link', {
      name: `${AGENT_HARBOR_INDEX.summary.issues.live} live issues`,
    });
    expect(issues.getAttribute('title')).toContain('Click to browse');
    expect(
      within(harbor).getByRole('link', {
        name: `${AGENT_HARBOR_INDEX.summary.areqs.outstanding} outstanding AREQs`,
      }),
    ).toBeTruthy();
  });

  it('wsix_areq2_loading_shows_a_skeleton_failure_shows_nothing_and_zero_is_shown', async () => {
    open(loader);
    expect(
      within(row('Loading')).getByTestId('workspace-counters-loading').getAttribute('aria-busy'),
    ).toBe('true');
    await waitFor(() =>
      expect(within(row('Not hosted')).queryByTestId('workspace-counters-loading')).toBeNull(),
    );
    expect(within(row('Not hosted')).queryByRole('link')).toBeNull();
    expect(
      await within(row('platform')).findByRole('link', { name: '0 live issues' }),
    ).toBeTruthy();
    expect(within(row('platform')).getByRole('link', { name: '0 outstanding AREQs' })).toBeTruthy();
  });

  it('wsix_areq2_asks_for_the_current_workspace_at_once_and_the_others_when_the_popup_opens', () => {
    const load = vi.fn(() => never<WorkspaceIndexSummary>());
    render(() => (
      <WorkspaceSwitcher
        workspaces={[HARBOR, PLATFORM]}
        currentWorkspace={HARBOR}
        loadIndexSummary={load}
      />
    ));
    // The trigger's own counters (WSIX-AREQ8): the current workspace only.
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(HARBOR);
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    expect(load).toHaveBeenCalledWith(PLATFORM);
  });

  it('wsix_areq3_a_counter_links_to_the_tab_closes_the_popup_and_does_not_switch', async () => {
    const onSwitch = open(loader);
    const areqs = await within(row('platform')).findByRole('link', { name: '0 outstanding AREQs' });
    expect(areqs.getAttribute('href')).toBe('/workspaces/ws-platform/areqs');
    expect(
      within(row('platform')).getByRole('link', { name: '0 live issues' }).getAttribute('href'),
    ).toBe('/workspaces/ws-platform/issues');
    areqs.addEventListener('click', event => event.preventDefault()); // jsdom has no navigation
    fireEvent.click(areqs);
    await waitFor(() => expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull());
    expect(onSwitch).not.toHaveBeenCalled();
  });

  it('closes on Escape, and the row still switches the workspace', async () => {
    const onSwitch = open(loader);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull();
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    fireEvent.click(within(row('platform')).getAllByRole('button')[0]!);
    expect(onSwitch).toHaveBeenCalledWith(PLATFORM);
  });
});

describe("the crumb's own counters (TOP-60..TOP-62, WSIX-AREQ8)", () => {
  function crumb(
    load: (w: Workspace) => Promise<WorkspaceIndexSummary | null>,
    current: Workspace = HARBOR,
  ) {
    const onSwitch = vi.fn();
    render(() => (
      <WorkspaceSwitcher
        compact
        workspaces={[HARBOR, PLATFORM, LOADING, GONE]}
        currentWorkspace={current}
        onSwitch={onSwitch}
        loadIndexSummary={load}
      />
    ));
    return { onSwitch, counters: () => screen.getByTestId('workspace-crumb-counters') };
  }

  it('top_60_shows_the_current_workspaces_counts_without_opening_the_popup', async () => {
    const load = vi.fn(loader);
    const { counters } = crumb(load);
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(HARBOR);
    const issues = await within(counters()).findByRole('link', {
      name: `${AGENT_HARBOR_INDEX.summary.issues.live} live issues`,
    });
    expect(issues.getAttribute('href')).toBe('/workspaces/ws-agent-harbor/issues');
    // The tooltip breaks the number down, as in the popup (WSIX-AREQ1).
    expect(issues.getAttribute('title')).toContain('Click to browse');
    const areqs = within(counters()).getByRole('link', {
      name: `${AGENT_HARBOR_INDEX.summary.areqs.outstanding} outstanding AREQs`,
    });
    expect(areqs.getAttribute('href')).toBe('/workspaces/ws-agent-harbor/areqs');
    expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull();
  });

  it('top_60_the_name_and_the_chevron_open_the_popup_a_counter_does_not', async () => {
    const { counters } = crumb(loader);
    const issues = await within(counters()).findByRole('link', { name: /live issues/ });
    issues.addEventListener('click', event => event.preventDefault()); // jsdom has no navigation
    fireEvent.click(issues);
    expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull();
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    expect(screen.getByTestId('workspace-switcher-popup')).toBeTruthy();
    fireEvent.click(screen.getByTestId('workspace-switcher-chevron'));
    expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull();
  });

  it('top_64_the_chevron_leads_the_label_inside_the_trigger', async () => {
    const { counters } = crumb(loader);
    await within(counters()).findByRole('link', { name: /live issues/ });
    const trigger = screen.getByTestId('workspace-switcher-trigger');
    const chevron = screen.getByTestId('workspace-switcher-chevron');
    // Part of the one tab stop, not a second button.
    expect(trigger.contains(chevron)).toBe(true);
    expect(trigger.firstElementChild).toBe(chevron);
    // Before the name; the counters stay after it.
    expect(
      chevron.compareDocumentPosition(screen.getByTestId('workspace-switcher-name')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      screen.getByTestId('workspace-switcher-name').compareDocumentPosition(counters()) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('top_62_loading_is_a_skeleton_unknown_is_nothing_and_a_known_zero_is_shown', async () => {
    crumb(loader, LOADING);
    expect(
      within(screen.getByTestId('workspace-crumb-counters'))
        .getByTestId('workspace-counters-loading')
        .getAttribute('aria-busy'),
    ).toBe('true');
    cleanup();

    crumb(loader, GONE);
    await waitFor(() =>
      expect(screen.getByTestId('workspace-crumb-counters').getAttribute('data-state')).toBe(
        'unavailable',
      ),
    );
    expect(within(screen.getByTestId('workspace-crumb-counters')).queryByRole('link')).toBeNull();
    cleanup();

    crumb(loader, PLATFORM);
    expect(
      await within(screen.getByTestId('workspace-crumb-counters')).findByRole('link', {
        name: '0 live issues',
      }),
    ).toBeTruthy();
  });

  it('top_60_asks_again_for_the_new_current_workspace_after_a_switch', async () => {
    const load = vi.fn(loader);
    const [current, setCurrent] = createSignal(HARBOR);
    render(() => (
      <WorkspaceSwitcher
        compact
        workspaces={[HARBOR, PLATFORM]}
        currentWorkspace={current()}
        onSwitch={setCurrent}
        loadIndexSummary={load}
      />
    ));
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    fireEvent.click(within(row('platform')).getAllByRole('button')[0]!);
    expect(load).toHaveBeenLastCalledWith(PLATFORM);
    expect(
      await within(screen.getByTestId('workspace-crumb-counters')).findByRole('link', {
        name: '0 live issues',
      }),
    ).toBeTruthy();
  });

  it('wsix_areq8_the_crumb_names_its_page_workspace_and_keeps_its_counts_across_a_switch', async () => {
    const load = vi.fn(loader);
    const [current, setCurrent] = createSignal(HARBOR);
    render(() => (
      <WorkspaceSwitcher
        compact
        workspaces={[HARBOR, PLATFORM, LOADING]}
        currentWorkspace={current()}
        // A page's workspace, derived anew whenever the selection changes.
        crumbWorkspace={{ ...PLATFORM, slug: `platform-${current().id}` }}
        onSwitch={setCurrent}
        loadIndexSummary={load}
      />
    ));
    const counters = () => screen.getByTestId('workspace-crumb-counters');
    expect(screen.getByTestId('workspace-switcher-name').textContent).toBe('platform');
    expect(await within(counters()).findByRole('link', { name: '0 live issues' })).toBeTruthy();
    expect(load).toHaveBeenCalledTimes(1);
    expect(load.mock.calls[0]![0].id).toBe(PLATFORM.id);
    // Another selection: the crumb's workspace is the same, so its counts stay
    // and nothing is asked for again.
    setCurrent(LOADING);
    expect(load).toHaveBeenCalledTimes(1);
    expect(counters().getAttribute('data-state')).toBe('ready');
    expect(screen.getByTestId('workspace-switcher-name').textContent).toBe('platform');
    // The popup marks the selection, not the crumb's workspace.
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    const marked = screen
      .getAllByTestId('workspace-switcher-row')
      .filter(r => r.querySelector('[aria-current="true"]'));
    expect(marked.map(r => r.textContent)).toEqual([expect.stringContaining('Loading')]);
  });

  it('without loadIndexSummary the crumb shows no counters', () => {
    render(() => (
      <WorkspaceSwitcher compact workspaces={[HARBOR, PLATFORM]} currentWorkspace={HARBOR} />
    ));
    expect(screen.queryByTestId('workspace-crumb-counters')).toBeNull();
  });
});

describe('a loader that throws synchronously', () => {
  it('counts as a rejection: the page renders and no counters are shown', async () => {
    const load = vi.fn((): Promise<WorkspaceIndexSummary | null> => {
      throw new Error('no api client');
    });
    render(() => (
      <PageTitleCrumbs
        services={{ workspaces: () => [HARBOR, PLATFORM], loadIndexSummary: load }}
        title="Page title"
      />
    ));
    expect(screen.getByRole('heading', { name: 'Page title' })).toBeTruthy();
    expect(load).toHaveBeenCalledWith(HARBOR);
    await waitFor(() =>
      expect(screen.getByTestId('workspace-crumb-counters').getAttribute('data-state')).toBe(
        'unavailable',
      ),
    );
    expect(within(screen.getByTestId('workspace-crumb-counters')).queryByRole('link')).toBeNull();

    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    expect(screen.getByTestId('workspace-switcher-popup')).toBeTruthy();
    expect(load).toHaveBeenCalledWith(PLATFORM);
    await waitFor(() =>
      expect(within(row('platform')).queryByTestId('workspace-counters-loading')).toBeNull(),
    );
    expect(within(row('platform')).queryByRole('link')).toBeNull();
    expect(within(row('agent-harbor')).queryByRole('link')).toBeNull();
  });
});
