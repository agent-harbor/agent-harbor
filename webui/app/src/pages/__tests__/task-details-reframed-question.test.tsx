/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A Manager's reframed question on the task page
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26, "Observed by"): the inbox's
 * Next opens the question's form with the focus in it; the top bar pairs the
 * Manager with the asking agent, and its glyphs switch the centre column's
 * transcript and show which is selected; the form's embedded session view
 * switches GUI / TUI / LLM without a second terminal, the one terminal moving
 * into the form and back.
 *
 * The page is the production View over the stand-in services
 * (`stand-ins/task-details.ts`), as in `task-details-questions.test.tsx`.
 * Mocks: `@xterm/xterm` and its fit addon are replaced, because jsdom has no
 * canvas for xterm to draw on; the replacement counts the terminals created,
 * which is what "no second terminal" is about. Nothing else is mocked.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense } from 'solid-js';
import type { FeedbackResponseItem, InboxItem } from '@agent-harbor/rest-client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const terminals = vi.hoisted(() => ({ created: 0 }));
vi.mock('@xterm/xterm', () => ({
  // A constructor (`new Terminal(...)`): every member the panel may touch is a
  // no-op; the count of terminals created is what matters.
  Terminal: function Terminal() {
    terminals.created += 1;
    const own: Record<PropertyKey, unknown> = {};
    return new Proxy(own, {
      get: (target, key) =>
        key in target
          ? target[key]
          : key === 'buffer'
            ? { active: { length: 0, getLine: () => undefined, viewportY: 0, baseY: 0 } }
            : key === 'cols' || key === 'rows'
              ? 24
              : key === 'options'
                ? {}
                : () => ({ dispose: () => {} }),
    });
  },
}));
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    activate = () => {};
    dispose = () => {};
    fit = () => {};
    proposeDimensions = () => ({ cols: 80, rows: 24 });
  },
}));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));

import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import {
  STAND_IN_MANAGER_SESSION,
  passedOnQuestionExample,
  reframedQuestionExamples,
} from '../../stories/fixtures/feedback';
import {
  agentsTaskDetailsFixture,
  createMockTaskDetailsServices,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import { createTaskDetailsPageVM } from '../task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../task-details/TaskDetailsPageView';
import {
  embeddedViewHeight,
  embeddedViewStartsCollapsed,
  managerChipKind,
  originalQuestionOf,
} from '../../viewmodel/reframed-question-vm';

afterEach(cleanup);
beforeEach(() => {
  terminals.created = 0;
  // A window wide enough that the embedded view starts open (600 px and up).
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1280 });
});

const REFRAMED = 'fb-reframed-token-store';
const ORIGINAL = 'fb-original-token-store';

function reframedFixture(): TaskDetailsFixture {
  const base = agentsTaskDetailsFixture(2);
  return { ...base, feedback: reframedQuestionExamples(base.session.id) };
}

/** The inbox the Manager's ownership leaves: the reframed question in the original's place. */
function inboxFor(fixture: TaskDetailsFixture, kind: InboxItem['kind']): InboxItem[] {
  return [
    {
      id: 'inbox-token-store',
      kind,
      session: { id: fixture.session.id, agent: 'codex', status: 'running' },
      priority: 'normal',
      effectivePriority: 'normal',
      position: 1,
      explanation: 'Normal priority · with the Manager',
      enteredAt: '2026-01-26T10:24:00Z',
      requestId: REFRAMED,
    },
  ];
}

function renderPage(
  fixture: TaskDetailsFixture,
  options: TaskDetailsPageOptions = {},
  items: InboxItem[] = inboxFor(fixture, 'blocked_question'),
) {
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
                  vm={createTaskDetailsPageVM(createMockTaskDetailsServices(fixture), options)}
                />
              </Suspense>
            )}
          />
        </MemoryRouter>
      </FakeInboxProvider>
    </StorybookProviders>
  ));
}

/** Whether the column shows the Manager's transcript (mounted, and not hidden). */
const managerShown = () => {
  const host = screen.queryByTestId('center-view-manager-transcript');
  return !!host && !host.hasAttribute('inert');
};

/** Alt+] from a field outside the page: the inbox's Next. */
function pressNext() {
  const field = document.createElement('textarea');
  document.body.append(field);
  try {
    fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
  } finally {
    field.remove();
  }
}

describe('the reframed question rules (TDP-AREQ26)', () => {
  it('the embedded view: the larger of 320 px and 40% of the form; collapsed below 600 px', () => {
    expect(embeddedViewHeight(500)).toBe(320);
    expect(embeddedViewHeight(800)).toBe(320);
    expect(embeddedViewHeight(1000)).toBe(400);
    expect(embeddedViewHeight(Number.NaN)).toBe(320);
    expect(embeddedViewStartsCollapsed(599)).toBe(true);
    expect(embeddedViewStartsCollapsed(600)).toBe(false);
  });

  it('finds the original by its request, else by its session; chips say what the Manager did', () => {
    const [original, reframed] = reframedQuestionExamples('s1');
    expect(originalQuestionOf(reframed!, [original!, reframed!])?.id).toBe(ORIGINAL);
    const { requestId: _dropped, ...noRequest } = reframed!.reframes!;
    const bySession: FeedbackResponseItem = { ...reframed!, reframes: noRequest };
    expect(originalQuestionOf(bySession, [original!, bySession])?.id).toBe(ORIGINAL);
    expect(managerChipKind(undefined)).toBeNull();
    expect(managerChipKind({ reframedBy: true })).toBe('reframed');
    expect(managerChipKind({ answeredInTerminal: true, reframedBy: true })).toBe(
      'answered_in_terminal',
    );
  });
});

describe('a reframed question on the task page', () => {
  it("Next lands on the reframed question's form, the focus on its first control", async () => {
    renderPage(reframedFixture());
    await screen.findByTestId('feedback-requests');
    pressNext();
    const form = await screen.findByTestId(`feedback-request-form-${REFRAMED}`);
    await waitFor(() => expect(form.contains(document.activeElement)).toBe(true));
    // The question's own controls, not the original's header or the session view.
    const controls = form.querySelector('[data-question-controls]')!;
    expect(controls.contains(document.activeElement)).toBe(true);
    // Both questions on screen: the original, collapsed to its text and options.
    const original = within(form).getByTestId('reframed-original');
    expect(original.textContent).toContain('Should I store the refresh tokens');
    expect(original.textContent).toContain('Postgres');
    // Shown as a secondary action, unavailable until the server has a route.
    const askInstead = within(form).getByTestId('reframed-ask-original') as HTMLButtonElement;
    expect(askInstead.className).toContain('btn-secondary');
    expect(askInstead.disabled).toBe(true);
    expect(within(form).getByText('Not available yet')).toBeTruthy();
  });

  it("the original's row says the Manager reframed it, with the MG glyph in one chip", async () => {
    renderPage(reframedFixture());
    const row = await screen.findByTestId(`feedback-request-row-${ORIGINAL}`);
    const chip = within(row).getByTestId('manager-disposition-chip');
    expect(chip.textContent).toBe('MGReframed by the Manager');
    expect(chip.classList).toContain('chip');
    expect(chip.classList).toContain('chip-manager');
    expect(within(chip).getByTestId('role-disc').getAttribute('data-role')).toBe('manager');
  });

  it('the paired glyphs switch the transcript and show which is selected', async () => {
    renderPage(reframedFixture(), { openFeedbackId: REFRAMED });
    // Queried afresh each time: the pair moves into the asker's place once the
    // live agents are read.
    const manager = () => screen.getByRole('button', { name: "Show the Manager's transcript" });
    const asker = () => screen.getByTestId('manager-asker-pair-asker');
    // The form shows the asking session, so the column shows the Manager's.
    await screen.findByTestId('embedded-session-view-box');
    await waitFor(() => expect(manager().getAttribute('aria-pressed')).toBe('true'));
    expect(asker().getAttribute('aria-pressed')).toBe('false');
    expect(asker().getAttribute('aria-label')).toMatch(/^Show .+'s transcript$/);
    // The role glyphs, one definition: the Manager reads MG, the asker its
    // role's glyph (the implementation agent's `</>`).
    expect(manager().textContent).toBe('MG');
    expect(asker().textContent).toBe('</>');
    // The pill's own avatars, as toggles: the pair stands in the asker's
    // place, and the Manager's avatar at the end is left out while it shows.
    const row = screen.getByTestId('active-agents-row');
    expect(row.querySelector('[data-testid^="agent-avatar-"]')).toBeNull();
    expect(row.querySelector('[data-testid="manager-chevron-button"]')).not.toBeNull();
    const transcript = await screen.findByTestId('center-view-manager-transcript');
    expect(transcript.getAttribute('data-session-id')).toBe(STAND_IN_MANAGER_SESSION);
    expect(managerShown()).toBe(true);
    expect(transcript.querySelector('[data-session-view="activity"]')).not.toBeNull();
    expect(screen.getByTestId('center-session-viewer').hasAttribute('inert')).toBe(true);
    // The Instructions Card follows the Manager's transcript.
    expect(screen.getByTestId('instructions-input').getAttribute('placeholder')).toBe(
      'Message the Manager',
    );
    // The asker's glyph: the asking session's transcript, and it is selected.
    fireEvent.click(asker());
    expect(asker().getAttribute('aria-pressed')).toBe('true');
    expect(manager().getAttribute('aria-pressed')).toBe('false');
    expect(managerShown()).toBe(false);
    expect(screen.getByTestId('center-session-viewer').hasAttribute('inert')).toBe(false);
    expect(screen.getByTestId('instructions-input').getAttribute('placeholder')).not.toBe(
      'Message the Manager',
    );
    // The Manager's TUI view is its own terminal, opened the first time the
    // column shows it (task-details-per-session-viewers.test.tsx covers its
    // LLM view and the one xterm and socket per session).
    fireEvent.click(manager());
    expect(transcript.querySelector('[data-session-view="terminal"]')).toBeNull();
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    const tui = await within(transcript).findByTestId('manager-view-terminal');
    const panel = await within(tui).findByTestId('terminal-panel');
    expect(panel.getAttribute('data-session-id')).toBe(STAND_IN_MANAGER_SESSION);
    expect(within(tui).queryByTestId('open-session-page')).toBeNull();
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    fireEvent.click(asker());
    // Switching back shows the same Manager viewer, not a new one.
    fireEvent.click(manager());
    expect(manager().getAttribute('aria-pressed')).toBe('true');
    expect(managerShown()).toBe(true);
    expect(screen.getByTestId('center-view-manager-transcript')).toBe(transcript);
  });

  it("closing the form brings the column back to the asking agent's transcript", async () => {
    renderPage(reframedFixture());
    await screen.findByTestId('feedback-requests');
    pressNext();
    await waitFor(() => expect(managerShown()).toBe(true));
    const transcript = screen.getByTestId('center-view-manager-transcript');
    fireEvent.click(screen.getByTestId(`feedback-request-${REFRAMED}`));
    await waitFor(() => expect(managerShown()).toBe(false));
    // Hidden, not unmounted: reopening the form shows the same viewer.
    expect(screen.getByTestId('center-view-manager-transcript')).toBe(transcript);
    expect(screen.getByTestId('manager-asker-pair-asker').getAttribute('aria-pressed')).toBe(
      'true',
    );
  });

  it("the page's own viewer moves into the form and back: one feed, one terminal, GUI / TUI / LLM", async () => {
    const fixture = reframedFixture();
    renderPage({ ...fixture, centerView: 'terminal' }, { openFeedbackId: REFRAMED });
    const slot = await screen.findByTestId('embedded-session-viewer-slot');
    // The asker's terminal (the column shows the Manager's own beside it).
    const askerPanel = () =>
      document.querySelector<HTMLElement>(
        `[data-testid="terminal-panel"][data-session-id="${fixture.session.id}"]`,
      );
    const panel = await waitFor(() => {
      expect(askerPanel()).not.toBeNull();
      return askerPanel()!;
    });
    // Both sessions' xterms exist before counting.
    await waitFor(() => expect(terminals.created).toBe(2));
    const feed = screen.getByTestId('center-view-activity-host');
    // The form shows the asker: the column's viewer is in it, not a copy.
    await waitFor(() => expect(slot.contains(feed)).toBe(true));
    expect(slot.contains(panel)).toBe(true);
    // Two feeds on the page: the asker's (moved) and the Manager's in the column.
    expect(document.querySelectorAll('[data-testid="activity-timeline"]')).toHaveLength(2);
    expect([...document.querySelectorAll('[data-testid="center-view-activity-host"]')].length).toBe(
      1,
    );
    const created = terminals.created;
    const tabs = await screen.findByTestId('embedded-session-view-tabs');
    // The column's own switch, shared: the segmented tabs, the GUI style
    // menu and the LLM tab with its availability.
    expect(within(tabs).getByTestId('embedded-session-view-tab-terminal').classList).toContain(
      'segmented-item',
    );
    expect(within(tabs).getByTestId('activity-verbosity')).toBeTruthy();
    expect(within(tabs).getByTestId('embedded-session-view-tab-raw-llm')).toBeTruthy();
    // Opens on the GUI feed at first, whatever the column showed.
    expect(
      within(tabs).getByTestId('embedded-session-view-tab-activity').getAttribute('aria-selected'),
    ).toBe('true');
    expect(feed.hasAttribute('inert')).toBe(false);
    // Round trips: TUI, LLM, GUI, TUI — the same feed and panel, no new terminal.
    for (const view of ['terminal', 'raw-llm', 'activity', 'terminal'] as const) {
      fireEvent.click(within(tabs).getByTestId(`embedded-session-view-tab-${view}`));
      const host = slot.querySelector(`[data-session-view="${view}"]`)!;
      await waitFor(() => expect(host.hasAttribute('inert')).toBe(false));
    }
    expect(slot.contains(panel)).toBe(true);
    // One terminal per session: the asker's in the form, the Manager's in the column.
    expect(document.querySelectorAll('[data-testid="terminal-panel"]')).toHaveLength(2);
    expect(slot.querySelectorAll('[data-testid="terminal-panel"]')).toHaveLength(1);
    expect(screen.getByTestId('center-view-activity-host')).toBe(feed);
    expect(terminals.created).toBe(created);
    // The form closes: the viewer goes back to the column, on the column's view.
    fireEvent.click(screen.getByTestId(`feedback-request-${REFRAMED}`));
    const home = screen.getByTestId('session-viewer-home');
    await waitFor(() => expect(home.contains(panel)).toBe(true));
    expect(home.contains(feed)).toBe(true);
    expect(screen.getByTestId('center-view-terminal').hasAttribute('inert')).toBe(false);
    expect(askerPanel()).toBe(panel);
    expect(terminals.created).toBe(created);
  });

  it('the embedded view is one Tab stop: Enter goes in, Esc leaves to the form and keeps it open', async () => {
    renderPage(reframedFixture(), { openFeedbackId: REFRAMED });
    const region = await screen.findByTestId('embedded-session-view-region');
    region.focus();
    fireEvent.keyDown(region, { key: 'Enter' });
    expect(region.hasAttribute('data-entered')).toBe(true);
    const inside = document.activeElement as HTMLElement;
    expect(region.contains(inside) && inside !== region).toBe(true);
    fireEvent.keyDown(inside, { key: 'Escape' });
    expect(document.activeElement).toBe(region);
    expect(region.hasAttribute('data-entered')).toBe(false);
    // The row stayed open: Esc left the view, not the form.
    expect(screen.getByTestId(`feedback-request-${REFRAMED}`).getAttribute('aria-expanded')).toBe(
      'true',
    );
  });

  it('Enter goes into the view shown, never into a hidden one', async () => {
    renderPage(reframedFixture(), { openFeedbackId: REFRAMED });
    const region = await screen.findByTestId('embedded-session-view-region');
    fireEvent.click(screen.getByTestId('embedded-session-view-tab-raw-llm'));
    region.focus();
    fireEvent.keyDown(region, { key: 'Enter' });
    const inside = document.activeElement as HTMLElement;
    if (inside !== region) {
      const host = inside.closest('[data-session-view]');
      expect(host?.getAttribute('data-session-view')).toBe('raw-llm');
      expect(host?.hasAttribute('inert')).toBe(false);
    }
    expect(inside.closest('[inert]')).toBeNull();
  });

  it('full screen and back with Esc, the view never remounted', async () => {
    renderPage(reframedFixture(), { openFeedbackId: REFRAMED });
    const view = await screen.findByTestId('embedded-session-view');
    const feed = await within(view).findByTestId('center-view-activity-host');
    const toggle = within(view).getByTestId('embedded-session-view-fullscreen');
    const box = within(view).getByTestId('embedded-session-view-box');
    const content = within(view).getByTestId('embedded-session-view-content');
    // The content has its own height and the box follows it (the size helper
    // animates the box), never the other way round.
    expect(box.style.height).toBe('');
    expect(content.style.height).toBe('320px');
    fireEvent.click(toggle);
    expect(view.getAttribute('data-size')).toBe('fullscreen');
    // A dialog that holds the focus: it opens on its own control, and Tab
    // and Shift+Tab stay inside it.
    expect(box.getAttribute('role')).toBe('dialog');
    expect(box.getAttribute('aria-modal')).toBe('true');
    expect(content.style.height).toBe(`${window.innerHeight}px`);
    await waitFor(() => expect(document.activeElement).toBe(toggle));
    for (let step = 0; step < 12; step++) {
      fireEvent.keyDown(document.activeElement!, { key: 'Tab' });
      expect(box.contains(document.activeElement)).toBe(true);
    }
    fireEvent.keyDown(document.activeElement!, { key: 'Tab', shiftKey: true });
    expect(box.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(within(view).getByTestId('embedded-session-view-region'), {
      key: 'Escape',
    });
    expect(view.getAttribute('data-size')).toBe('fixed');
    expect(box.hasAttribute('role')).toBe(false);
    await waitFor(() => expect(document.activeElement).toBe(toggle));
    expect(within(view).getByTestId('center-view-activity-host')).toBe(feed);
  });

  it('below 600 px the view starts collapsed to a "Show <session>" row', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 });
    renderPage(reframedFixture(), { openFeedbackId: REFRAMED });
    const show = await screen.findByTestId('embedded-session-view-show');
    expect(show.textContent).toMatch(/^Show /);
    // Collapsed: the column shows the asking agent's transcript.
    expect(managerShown()).toBe(false);
    fireEvent.click(show);
    await waitFor(() => expect(managerShown()).toBe(true));
  });

  it("an async request's view shows the history from the request's creation", async () => {
    const fixture = reframedFixture();
    renderPage(fixture, { openFeedbackId: REFRAMED }, inboxFor(fixture, 'async_feedback'));
    const from = await screen.findByTestId('embedded-history-from');
    expect(from.textContent).toContain('history from');
    // The viewer in the form starts at the request's creation.
    const slot = screen.getByTestId('embedded-session-viewer-slot');
    await waitFor(() =>
      expect(slot.querySelector('[data-testid="center-view-activity-host"]')).not.toBeNull(),
    );
  });
});

describe('a reframed question with no live Manager', () => {
  it('the pill shows only the asker, and its viewer stays in the column', async () => {
    const base = agentsTaskDetailsFixture(1);
    renderPage(
      { ...base, feedback: reframedQuestionExamples(base.session.id) },
      {
        openFeedbackId: REFRAMED,
      },
    );
    const row = await screen.findByTestId('active-agents-row');
    await waitFor(() =>
      expect(row.querySelectorAll('button[data-testid^="agent-avatar-"]')).toHaveLength(1),
    );
    expect(row.querySelector(`[data-testid="agent-avatar-${base.session.id}"]`)).not.toBeNull();
    expect(screen.queryByTestId('manager-asker-pair')).toBeNull();
    expect(row.querySelector('[data-testid="manager-chevron-group"]')).toBeNull();
    // The embedded view is open, but the viewer stays in the column.
    const view = await screen.findByTestId('embedded-session-view');
    expect(within(view).getByTestId('embedded-viewer-elsewhere')).toBeTruthy();
    expect(
      screen
        .getByTestId('session-viewer-home')
        .querySelector('[data-testid="center-view-activity-host"]'),
    ).not.toBeNull();
    expect(managerShown()).toBe(false);
  });
});

describe("a reframed question on another session's page", () => {
  it('offers "Open <session>" for an asker this page does not read, never another session\'s views', async () => {
    const base = agentsTaskDetailsFixture(3);
    // The Manager's own page: the focused session is the fork; the asker is
    // the reviewer, whose feed, terminal and LLM traffic this page does not read.
    const feedback = reframedQuestionExamples('rev-sec', base.session.id);
    renderPage({ ...base, feedback }, { openFeedbackId: REFRAMED }, []);
    const view = await screen.findByTestId('embedded-session-view');
    const open = await within(view).findByTestId('open-session-page');
    expect(open.textContent).toMatch(/^Open /);
    expect(within(view).queryByTestId('center-view-activity-host')).toBeNull();
    expect(within(view).queryByTestId('terminal-panel')).toBeNull();
  });
});

describe('what the Manager did, on the item', () => {
  it('"Manager composing" with a Stop on the original row', async () => {
    const base = agentsTaskDetailsFixture(2);
    const [original] = reframedQuestionExamples(base.session.id);
    renderPage(
      { ...base, feedback: [original!] },
      { managerComposing: { [ORIGINAL]: STAND_IN_MANAGER_SESSION } },
      [],
    );
    const row = await screen.findByTestId(`feedback-request-row-${ORIGINAL}`);
    const composing = within(row).getByTestId('manager-composing');
    expect(composing.textContent).toContain('Manager composing');
    fireEvent.click(within(row).getByTestId('manager-composing-stop'));
    await waitFor(() => expect(within(row).queryByTestId('manager-composing')).toBeNull());
  });

  it('a passed-on item: its note as one plain line and Send draft', async () => {
    const base = agentsTaskDetailsFixture(2);
    const question = passedOnQuestionExample(base.session.id);
    const item: InboxItem = {
      id: question.id,
      kind: 'blocked_question',
      session: { id: base.session.id, agent: 'codex', status: 'running' },
      priority: 'normal',
      effectivePriority: 'normal',
      position: 1,
      explanation: 'Normal priority',
      enteredAt: question.createdAt,
      requestId: question.id,
      managerDisposition: {
        kind: 'passed_on',
        at: '2026-01-26T10:30:00Z',
        forkSessionId: STAND_IN_MANAGER_SESSION,
        reason: 'About this session’s own machine; the specs name no port.',
        specRefs: [],
        sources: [],
      },
    };
    renderPage(
      { ...base, feedback: [question] },
      { openFeedbackId: question.id, managerProposals: { [question.id]: '3001' } },
      [item],
    );
    const row = await screen.findByTestId(`feedback-request-row-${question.id}`);
    expect(within(row).getByTestId('manager-disposition-chip').textContent).toBe(
      'MGPassed on by the Manager',
    );
    const note = await within(row).findByTestId('manager-note');
    expect(note.textContent).toContain('the specs name no port');
    expect(note.className).not.toMatch(/border/);
    expect(within(row).getByTestId('manager-send-draft').textContent).toBe('Send draft');
  });
});
