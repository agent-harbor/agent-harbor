/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Too many questions (TDP-AREQ22, amended 2026-11-19, later): at most three
 * rows show; with more, the strip's header reads `Questions 1–3 of N`, ‹ and ›
 * page by whole pages, "All N" lists every question to jump to, opening a
 * question shows its page and its form takes the rest of the column, and the
 * inbox's Next pages the strip to the question it lands on.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense, createSignal } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { afterEach, describe, expect, it } from 'vitest';

import {
  questionForInboxItem,
  questionPageCount,
  questionPageOf,
  questionStripHeader,
} from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import { manyFeedbackRequests } from '../../stories/fixtures/feedback';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import { QuestionStrip } from '../../components/task-details/QuestionStrip';
import { createTaskDetailsPageVM } from '../task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../task-details/TaskDetailsPageView';

afterEach(cleanup);

const twelve = () => {
  const base = defaultTaskDetailsFixture();
  return { ...base, feedback: manyFeedbackRequests(base.session.id, 12) };
};

/** One stand-in inbox item per question, in the strip's order. */
const inboxFor = (fixture: ReturnType<typeof twelve>): InboxItem[] =>
  fixture.feedback.map((question, index) => ({
    id: question.id,
    kind: 'async_feedback',
    session: { id: fixture.session.id, agent: 'codex', status: 'running' },
    priority: 'normal',
    effectivePriority: 'normal',
    position: index + 1,
    explanation: 'Normal priority · agent still working',
    enteredAt: '2026-01-26T10:24:00Z',
  }));

function renderPage(fixture = twelve(), openFeedbackId?: string) {
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  render(() => (
    <StorybookProviders>
      <FakeInboxProvider items={inboxFor(fixture)}>
        <MemoryRouter history={history}>
          <Route
            path="/tasks/:id"
            component={() => (
              <Suspense fallback={<p>loading</p>}>
                <TaskDetailsPageView
                  vm={createTaskDetailsPageVM(
                    createMockTaskDetailsServices(fixture),
                    openFeedbackId ? { openFeedbackId } : {},
                  )}
                />
              </Suspense>
            )}
          />
        </MemoryRouter>
      </FakeInboxProvider>
    </StorybookProviders>
  ));
}

const rowIds = (strip: HTMLElement) =>
  [...strip.querySelectorAll('[aria-expanded][data-testid^="feedback-request-fb-"]')].map(row =>
    row.getAttribute('data-testid')!.replace('feedback-request-', ''),
  );

describe('the question paging', () => {
  it('pages twelve questions by three: 1–3, 4–6, 7–9, 10–12', () => {
    expect(questionPageCount(12)).toBe(4);
    expect(questionPageCount(3)).toBe(1);
    expect(questionPageCount(0)).toBe(1);
    expect(questionPageOf(6)).toBe(2);
    expect(questionStripHeader(0, 12)).toBe('Questions 1–3 of 12');
    expect(questionStripHeader(2, 12)).toBe('Questions 7–9 of 12');
    expect(questionStripHeader(3, 10)).toBe('Questions 10 of 10');
    // Past the end: the last page.
    expect(questionStripHeader(9, 12)).toBe('Questions 10–12 of 12');
  });

  it('finds the question an inbox item lands on: its id, its text, else its session (async feedback only)', () => {
    const questions = [
      { id: 'a', question: 'One?', sessionId: 's1' },
      { id: 'b', question: 'Two?', sessionId: 's1' },
    ];
    const item = (fields: Partial<InboxItem>) =>
      ({ id: 'x', kind: 'async_feedback', session: { id: 's1' }, ...fields }) as InboxItem;
    expect(questionForInboxItem(item({ id: 'b' }), questions)).toBe('b');
    expect(questionForInboxItem(item({ question: 'Two?' }), questions)).toBe('b');
    expect(questionForInboxItem(item({}), questions)).toBe('a');
    expect(questionForInboxItem(item({ session: { id: 's2' } as never }), questions)).toBeNull();
    expect(questionForInboxItem(item({ kind: 'blocked_question' }), questions)).toBeNull();
    expect(questionForInboxItem(item({ kind: 'ended_turn', id: 'a' }), questions)).toBeNull();
  });
});

describe("the task page's twelve questions", () => {
  it('shows three rows under "Questions 1–3 of 12"; ‹ › page by whole pages', async () => {
    renderPage();
    const strip = await screen.findByTestId('feedback-requests');
    expect(within(strip).getByTestId('feedback-requests-header').textContent).toBe(
      'Questions 1–3 of 12',
    );
    expect(rowIds(strip)).toEqual(['fb-many-1', 'fb-many-2', 'fb-many-3']);
    const prev = within(strip).getByTestId('feedback-requests-prev-page') as HTMLButtonElement;
    const next = within(strip).getByTestId('feedback-requests-next-page') as HTMLButtonElement;
    expect(prev.disabled).toBe(true);
    fireEvent.click(next);
    expect(within(strip).getByTestId('feedback-requests-header').textContent).toBe(
      'Questions 4–6 of 12',
    );
    expect(rowIds(strip)).toEqual(['fb-many-4', 'fb-many-5', 'fb-many-6']);
    fireEvent.click(next);
    fireEvent.click(next);
    expect(rowIds(strip)).toEqual(['fb-many-10', 'fb-many-11', 'fb-many-12']);
    expect(next.disabled).toBe(true);
    fireEvent.click(prev);
    expect(rowIds(strip)).toEqual(['fb-many-7', 'fb-many-8', 'fb-many-9']);
  });

  it('"All 12" lists every question; choosing one opens it on its page', async () => {
    renderPage();
    const strip = await screen.findByTestId('feedback-requests');
    const all = within(strip).getByTestId('feedback-requests-all');
    expect(all.textContent).toBe('All 12');
    fireEvent.click(all);
    const list = within(strip).getByTestId('feedback-requests-list');
    const entries = within(list).getAllByTestId('feedback-requests-list-item');
    expect(entries).toHaveLength(12);
    expect(entries[9]!.textContent).toContain('Notice');
    fireEvent.click(entries[10]!);
    expect(within(strip).queryByTestId('feedback-requests-list')).toBeNull();
    expect(within(strip).getByTestId('feedback-requests-header').textContent).toBe(
      'Questions 10–12 of 12',
    );
    expect(screen.getByTestId('feedback-request-fb-many-11').getAttribute('aria-expanded')).toBe(
      'true',
    );
    expect(screen.getByTestId('feedback-request-form-fb-many-11')).toBeTruthy();
  });

  it('Escape closes the list', async () => {
    renderPage();
    const strip = await screen.findByTestId('feedback-requests');
    fireEvent.click(within(strip).getByTestId('feedback-requests-all'));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(within(strip).queryByTestId('feedback-requests-list')).toBeNull();
  });

  it('opening the 7th shows page 3', async () => {
    renderPage(twelve(), 'fb-many-7');
    const strip = await screen.findByTestId('feedback-requests');
    await waitFor(() =>
      expect(within(strip).getByTestId('feedback-requests-header').textContent).toBe(
        'Questions 7–9 of 12',
      ),
    );
    expect(screen.getByTestId('feedback-request-form-fb-many-7')).toBeTruthy();
  });

  it("the inbox's Next onto the 7th opens it and shows page 3", async () => {
    renderPage();
    const strip = await screen.findByTestId('feedback-requests');
    const field = document.createElement('textarea');
    document.body.append(field);
    try {
      for (let step = 0; step < 7; step++) {
        fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
      }
    } finally {
      field.remove();
    }
    await waitFor(() => expect(screen.getByTestId('feedback-request-form-fb-many-7')).toBeTruthy());
    expect(within(strip).getByTestId('feedback-requests-header').textContent).toBe(
      'Questions 7–9 of 12',
    );
    expect(rowIds(strip)).toEqual(['fb-many-7', 'fb-many-8', 'fb-many-9']);
  });

  it('a refresh of the same questions keeps the page the user turned to', () => {
    const base = twelve();
    const [questions, setQuestions] = createSignal(base.feedback);
    render(() => (
      <QuestionStrip
        questions={questions()}
        openId="fb-many-1"
        onOpen={() => {}}
        asker={() => 'codex'}
        form={() => <div />}
      />
    ));
    const strip = screen.getByTestId('feedback-requests');
    const header = () => within(strip).getByTestId('feedback-requests-header').textContent;
    expect(header()).toBe('Questions 1–3 of 12');
    fireEvent.click(within(strip).getByTestId('feedback-requests-next-page'));
    fireEvent.click(within(strip).getByTestId('feedback-requests-next-page'));
    expect(header()).toBe('Questions 7–9 of 12');
    // The poll brings the same questions again (new objects, same order).
    setQuestions(base.feedback.map(question => ({ ...question })));
    expect(header()).toBe('Questions 7–9 of 12');
    // The open question moves: its page shows.
    setQuestions([...base.feedback.slice(1, 5), base.feedback[0]!, ...base.feedback.slice(5)]);
    expect(header()).toBe('Questions 4–6 of 12');
  });

  it("the open form stops above the column's dock (the composer), not at its bottom", async () => {
    const base = twelve();
    const rect = (top: number, bottom: number) => () => ({ top, bottom }) as DOMRect;
    let dock: HTMLDivElement | undefined;
    render(() => (
      <div ref={el => (el.getBoundingClientRect = rect(0, 1000))}>
        <QuestionStrip
          questions={base.feedback}
          openId="fb-many-1"
          onOpen={() => {}}
          asker={() => 'codex'}
          form={() => <div />}
          bottomEdge={() => dock}
        />
        <div ref={el => ((dock = el), (el.getBoundingClientRect = rect(820, 1000)))} />
      </div>
    ));
    screen.getByTestId('feedback-requests-rows').getBoundingClientRect = rect(0, 114);
    window.dispatchEvent(new Event('resize'));
    // 820 (the dock's top) - 114 (the rows' bottom): the form's edges settle
    // on the rows' bottom edge and the dock's top (POP-54).
    await waitFor(() =>
      expect(screen.getByTestId('feedback-request-form-fb-many-1').style.maxHeight).toBe('706px'),
    );
  });

  it('three questions or fewer: no header, every row', async () => {
    const base = defaultTaskDetailsFixture();
    const fixture = { ...base, feedback: manyFeedbackRequests(base.session.id, 3) };
    renderPage(fixture);
    const strip = await screen.findByTestId('feedback-requests');
    expect(within(strip).queryByTestId('feedback-requests-pager')).toBeNull();
    expect(rowIds(strip)).toHaveLength(3);
  });
});
