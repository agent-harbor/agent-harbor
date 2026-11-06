/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1: Next is a visibility swap, so the page it reveals must look the way the
 * page it leaves does. What the viewer chose (Activity or Terminal, the sessions
 * sidebar open or closed) is one set of choices for all the pages kept mounted, not
 * one per page. A reviewer found the warm page ignoring both, so Next flipped the layout.
 *
 * Real page ViewModels over the mock services; nothing else is faked.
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

/** Builds the shown page and the warm next page inside the app's providers, then runs `body` on them. */
function twoPages(body: (shown: Page, warm: Page) => void): void {
  const fixture = defaultTaskDetailsFixture();
  const services = createMockTaskDetailsServices(fixture, []);
  let failure: unknown;
  const Probe = () => {
    const pages = createTaskDetailsPagesVM(services, {
      next: () => 'task-next',
      prev: () => null,
      opening: () => null,
    });
    try {
      body(pages.pageFor(fixture.taskId), pages.pageFor('task-next'));
    } catch (error) {
      failure = error;
    }
    return null;
  };
  render(() => (
    <StorybookProviders>
      <Probe />
    </StorybookProviders>
  ));
  if (failure) throw failure;
}

describe('task details: the viewer’s choices are shared by the pages kept mounted', () => {
  it('tdp_areq1_closing_the_sidebar_on_the_shown_page_closes_it_on_the_warm_page', () => {
    twoPages((shown, warm) => {
      expect(warm.isTaskListVisible()).toBe(true);
      shown.setTaskListVisible(false);
      expect(warm.isTaskListVisible()).toBe(false);
    });
  });

  it('tdp_areq1_choosing_a_view_on_the_shown_page_is_the_choice_of_the_warm_page', () => {
    twoPages((shown, warm) => {
      shown.switchCenterView('activity');
      expect(warm.centerViewChoice()).toBe('activity');
      shown.switchCenterView('terminal');
      // The choice is the viewer's; whether a terminal shows still depends on the session having one.
      expect(warm.centerViewChoice()).toBe('terminal');
    });
  });
});
