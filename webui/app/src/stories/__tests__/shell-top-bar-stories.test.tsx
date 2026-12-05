/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `Shell/Top bar` stories are the production pages' bars (WTA-AREQ5): each
 * renders the task details or home page over the stand-ins, and each popup
 * story's play function finds its real trigger and opens its popup.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';

import * as stories from '../shell/PageTopBar.stories';

afterEach(cleanup);

beforeAll(() => {
  if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
  }
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
  play?: (context: { canvasElement: HTMLElement }) => Promise<void>;
}

const all = Object.entries(stories as unknown as Record<string, StoryLike>).filter(
  ([name, story]) => name !== 'default' && typeof story?.render === 'function',
);

describe('the Shell/Top bar stories are the pages’ bars', () => {
  it('has the stories the design review names', () => {
    expect(all.map(([name]) => name)).toEqual(
      expect.arrayContaining([
        'TaskPage',
        'TaskPageSixAgents',
        'SearchEmpty',
        'SearchKeyMenu',
        'SearchValueCompletion',
        'SearchCompletions',
        'SearchLoading',
        'SearchFails',
        'SearchNoMatches',
        'SearchEmptyLight',
        'SearchKeyMenuLight',
        'SearchValueCompletionLight',
        'SearchCompletionsLight',
        'SearchLoadingLight',
        'SearchFailsLight',
        'SearchNoMatchesLight',
        'Conversation',
        'StatusBarRow',
        'StatusBarNoInput',
        'StatusBarOneItem',
        'StatusBarTwelveItems',
        'HamburgerOpen',
        'PriorityMenuOpen',
        'WorkspaceSwitcherOpen',
        'StripPopupCommit',
        'StripPopupMoment',
        'StatusBarInboxOpen',
        'StatusBarInboxShowAll',
        'StatusBarAllShortcutsOpen',
      ]),
    );
  });

  for (const [name, story] of all) {
    it(`${name}: renders the page's bar${story.play ? ' and its play function opens the popup' : ''}`, async () => {
      const history = createMemoryHistory();
      history.set({ value: name === 'Conversation' ? '/c/conv-areq-ledger' : '/tasks/story' });
      const { container, findAllByTestId } = render(() => (
        <MetaProvider>
          <MemoryRouter history={history}>
            <Route path="*" component={() => story.render!({}, {})} />
          </MemoryRouter>
        </MetaProvider>
      ));
      // The page's own bar: the task page's header, or the home page's.
      const bar = name === 'Conversation' ? 'home-top-bar' : 'task-details-header';
      expect((await findAllByTestId(bar, {}, { timeout: 20_000 })).length).toBe(1);
      // The theme submenu places itself from the panel's measured box, which
      // jsdom does not lay out; the design review's captures check those
      // four in the browser. Their bar must still render here.
      if (story.play && !name.startsWith('HamburgerOpen'))
        await story.play({ canvasElement: container as HTMLElement });
    }, 60_000);
  }
});
