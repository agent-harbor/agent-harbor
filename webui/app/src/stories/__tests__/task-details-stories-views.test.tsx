/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ13, amendment of 2026-11-19 (specs/WebUI-Testing-Architecture.md):
 * every story of the task page (the page with the GUI/TUI/RAW LLM switch)
 * serves a recording in all three views, the default story included, so
 * switching views in any story shows real content: the feed has cards, the
 * terminal has text, and RAW LLM lists at least one exchange.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import type { JSX } from 'solid-js';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';

import * as stories from '../pages/TaskDetails.stories';

afterEach(cleanup);

// xterm asks for the device pixel ratio's media query, which jsdom lacks.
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
  args?: Record<string, unknown>;
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

const pageStories = Object.entries(stories as unknown as Record<string, StoryLike>).filter(
  ([name, story]) => name !== 'default' && typeof story?.render === 'function',
);

function renderStory(story: StoryLike) {
  const history = createMemoryHistory();
  history.set({ value: '/tasks/story' });
  render(() => (
    <MemoryRouter history={history}>
      <Route path="/tasks/:id" component={() => story.render!(story.args ?? {}, {})} />
    </MemoryRouter>
  ));
}

const TIMEOUT = { timeout: 20_000 };

describe('wta_areq13 every task page story serves a recording in GUI, TUI and RAW LLM', () => {
  it('has stories to check', () => {
    expect(pageStories.length).toBeGreaterThan(20);
  });

  for (const [name, story] of pageStories) {
    it(`${name}: the feed, the terminal and the LLM traffic show content`, async () => {
      renderStory(story);
      // GUI: the recorded run's cards.
      fireEvent.click(await screen.findByTestId('center-view-tab-activity', {}, TIMEOUT));
      await waitFor(
        () =>
          expect(document.querySelectorAll('[data-testid="activity-card"]').length).toBeGreaterThan(
            0,
          ),
        TIMEOUT,
      );
      // TUI: the recorded terminal's text.
      fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
      await waitFor(
        () => expect(document.querySelector('.xterm-rows')?.textContent?.trim() ?? '').not.toBe(''),
        TIMEOUT,
      );
      // RAW LLM: the recorded exchanges.
      fireEvent.click(screen.getByTestId('center-view-tab-raw-llm'));
      await waitFor(
        () => expect(document.querySelectorAll('[data-exchange-id]').length).toBeGreaterThan(0),
        TIMEOUT,
      );
    }, 90_000);
  }
});
