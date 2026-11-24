/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every surface that names a model shows its user-facing name (the one
 * mapping, assets/model-names.json): no story of the task page, and none of
 * the components that name a model, renders a raw `claude-*` / `gpt-*` id as
 * text. A raw id may appear only in a tooltip (an attribute), in the RAW LLM
 * view's raw tabs and on the model dialog's id line; the TUI view is the
 * agent's own screen and is not ours to rename.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Dynamic } from 'solid-js/web';
import type { Component, JSX } from 'solid-js';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';

import * as conversationTurnStories from '../../components/task-details/ConversationTurnCard.stories';
import * as llmRequestDetailStories from '../../components/task-details/LlmRequestDetailModal.stories';
import * as llmRequestCardStories from '../../components/task-details/cards/LlmRequestCard.stories';
import * as taskDetailsStories from '../pages/TaskDetails.stories';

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

/** Where a raw id is allowed: the agent's terminal, the dialog's id line, the RAW LLM raw tabs. */
const EXEMPT = [
  '.xterm',
  '[data-testid="model-switch-model-id"]',
  '[data-testid="llm-traffic-detail"]',
].join(', ');

/** A raw Claude or GPT model id (the ids are lower-case; a name such as "GPT-4o" is not one). */
const RAW_ID = /\b(?:claude-(?:\d+-(?:\d+-)?)?(?:opus|sonnet|haiku)[\w.-]*|gpt-\d[\w.-]*)/;

/** The raw model ids rendered as text, outside the exempt places. */
function rawIdsShown(root: ParentNode = document.body): string[] {
  const found: string[] = [];
  const walker = document.createTreeWalker(root as Node, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const match = RAW_ID.exec(node.textContent ?? '');
    if (!match) continue;
    if (node.parentElement?.closest(EXEMPT)) continue;
    const where = node.parentElement?.closest('[data-testid]')?.getAttribute('data-testid');
    found.push(`${match[0]} (in ${where ?? node.parentElement?.tagName})`);
  }
  return found;
}

interface StoryLike {
  args?: Record<string, unknown>;
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

function storiesOf(module: Record<string, unknown>): [string, StoryLike][] {
  return Object.entries(module as Record<string, StoryLike>).filter(
    ([name, story]) => name !== 'default' && typeof story === 'object' && story !== null,
  );
}

function renderPageStory(story: StoryLike) {
  const history = createMemoryHistory();
  history.set({ value: '/tasks/story' });
  render(() => (
    <MemoryRouter history={history}>
      <Route path="/tasks/:id" component={() => story.render!(story.args ?? {}, {})} />
    </MemoryRouter>
  ));
}

const TIMEOUT = { timeout: 20_000 };

describe('no story renders a raw model id outside a tooltip', () => {
  const pageStories = storiesOf(taskDetailsStories).filter(
    ([, story]) => typeof story.render === 'function',
  );

  for (const [name, story] of pageStories) {
    it(`TaskDetails/${name}: the feed, the status row and RAW LLM name models`, async () => {
      renderPageStory(story);
      fireEvent.click(await screen.findByTestId('center-view-tab-activity', {}, TIMEOUT));
      await waitFor(
        () =>
          expect(document.querySelectorAll('[data-testid="activity-card"]').length).toBeGreaterThan(
            0,
          ),
        TIMEOUT,
      );
      expect(rawIdsShown()).toEqual([]);
      fireEvent.click(screen.getByTestId('center-view-tab-raw-llm'));
      await waitFor(
        () => expect(document.querySelectorAll('[data-exchange-id]').length).toBeGreaterThan(0),
        TIMEOUT,
      );
      expect(rawIdsShown()).toEqual([]);
    }, 90_000);
  }

  const componentStories: [string, Record<string, unknown>][] = [
    ['LlmRequestCard', llmRequestCardStories],
    ['LlmRequestDetailModal', llmRequestDetailStories],
    ['ConversationTurnCard', conversationTurnStories],
  ];
  for (const [title, module] of componentStories) {
    const component = (module['default'] as { component: Component<Record<string, unknown>> })
      .component;
    for (const [name, story] of storiesOf(module)) {
      it(`${title}/${name}`, () => {
        render(() =>
          story.render ? (
            story.render(story.args ?? {}, {})
          ) : (
            <Dynamic component={component} {...(story.args ?? {})} />
          ),
        );
        expect(document.body.textContent).not.toBe('');
        expect(rawIdsShown()).toEqual([]);
      });
    }
  }
});
