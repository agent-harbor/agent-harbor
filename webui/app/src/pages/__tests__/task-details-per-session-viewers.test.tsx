/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One terminal and one LLM-traffic model per session on the task page
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26 and TDP-AREQ11; plan MQ6b):
 * while a Manager's reframed question shows the asking session's viewer in
 * its form, the centre column's TUI and LLM views of the Manager show the
 * Manager's own terminal and traffic, with one xterm and one socket per
 * session, none remounted by switching, and the Manager's taken down when its
 * session leaves the page.
 *
 * The page is the production View and ViewModel over the stand-in services
 * (`stand-ins/task-details.ts`), as in `task-details-reframed-question.test.tsx`.
 * The terminal is xterm.js itself; jsdom lacks `matchMedia`, which xterm.js
 * reads for the device pixel ratio, so it is filled in below, as in
 * task-details-reframed-terminal-keys.test.tsx. Each xterm is counted by its
 * `.xterm` element. One stand-in is wrapped (a mock, justified):
 * - The stand-in's terminal socket and LLM traffic are wrapped, not replaced:
 *   the wrapper records which session each socket and read is for, and what
 *   the page sent on each socket (the
 *   stand-in serves one recording to every session), and serves each
 *   session a different part of the recorded traffic so the test can tell
 *   whose traffic a view shows.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense, createSignal } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import {
  STAND_IN_MANAGER_SESSION,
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

afterEach(async () => {
  cleanup();
  // These tests mount the real xterm.js. `disposeTerminal` disposes a terminal
  // only after xterm has parsed what was written to it and the next animation
  // frame has run (lib/terminal-dispose.ts), so an unmounted terminal is still
  // live for a few ticks. Let that finish while jsdom's window exists:
  // otherwise xterm's write timer fires after the environment is torn down
  // and throws "requestAnimationFrame is not a function" as an unhandled error.
  for (let tick = 0; tick < 3; tick++) {
    await new Promise(resolve => setTimeout(resolve, 0));
    if (typeof requestAnimationFrame === 'function') {
      await new Promise(resolve => requestAnimationFrame(() => resolve(undefined)));
    }
  }
});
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
  // A window wide enough that the embedded view starts open (600 px and up).
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1280 });
});

const REFRAMED = 'fb-reframed-token-store';
const MANAGER = STAND_IN_MANAGER_SESSION;

function reframedFixture(): TaskDetailsFixture {
  const base = agentsTaskDetailsFixture(2);
  return { ...base, centerView: 'terminal', feedback: reframedQuestionExamples(base.session.id) };
}

function inboxFor(fixture: TaskDetailsFixture): InboxItem[] {
  return [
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
}

/** The sockets the page opened, by session, and whether each was closed. */
interface OpenedSocket {
  sessionId: string;
  closed: boolean;
  /** What the page sent on it, parsed. */
  sent: Record<string, unknown>[];
}

function renderPage(
  fixture: TaskDetailsFixture,
  options: TaskDetailsPageOptions,
  items: InboxItem[],
) {
  const services = createMockTaskDetailsServices(fixture);
  const sockets: OpenedSocket[] = [];
  const terminal = services.terminal!;
  const createSocket = terminal.createSocket!;
  services.terminal = {
    ...terminal,
    createSocket: url => {
      const opened = {
        sessionId: /\/sessions\/([^/]+)\/terminal/.exec(url)?.[1] ?? url,
        closed: false,
        sent: [] as Record<string, unknown>[],
      };
      sockets.push(opened);
      const socket = createSocket(url);
      return {
        ...socket,
        send: data => {
          opened.sent.push(JSON.parse(String(data)) as Record<string, unknown>);
          socket.send(data);
        },
        close: () => {
          opened.closed = true;
          socket.close();
        },
      };
    },
  };
  // Each session its own part of the recorded traffic: the Manager the first
  // exchange, the asker the rest.
  const traffic = services.llmTraffic!;
  const reads: string[] = [];
  services.llmTraffic = {
    ...traffic,
    getLlmTraffic: async (sessionId, filter) => {
      reads.push(sessionId);
      const all = await traffic.getLlmTraffic(sessionId, filter);
      return {
        ...all,
        exchanges: sessionId === MANAGER ? all.exchanges.slice(0, 1) : all.exchanges.slice(1),
      };
    },
  };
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
                <TaskDetailsPageView vm={createTaskDetailsPageVM(services, options)} />
              </Suspense>
            )}
          />
        </MemoryRouter>
      </FakeInboxProvider>
    </StorybookProviders>
  ));
  const socketsOf = (sessionId: string) => sockets.filter(socket => socket.sessionId === sessionId);
  return { sockets, socketsOf, reads };
}

/** Whether the column shows the Manager's transcript (mounted, and not hidden). */
const managerShown = () => {
  const host = screen.queryByTestId('center-view-manager-transcript');
  return !!host && !host.hasAttribute('inert');
};

/** The xterms on the page (each draws one `.xterm` element). */
const xterms = () => [...document.querySelectorAll('.xterm')];
/** xterm.js loads on first use, slowly on a loaded host. */
const XTERM_WAIT = { timeout: 10_000 };
/** A terminal panel's xterm. */
const xtermOf = (panel: Element) => panel.querySelector('.xterm');

/** The exchange ids a viewer's LLM view lists. */
const exchangeIds = (host: Element) =>
  within(host as HTMLElement)
    .queryAllByTestId('llm-traffic-row')
    .map(row => row.getAttribute('data-exchange-id'));

describe("the column's Manager views beside the asker's viewer in the form (TDP-AREQ26)", () => {
  it("shows the Manager's own terminal and traffic, one xterm and one socket per session", async () => {
    const fixture = reframedFixture();
    const asker = fixture.session.id;
    const { sockets, socketsOf, reads } = renderPage(
      fixture,
      { openFeedbackId: REFRAMED },
      inboxFor(fixture),
    );
    // The form shows the asker; the column the Manager, on the column's view (TUI).
    await waitFor(() => expect(managerShown()).toBe(true));
    const transcript = screen.getByTestId('center-view-manager-transcript');
    const managerTui = within(transcript).getByTestId('manager-view-terminal');
    const managerPanel = await within(managerTui).findByTestId('terminal-panel');
    expect(managerPanel.getAttribute('data-session-id')).toBe(MANAGER);
    expect(managerTui.hasAttribute('inert')).toBe(false);
    // Never the "Open the Manager" stand-in: the Manager is on this page.
    expect(screen.queryByText('Open the Manager')).toBeNull();
    expect(transcript.querySelector('[data-testid="open-session-page"]')).toBeNull();

    // The asker's viewer in the form, on its TUI: the asker's own terminal.
    fireEvent.click(await screen.findByTestId('embedded-session-view-tab-terminal'));
    const slot = screen.getByTestId('embedded-session-viewer-slot');
    const askerPanel = await within(slot).findByTestId('terminal-panel');
    expect(askerPanel.getAttribute('data-session-id')).toBe(asker);
    expect(askerPanel).not.toBe(managerPanel);
    await waitFor(() => expect(xterms()).toHaveLength(2), XTERM_WAIT);
    const managerXterm = xtermOf(managerPanel)!;
    const askerXterm = xtermOf(askerPanel)!;
    expect(managerXterm).not.toBeNull();
    expect(askerXterm).not.toBeNull();
    // The form keeps the focus: the Manager's terminal does not take it.
    expect(managerXterm.classList.contains('focus')).toBe(false);
    await waitFor(() => expect(socketsOf(MANAGER)).toHaveLength(1), XTERM_WAIT);
    expect(socketsOf(asker)).toHaveLength(1);

    // The column's LLM view: the Manager's traffic; the form's: the asker's.
    fireEvent.click(await screen.findByTestId('center-view-tab-raw-llm'));
    const managerLlm = await within(transcript).findByTestId('manager-view-raw-llm');
    await waitFor(() => expect(exchangeIds(managerLlm)).toHaveLength(1));
    fireEvent.click(screen.getByTestId('embedded-session-view-tab-raw-llm'));
    const askerLlm = await waitFor(() => {
      const host = slot.querySelector('[data-session-view="raw-llm"]');
      expect(host).not.toBeNull();
      return host!;
    });
    await waitFor(() => expect(exchangeIds(askerLlm).length).toBeGreaterThan(0));
    const managerIds = exchangeIds(managerLlm);
    for (const id of exchangeIds(askerLlm)) expect(managerIds).not.toContain(id);
    expect(new Set(reads)).toEqual(new Set([MANAGER, asker]));

    // Round trips through the views and the pair: the same panels, no new
    // xterm and no new socket (TDP-AREQ11).
    const pairAsker = () => screen.getByTestId('manager-asker-pair-asker');
    const pairManager = () => screen.getByRole('button', { name: "Show the Manager's transcript" });
    for (const view of ['terminal', 'activity', 'raw-llm', 'terminal'] as const) {
      fireEvent.click(screen.getByTestId(`center-view-tab-${view}`));
      fireEvent.click(screen.getByTestId(`embedded-session-view-tab-${view}`));
      await waitFor(() =>
        expect(
          transcript.querySelector(`[data-session-view="${view}"]`)?.hasAttribute('inert'),
        ).toBe(false),
      );
    }
    fireEvent.click(pairAsker());
    await waitFor(() => expect(managerShown()).toBe(false));
    // The asker's viewer is back in the column, its terminal with it.
    expect(screen.getByTestId('session-viewer-home').contains(askerPanel)).toBe(true);
    fireEvent.click(pairManager());
    await waitFor(() => expect(managerShown()).toBe(true));
    expect(within(transcript).getByTestId('terminal-panel')).toBe(managerPanel);
    expect(document.querySelectorAll('[data-testid="terminal-panel"]')).toHaveLength(2);
    expect(new Set(xterms())).toEqual(new Set([managerXterm, askerXterm]));
    expect(xtermOf(managerPanel)).toBe(managerXterm);
    expect(xtermOf(askerPanel)).toBe(askerXterm);
    expect(sockets).toHaveLength(2);
    expect(sockets.every(socket => !socket.closed)).toBe(true);
  });

  it('opens nothing for a session view never shown', async () => {
    const fixture = { ...reframedFixture(), centerView: 'activity' as const };
    const { sockets, reads } = renderPage(fixture, { openFeedbackId: REFRAMED }, inboxFor(fixture));
    await waitFor(() => expect(managerShown()).toBe(true));
    const transcript = screen.getByTestId('center-view-manager-transcript');
    // The GUI only: no terminal, no socket, no traffic read for either session.
    expect(transcript.querySelector('[data-session-view="terminal"]')).toBeNull();
    expect(transcript.querySelector('[data-session-view="raw-llm"]')).toBeNull();
    expect(xterms()).toHaveLength(0);
    expect(sockets).toHaveLength(0);
    expect(reads).toHaveLength(0);
  });

  it("takes the Manager's terminal down when its session leaves the page", async () => {
    const fixture = reframedFixture();
    const asker = fixture.session.id;
    // No inbox item: closing the form is the end of the reframed question here.
    const { socketsOf } = renderPage(fixture, { openFeedbackId: REFRAMED }, []);
    await waitFor(() => expect(managerShown()).toBe(true));
    const transcript = screen.getByTestId('center-view-manager-transcript');
    await within(transcript).findByTestId('terminal-panel');
    await waitFor(() => expect(socketsOf(MANAGER)).toHaveLength(1), XTERM_WAIT);
    await waitFor(() => expect(xterms()).toHaveLength(2), XTERM_WAIT);
    const askerXterm = xtermOf(
      document.querySelector(`[data-testid="terminal-panel"][data-session-id="${asker}"]`)!,
    )!;
    fireEvent.click(screen.getByTestId(`feedback-request-${REFRAMED}`));
    await waitFor(() => expect(screen.queryByTestId('center-view-manager-transcript')).toBeNull());
    // Its xterm disposed and its socket closed; the asker's kept.
    expect(socketsOf(MANAGER).every(socket => socket.closed)).toBe(true);
    expect(socketsOf(asker).some(socket => !socket.closed)).toBe(true);
    expect(xterms()).toEqual([askerXterm]);
    expect(document.querySelectorAll('[data-testid="terminal-panel"]')).toHaveLength(1);
  });
});

/** A session's terminal panel, wherever it is on the page. */
const panelOf = (sessionId: string) =>
  document.querySelector(`[data-testid="terminal-panel"][data-session-id="${sessionId}"]`);
/** The column's watch-only box. */
const watchOnlyBox = () => screen.getByTestId('terminal-watch-only-toggle');

describe('watch only is kept per session (TDP-AREQ26)', () => {
  it("starts the Manager's terminal interactive; the column's box is the shown session's", async () => {
    const fixture = reframedFixture();
    const asker = fixture.session.id;
    renderPage(fixture, { openFeedbackId: REFRAMED }, inboxFor(fixture));
    await waitFor(() => expect(managerShown()).toBe(true));
    await waitFor(() => expect(panelOf(MANAGER)).not.toBeNull(), XTERM_WAIT);

    // The Manager's terminal starts interactive, like every other terminal
    // (operator, q5), and the box shows its value.
    expect(panelOf(MANAGER)!.getAttribute('data-readonly')).toBe('false');
    expect(watchOnlyBox().getAttribute('aria-checked')).toBe('false');
    // Ticking it applies to the Manager's terminal, the one shown.
    fireEvent.click(watchOnlyBox());
    await waitFor(() => expect(panelOf(MANAGER)?.getAttribute('data-readonly')).toBe('true'));
    expect(watchOnlyBox().getAttribute('aria-checked')).toBe('true');

    // The column shows the asker: the box shows and changes the asker's value,
    // which the Manager's choice did not touch.
    fireEvent.click(screen.getByTestId('manager-asker-pair-asker'));
    await waitFor(() => expect(managerShown()).toBe(false));
    await waitFor(() => expect(panelOf(asker)).not.toBeNull(), XTERM_WAIT);
    expect(panelOf(asker)!.getAttribute('data-readonly')).toBe('false');
    expect(watchOnlyBox().getAttribute('aria-checked')).toBe('false');
    expect(panelOf(MANAGER)!.getAttribute('data-readonly')).toBe('true');

    // Each value survives switching back and forth.
    fireEvent.click(screen.getByRole('button', { name: "Show the Manager's transcript" }));
    await waitFor(() => expect(managerShown()).toBe(true));
    expect(watchOnlyBox().getAttribute('aria-checked')).toBe('true');
    expect(panelOf(MANAGER)!.getAttribute('data-readonly')).toBe('true');
    expect(panelOf(asker)!.getAttribute('data-readonly')).toBe('false');
    fireEvent.click(screen.getByTestId('manager-asker-pair-asker'));
    await waitFor(() => expect(managerShown()).toBe(false));
    expect(watchOnlyBox().getAttribute('aria-checked')).toBe('false');
  });
});

/**
 * jsdom lays nothing out, so a terminal pane never has a size and its viewer
 * reports nothing (TSIZE). This gives every element a size unless it is
 * hidden (the `hidden` class, as the page hides a kept viewer), the layout
 * the browser computes; it stands in for layout only, not for the panel.
 */
function layOutUnlessHidden(): () => void {
  const keys = ['offsetWidth', 'offsetHeight', 'clientWidth', 'clientHeight'] as const;
  const saved = keys.map(
    key => [key, Object.getOwnPropertyDescriptor(HTMLElement.prototype, key)] as const,
  );
  for (const key of keys) {
    Object.defineProperty(HTMLElement.prototype, key, {
      configurable: true,
      get(this: HTMLElement) {
        if (!this.isConnected || this.closest('.hidden, [hidden]')) return 0;
        return key.startsWith('offsetW') || key.startsWith('clientW') ? 960 : 480;
      },
    });
  }
  return () => {
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(HTMLElement.prototype, key, descriptor);
      // `clientWidth` and `clientHeight` are `Element`'s: drop the override.
      else Reflect.deleteProperty(HTMLElement.prototype, key);
    }
  };
}

describe('a hidden terminal is not an active viewer (TSIZE)', () => {
  let restoreLayout: () => void = () => undefined;
  beforeEach(() => {
    restoreLayout = layOutUnlessHidden();
  });
  afterEach(() => restoreLayout());

  it("stops counting the Manager's kept terminal while it is hidden, and on a hidden page", async () => {
    const fixture = reframedFixture();
    const [pageShown, setPageShown] = createSignal(true);
    const { socketsOf } = renderPage(
      fixture,
      { openFeedbackId: REFRAMED, active: pageShown },
      inboxFor(fixture),
    );
    await waitFor(() => expect(managerShown()).toBe(true));
    // The last viewer report on the Manager's socket.
    const managerViewer = () =>
      socketsOf(MANAGER)
        .flatMap(socket => socket.sent)
        .filter(frame => frame['type'] === 'viewer')
        .at(-1);
    await waitFor(() => expect(managerViewer()?.['active']).toBe(true), XTERM_WAIT);

    // The column shows the asker: the Manager's terminal is kept, hidden, and
    // stops counting.
    fireEvent.click(screen.getByTestId('manager-asker-pair-asker'));
    await waitFor(() => expect(managerShown()).toBe(false));
    await waitFor(() => expect(managerViewer()?.['active']).toBe(false));
    expect(socketsOf(MANAGER)).toHaveLength(1);

    // Shown again, it counts again; on a hidden page it does not.
    fireEvent.click(screen.getByRole('button', { name: "Show the Manager's transcript" }));
    await waitFor(() => expect(managerShown()).toBe(true));
    await waitFor(() => expect(managerViewer()?.['active']).toBe(true));
    setPageShown(false);
    await waitFor(() => expect(managerViewer()?.['active']).toBe(false));
    expect(socketsOf(MANAGER)).toHaveLength(1);
  });
});
