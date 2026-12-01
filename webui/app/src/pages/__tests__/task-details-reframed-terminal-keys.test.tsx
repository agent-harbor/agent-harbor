/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The asking session's terminal inside a reframed question's form, with the
 * real xterm.js (TDP-AREQ26; ux-home's MQ6 review item 1). xterm.js takes Esc
 * for the agent and stops it, so Esc cannot leave the terminal the way it
 * leaves the GUI and LLM views (a keyboard trap). Until a single leave key is
 * approved (TerminalPanel's `isTerminalLeaveKey`, none bound), the terminal is
 * left with a click outside it, the view's label says so, and Esc in the
 * terminal never closes the question.
 *
 * Nothing is mocked: the page is the production View over the stand-in
 * services, and the terminal is xterm.js itself. jsdom lacks `matchMedia`,
 * which xterm.js reads for the device pixel ratio; it is filled in below, as
 * in task-details-stories-views.test.tsx.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import { reframedQuestionExamples } from '../../stories/fixtures/feedback';
import {
  agentsTaskDetailsFixture,
  createMockTaskDetailsServices,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import {
  TERMINAL_LEAVE_EVENT,
  isTerminalLeaveKey,
} from '../../components/task-details/TerminalPanel';
import { createTaskDetailsPageVM } from '../task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../task-details/TaskDetailsPageView';

const REFRAMED = 'fb-reframed-token-store';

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
beforeEach(() => {
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1280 });
});

function renderReframedTui() {
  const base = agentsTaskDetailsFixture(2);
  const fixture: TaskDetailsFixture = {
    ...base,
    centerView: 'terminal',
    feedback: reframedQuestionExamples(base.session.id),
  };
  const items: InboxItem[] = [
    {
      id: 'inbox-token-store',
      kind: 'blocked_question',
      session: { id: fixture.session.id, agent: 'codex', status: 'running' },
      priority: 'normal',
      effectivePriority: 'normal',
      position: 1,
      explanation: 'Normal priority · with the Manager',
      enteredAt: '2026-01-26T10:24:00Z',
      requestId: REFRAMED,
    },
  ];
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  render(() => (
    <StorybookProviders>
      <FakeInboxProvider items={items}>
        <MemoryRouter history={history}>
          <Route
            path="/tasks/:id"
            component={() => (
              <Suspense fallback={<p>loading</p>}>
                <TaskDetailsPageView
                  vm={createTaskDetailsPageVM(createMockTaskDetailsServices(fixture), {
                    openFeedbackId: REFRAMED,
                  })}
                />
              </Suspense>
            )}
          />
        </MemoryRouter>
      </FakeInboxProvider>
    </StorybookProviders>
  ));
}

/** The embedded view on its TUI, the real xterm.js input in the form. */
async function openEmbeddedTerminal() {
  renderReframedTui();
  fireEvent.click(await screen.findByTestId('embedded-session-view-tab-terminal'));
  const region = await screen.findByTestId('embedded-session-view-region');
  const input = await waitFor(
    () => {
      const field = region.querySelector<HTMLTextAreaElement>('.xterm-helper-textarea');
      expect(field).not.toBeNull();
      return field!;
      // xterm.js loads on first use: the first test waits for it.
    },
    { timeout: 15_000 },
  );
  return { region, input };
}

describe("the terminal's leave key", () => {
  it('none is bound yet: Esc, Shift+Esc and Ctrl+] all stay with the terminal', () => {
    const key = (init: KeyboardEventInit) => isTerminalLeaveKey(new KeyboardEvent('keydown', init));
    expect(key({ key: 'Escape', code: 'Escape' })).toBe(false);
    expect(key({ key: 'Escape', code: 'Escape', shiftKey: true })).toBe(false);
    expect(key({ key: ']', code: 'BracketRight', ctrlKey: true })).toBe(false);
  });
});

// The page and xterm.js load cold in the first test; under a parallel run
// that takes longer than the default 5 s.
describe("a reframed question's embedded terminal (real xterm.js)", { timeout: 30_000 }, () => {
  it('says how to leave it: a click outside, not Esc', async () => {
    const { region } = await openEmbeddedTerminal();
    expect(region.getAttribute('aria-label')).toMatch(/click outside it to leave it/);
    expect(region.getAttribute('aria-label')).not.toMatch(/Escape/);
  });

  it("Esc in the terminal is the agent's: it neither leaves the view nor closes the question", async () => {
    const { region, input } = await openEmbeddedTerminal();
    fireEvent.pointerDown(input);
    input.focus();
    expect(region.hasAttribute('data-entered')).toBe(true);
    let reachedThePage = false;
    const listen = () => (reachedThePage = true);
    document.addEventListener('keydown', listen);
    try {
      fireEvent.keyDown(input, { key: 'Escape', code: 'Escape', keyCode: 27 });
    } finally {
      document.removeEventListener('keydown', listen);
    }
    // xterm.js took it (for the agent) and stopped it: the trap the label names.
    expect(reachedThePage).toBe(false);
    expect(document.activeElement).toBe(input);
    expect(region.hasAttribute('data-entered')).toBe(true);
    expect(screen.getByTestId(`feedback-request-${REFRAMED}`).getAttribute('aria-expanded')).toBe(
      'true',
    );
  });

  it('a click outside the terminal leaves it', async () => {
    const { region, input } = await openEmbeddedTerminal();
    fireEvent.pointerDown(input);
    input.focus();
    const outside = within(screen.getByTestId(`feedback-request-form-${REFRAMED}`)).getByTestId(
      'embedded-session-view-tab-activity',
    );
    fireEvent.pointerDown(outside);
    outside.focus();
    expect(region.hasAttribute('data-entered')).toBe(false);
    expect(region.contains(document.activeElement)).toBe(false);
  });

  it("the terminal's leave event (its key, once approved) returns the focus to the view", async () => {
    const { region, input } = await openEmbeddedTerminal();
    fireEvent.pointerDown(input);
    input.focus();
    input.dispatchEvent(new CustomEvent(TERMINAL_LEAVE_EVENT, { bubbles: true }));
    expect(document.activeElement).toBe(region);
    expect(region.hasAttribute('data-entered')).toBe(false);
  });
});
