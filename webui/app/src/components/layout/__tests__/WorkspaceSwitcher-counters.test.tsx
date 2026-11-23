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

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

import { WorkspaceSwitcher } from '../WorkspaceSwitcher';
import { AGENT_HARBOR_INDEX, PLATFORM_INDEX } from '../../../stories/fixtures/workspace-index';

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

  it('wsix_areq2_asks_only_when_the_popup_opens', () => {
    const load = vi.fn(() => never<WorkspaceIndexSummary>());
    render(() => (
      <WorkspaceSwitcher
        workspaces={[HARBOR, PLATFORM]}
        currentWorkspace={HARBOR}
        loadIndexSummary={load}
      />
    ));
    expect(load).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('workspace-switcher-trigger'));
    expect(load).toHaveBeenCalledTimes(2);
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
