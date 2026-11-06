/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ16: switching the centre column between Activity and Terminal changes
 * the centre column and nothing else. The changes sidebar keeps its visibility,
 * the file open in it, and is not refetched.
 *
 * The operator, 2026-11-06: "Switching between 'Activity' and 'Terminal' doesn't
 * preserve the state of the changes sidebar. I'm switching just the central
 * column, so the sidebar should stay in its current state."
 *
 * Real page ViewModels over the mock services. The mock API is wrapped only to
 * count the calls the switch makes; nothing is replaced.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stories/pages/task-details-mock-services';
import { createTaskDetailsPagesVM } from '../task-details/task-details-pages-vm';

afterEach(() => cleanup());

type Page = ReturnType<ReturnType<typeof createTaskDetailsPagesVM>['pageFor']>;

/** Lets effects and resources of the page settle, as they do between two user actions. */
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

/**
 * Renders the page once and hands it to `body` after it has settled. The mock
 * API is wrapped so every call is recorded; the returned list is that record.
 */
async function renderedPage(): Promise<{ page: Page; calls: string[] }> {
  const fixture = defaultTaskDetailsFixture();
  const services = createMockTaskDetailsServices(fixture, []);
  const calls: string[] = [];
  // The mock API is a Proxy with no enumerable keys, so its methods are wrapped
  // through the get trap; each function read is recorded as a call by name.
  const recordingApi = new Proxy(services.api, {
    get(target, key) {
      const value: unknown = Reflect.get(target, key);
      if (typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        calls.push(String(key));
        return value.apply(target, args);
      };
    },
  });
  let page: Page | undefined;
  const Probe = () => {
    const pages = createTaskDetailsPagesVM(
      { ...services, api: recordingApi },
      {
        next: () => null,
        prev: () => null,
        opening: () => null,
      },
    );
    page = pages.pageFor(fixture.taskId);
    return null;
  };
  render(() => (
    <StorybookProviders>
      <Probe />
    </StorybookProviders>
  ));
  await settle();
  if (!page) throw new Error('the page ViewModel was not created');
  return { page, calls };
}

describe('task details: the sidebars keep their state across the view switch', () => {
  it('tdp_areq16_switching_the_center_view_keeps_the_files_sidebar', async () => {
    const { page } = await renderedPage();
    page.setFilesVisible(true);
    page.setOpenedReadonlyFile({
      path: 'src/lib/example.ts',
      state: { loading: false, text: 'export const example = 1;' },
    });
    const opened = page.openedReadonlyFile();
    expect(opened).not.toBeNull();

    page.switchCenterView('terminal');
    await settle();
    page.switchCenterView('activity');
    await settle();
    page.switchCenterView('terminal');
    await settle();

    expect(page.centerView()).toBe('terminal');
    expect(page.isFilesVisible()).toBe(true);
    expect(page.openedReadonlyFile()).toBe(opened);
    expect(page.taskDetailsLayout().isFilesVisible).toBe(true);
  });

  it('tdp_areq16_switching_the_center_view_refetches_nothing', async () => {
    const { page, calls } = await renderedPage();
    page.setFilesVisible(true);
    await settle();
    // Guard against a recorder that sees nothing: the page itself reads the API while it loads.
    expect(calls.length).toBeGreaterThan(0);
    const before = calls.length;

    page.switchCenterView('activity');
    await settle();
    page.switchCenterView('terminal');
    await settle();
    page.switchCenterView('activity');
    await settle();

    // The terminal socket URL is built on the Terminal switch; it is not a read of
    // the sidebars, so it is the only call the switch may make.
    const sidebarReads = calls.slice(before).filter(name => name !== 'getSessionTerminalWsUrl');
    expect(sidebarReads).toEqual([]);
  });

  // PLB-AREQ8: a remount of the page (the route rebuilds its ViewModels) keeps the
  // files sidebar the viewer closed. The second render reads the session storage the
  // first one wrote, through a viewer state it creates itself.
  it('plb_areq8_the_files_sidebar_survives_a_page_remount', async () => {
    window.sessionStorage.clear();
    const first = await renderedPage();
    first.page.setFilesVisible(false);
    await settle();
    expect(first.page.isFilesVisible()).toBe(false);

    cleanup();
    const remounted = await renderedPage();
    expect(remounted.page.isFilesVisible()).toBe(false);
  });
});
