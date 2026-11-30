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
import { manyFeedbackRequests, richFeedbackRequests } from '../../stories/fixtures/feedback';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import userEvent from '@testing-library/user-event';
import { QuestionStrip, expandTransitionMs } from '../../components/task-details/QuestionStrip';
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

  it('its resize observer writes nothing in its own callback: the measure runs in the next frame', async () => {
    // jsdom has no ResizeObserver, so this one is a stand-in that hands its
    // callback to the test. A write inside the callback would resize the
    // observed strip in the same observation round, which a browser reports
    // as "ResizeObserver loop completed with undelivered notifications".
    const callbacks: ResizeObserverCallback[] = [];
    const frames: FrameRequestCallback[] = [];
    const saved = {
      observer: globalThis.ResizeObserver,
      raf: globalThis.requestAnimationFrame,
      caf: globalThis.cancelAnimationFrame,
    };
    globalThis.ResizeObserver = class {
      constructor(callback: ResizeObserverCallback) {
        callbacks.push(callback);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    } as unknown as typeof ResizeObserver;
    globalThis.requestAnimationFrame = callback => frames.push(callback);
    globalThis.cancelAnimationFrame = () => {};
    try {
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
      const form = screen.getByTestId('feedback-request-form-fb-many-1');
      await waitFor(() => expect(callbacks).toHaveLength(1));
      const before = form.style.maxHeight;
      // The strip's size changes: the rows end lower.
      screen.getByTestId('feedback-requests-rows').getBoundingClientRect = rect(0, 114);
      callbacks[0]!([], {} as ResizeObserver);
      callbacks[0]!([], {} as ResizeObserver);
      expect(form.style.maxHeight).toBe(before);
      // Two notifications, one measure, in the next frame.
      expect(frames).toHaveLength(1);
      frames.splice(0).forEach(run => run(0));
      expect(form.style.maxHeight).toBe('706px');
    } finally {
      globalThis.ResizeObserver = saved.observer;
      globalThis.requestAnimationFrame = saved.raf;
      globalThis.cancelAnimationFrame = saved.caf;
    }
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

describe('a question row opens in place (FB-26; the operator, 2026-11-25)', () => {
  const three = () => manyFeedbackRequests(defaultTaskDetailsFixture().session.id, 3);

  function renderStrip(css?: string) {
    const [openId, setOpenId] = createSignal<string | null>(null);
    if (css) {
      const style = document.createElement('style');
      style.textContent = css;
      document.head.append(style);
    }
    render(() => (
      <QuestionStrip
        questions={three()}
        openId={openId()}
        onOpen={setOpenId}
        asker={() => 'codex'}
        form={item => <textarea aria-label="Your answer" data-testid={`answer-${item().id}`} />}
      />
    ));
    return { openId, setOpenId };
  }
  afterEach(() => document.head.querySelectorAll('style').forEach(style => style.remove()));

  it('Enter and Space open the row as the header of its form; aria-expanded follows', async () => {
    const user = userEvent.setup();
    const { openId } = renderStrip();
    const header = screen.getByTestId('feedback-request-fb-many-1');
    const row = screen.getByTestId('feedback-request-row-fb-many-1');
    expect(header.getAttribute('aria-expanded')).toBe('false');
    expect(row.hasAttribute('data-open')).toBe(false);
    header.focus();
    await user.keyboard('{Enter}');
    expect(openId()).toBe('fb-many-1');
    expect(header.getAttribute('aria-expanded')).toBe('true');
    expect(row.hasAttribute('data-open')).toBe(true);
    // The body grows from the row's bottom edge: it is laid out at 0 first,
    // then expanded.
    const body = screen.getByTestId('feedback-request-body-fb-many-1');
    await waitFor(() => expect(body.hasAttribute('data-expanded')).toBe(true));
    expect(row.contains(screen.getByTestId('answer-fb-many-1'))).toBe(true);
    // The chevron turns with it.
    const chevron = () => header.querySelector('polyline')!.getAttribute('points');
    expect(chevron()).toBe('4 10 8 6 12 10');
    await user.keyboard(' ');
    expect(openId()).toBeNull();
    expect(header.getAttribute('aria-expanded')).toBe('false');
    expect(chevron()).toBe('4 6 8 10 12 6');
  });

  it('Escape in the form closes the row and gives the focus back to its header', async () => {
    const { openId, setOpenId } = renderStrip();
    setOpenId('fb-many-2');
    const answer = await screen.findByTestId('answer-fb-many-2');
    answer.focus();
    const escape = fireEvent.keyDown(answer, { key: 'Escape' });
    expect(escape).toBe(false); // handled: the page does not also leave
    expect(openId()).toBeNull();
    const header = screen.getByTestId('feedback-request-fb-many-2');
    expect(header.getAttribute('aria-expanded')).toBe('false');
    expect(document.activeElement).toBe(header);
  });

  it('with motion off (no transition) the row closes at once', async () => {
    const { setOpenId } = renderStrip('.question-expand { transition-duration: 0.01ms; }');
    setOpenId('fb-many-1');
    await screen.findByTestId('feedback-request-form-fb-many-1');
    setOpenId(null);
    expect(screen.queryByTestId('feedback-request-body-fb-many-1')).toBeNull();
    expect(screen.getByTestId('feedback-request-row-fb-many-1').hasAttribute('data-open')).toBe(
      false,
    );
    // The slot lets go of the collapsed height.
    expect(screen.getByTestId('feedback-requests-slot').style.height).toBe('');
  });

  it('with motion on, the row shrinks back and goes once its transition ends', async () => {
    const { setOpenId } = renderStrip('.question-expand { transition-duration: 180ms; }');
    setOpenId('fb-many-1');
    const body = await screen.findByTestId('feedback-request-body-fb-many-1');
    await waitFor(() => expect(body.hasAttribute('data-expanded')).toBe(true));
    setOpenId(null);
    // Closing: collapsed to 0, still the open surface until the end.
    expect(body.hasAttribute('data-expanded')).toBe(false);
    expect(screen.getByTestId('feedback-request-row-fb-many-1').hasAttribute('data-open')).toBe(
      true,
    );
    expect(screen.getByTestId('feedback-request-fb-many-1').getAttribute('aria-expanded')).toBe(
      'false',
    );
    fireEvent.transitionEnd(body);
    expect(screen.queryByTestId('feedback-request-body-fb-many-1')).toBeNull();
  });

  it('reads its timing from the CSS transition, 0 when motion is off', () => {
    const element = document.createElement('div');
    document.body.append(element);
    const at = (duration: string, delay = '0s') => {
      element.style.transitionDuration = duration;
      element.style.transitionDelay = delay;
      return expandTransitionMs(element);
    };
    expect(at('0s')).toBe(0);
    expect(at('0.01ms')).toBe(0);
    expect(at('180ms')).toBe(180);
    expect(at('0.2s')).toBe(200);
    expect(at('150ms, 0s')).toBe(150);
    expect(expandTransitionMs(undefined)).toBe(0);
    element.remove();
  });
});

describe('no fork point inside an open question (TDP-AREQ7; the operator, 2026-11-25)', () => {
  // The operator: the "fork here" UI appeared on the line between a
  // question's choices and its submit button. The strip lies over the feed;
  // the feed is its own stacking context, so the feed's fork points never
  // come up through the open form, and the strip has none of its own.
  async function expectNoForkPointInStrip(formTestId: string) {
    const form = await screen.findByTestId(formTestId);
    const strip = screen.getByTestId('feedback-requests');
    expect(strip.contains(form)).toBe(true);
    await waitFor(() =>
      expect(
        document.querySelectorAll('[data-testid="branch-insertion-point"]').length,
      ).toBeGreaterThan(0),
    );
    expect(strip.querySelector('[data-testid="branch-insertion-point"]')).toBeNull();
    // The stacking contract: the strip's slot is positioned at z-20 over a
    // feed that is an isolated stacking context (jsdom has no hit testing;
    // the Storybook check hovers the line between choices and submit).
    const slot = screen.getByTestId('feedback-requests-slot');
    expect(slot.classList).toContain('relative');
    expect(slot.classList).toContain('z-20');
    const feed = screen.getByTestId('activity-timeline');
    expect(feed.classList).toContain('isolate');
    expect(feed.contains(strip)).toBe(false);
  }

  it('a plain question: its field and its Send are one unit', async () => {
    renderPage(twelve(), 'fb-many-7');
    await expectNoForkPointInStrip('feedback-request-form-fb-many-7');
  });

  it("the agent's custom form: a sandboxed frame inside the one open row", async () => {
    const base = defaultTaskDetailsFixture();
    const fixture = {
      ...base,
      feedback: [...(base.feedback ?? []), ...richFeedbackRequests(base.session.id)],
    };
    renderPage(fixture as ReturnType<typeof twelve>, 'fb-rotation-policy');
    await expectNoForkPointInStrip('feedback-request-form-fb-rotation-policy');
    const frame = screen.getByTestId('feedback-form-frame');
    expect(frame.tagName).toBe('IFRAME');
    // Scripts only: an opaque origin, no access to the page's DOM or styles.
    expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
  });
});
