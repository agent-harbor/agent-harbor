/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page stories of the pages moved onto page ViewModels after the first
 * unification pass render over their stand-ins (WTA-AREQ5, WTA-AREQ10): each
 * mounts with every network request failing the test, shows its page, and
 * runs its play function.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import * as marketplace from '../pages/Marketplace.stories';
import * as plan from '../pages/Plan.stories';
import * as scheduledTasks from '../pages/ScheduledTasks.stories';
import * as sessionAnalytics from '../pages/SessionAnalytics.stories';
import * as sharedSession from '../pages/SharedSession.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
  play?: (context: { canvasElement: HTMLElement }) => Promise<void>;
}

/** Each story file and a test id its page always draws. */
const files: [string, Record<string, unknown>, string][] = [
  ['marketplace', marketplace, '[role="tablist"]'],
  ['plan', plan, '[data-testid="plan-page"]'],
  [
    'scheduled tasks',
    scheduledTasks,
    '[data-testid="scheduled-tasks-list"], [data-testid="scheduled-task-detail"]',
  ],
  [
    'session analytics',
    sessionAnalytics,
    '[data-testid="analytics-screen"], [data-testid="session-analytics-loading"]',
  ],
  [
    'shared session',
    sharedSession,
    '[data-testid="shared-session-view"], [data-testid="shared-session-missing"]',
  ],
];

describe('page stories run over their stand-ins', () => {
  for (const [file, stories, landmark] of files) {
    for (const [name, story] of Object.entries(stories as Record<string, StoryLike>)) {
      if (name === 'default' || typeof story.render !== 'function') continue;
      it(`${file} ${name}`, async () => {
        vi.stubGlobal(
          'fetch',
          vi.fn(async (input: RequestInfo | URL) => {
            throw new Error(`a story reached the network: ${String(input)}`);
          }),
        );
        const history = createMemoryHistory();
        history.set({ value: '/' });
        const { container } = render(() => (
          <MetaProvider>
            <MemoryRouter history={history}>
              <Route path="*" component={() => story.render!({}, {})} />
            </MemoryRouter>
          </MetaProvider>
        ));
        await vi.waitFor(() => expect(container.querySelector(landmark)).not.toBeNull());
        if (story.play) await story.play({ canvasElement: container as HTMLElement });
      });
    }
  }
});
