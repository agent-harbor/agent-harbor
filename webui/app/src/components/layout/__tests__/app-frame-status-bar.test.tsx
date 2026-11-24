/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The bottom of a page is ONE row (the operator, 2026-11-19: "the status bar
 * should be a single row"). At the left the global group: the inbox's bell and
 * Next in inbox, New conversation and All shortcuts (the operator, 2026-11-19:
 * "important global shortcuts go to the left, changing contextual shortcuts go
 * to the right"); right-aligned the page's chips and the hints of the focused
 * element. Every shortcut shown is a button that runs its registry entry.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createSignal } from 'solid-js';

import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { StorybookProviders } from '../../../stories/MockProviders';
import { DraftContext, useDrafts } from '../../../contexts/DraftContext';
import { FocusContext, useFocus } from '../../../contexts/FocusContext';
import type { FocusState } from '@agent-harbor/webui-shared/state/types/index';
import { FakeInboxProvider, storyInboxItems } from '../../../stand-ins/inbox';
import { StatusBarInbox } from '../../common/InboxNavigation';
import { inboxStepForKey } from '../../../contexts/InboxContext';
import { AppFrame } from '../AppFrame';

afterEach(cleanup);

function renderFrame(active: () => boolean = () => true) {
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route
          path="/"
          component={() => (
            <AppFrame>
              <div data-testid="page">
                <PageStatusBar
                  testId="the-status-bar"
                  active={active()}
                  start={<span data-testid="chip-start">handle</span>}
                  end={<span data-testid="chip-end">$0.42</span>}
                  trailing={
                    <FakeInboxProvider>
                      <span data-testid="inbox">
                        <StatusBarInbox />
                      </span>
                    </FakeInboxProvider>
                  }
                />
              </div>
            </AppFrame>
          )}
        />
      </MemoryRouter>
    </StorybookProviders>
  ));
}

describe('the app frame and a page status bar', () => {
  it('draws the inbox itself at its left edge on a page with no bar (no top-bar Prev/Next)', async () => {
    const history = createMemoryHistory();
    history.set({ value: '/settings' });
    render(() => (
      <StorybookProviders>
        <FakeInboxProvider>
          <MemoryRouter history={history}>
            <Route
              path="/settings"
              component={() => (
                <AppFrame>
                  <div data-testid="page">Settings</div>
                </AppFrame>
              )}
            />
          </MemoryRouter>
        </FakeInboxProvider>
      </StorybookProviders>
    ));
    const own = await screen.findByTestId('app-footer-own-inbox');
    expect(screen.getByTestId('app-footer-left').firstElementChild).toBe(own);
    expect(own.contains(screen.getByTestId('input-required-trigger'))).toBe(true);
    expect(screen.queryByTestId('inbox-prev')).toBeNull();
  });

  it('puts the bell and the global shortcuts at the left, the hints right-aligned', async () => {
    renderFrame();
    const footer = await screen.findByTestId('app-footer');
    const bar = await screen.findByTestId('the-status-bar');
    expect(footer.contains(bar)).toBe(true);
    expect(screen.getByTestId('page').contains(bar)).toBe(false);
    expect(footer.hasAttribute('data-page-bar')).toBe(true);
    expect(footer.className).toContain('h-8');
    // One row that never wraps.
    expect(footer.className.split(/\s+/)).toEqual(
      expect.arrayContaining(['flex', 'flex-nowrap', 'whitespace-nowrap', 'overflow-hidden']),
    );
    const left = screen.getByTestId('app-footer-left');
    const right = screen.getByTestId('app-footer-right');
    expect([...footer.children].slice(0, 2)).toEqual([left, right]);
    // Left, in order: the bell, Next in inbox, New conversation, All shortcuts.
    const order = [
      'input-required-trigger',
      'inbox-next',
      'shortcut-new-conversation',
      'shortcut-all-shortcuts',
    ].map(id => screen.getByTestId(id));
    for (const el of order) expect(left.contains(el)).toBe(true);
    for (let i = 1; i < order.length; i += 1) {
      expect(
        order[i - 1]!.compareDocumentPosition(order[i]!) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
    expect(screen.getByTestId('inbox-next').textContent).toBe('Alt+]Next in inbox');
    expect(screen.getByTestId('shortcut-new-conversation').textContent).toBe(
      'Ctrl+NNew conversation',
    );
    expect(screen.getByTestId('shortcut-all-shortcuts').textContent).toBe('Ctrl+?All shortcuts');
    // The session's chips follow the global group.
    expect(left.contains(screen.getByTestId('chip-start'))).toBe(true);
    // Right-aligned: the page's other chips, then the hints of the focused element.
    const context = screen.getByTestId('app-footer-context');
    expect(right.contains(context)).toBe(true);
    expect(right.className).toContain('justify-end');
    expect(context.textContent).toContain('Navigate');
    expect(context.textContent).not.toContain('All shortcuts');
    expect(right.contains(screen.getByTestId('chip-end'))).toBe(true);
    // No "Your input needed:" text and no Prev.
    expect(footer.textContent).not.toContain('input needed');
    expect(screen.queryByTestId('inbox-prev')).toBeNull();
  });

  it('drops the hints first, then New conversation, then All shortcuts; the bell and Next stay', async () => {
    renderFrame();
    await screen.findByTestId('app-footer');
    expect(screen.getByTestId('page-status-bar-start').className).toContain('hidden 2xl:flex');
    expect(screen.getByTestId('chip-end').parentElement!.className).toContain('hidden xl:flex');
    expect(screen.getByTestId('app-footer-context').className).toContain('hidden');
    expect(screen.getByTestId('app-footer-context').className).toContain('lg:flex');
    expect(screen.getByTestId('shortcut-new-conversation').className).toContain(
      'hidden md:inline-flex',
    );
    expect(screen.getByTestId('shortcut-all-shortcuts').className).toContain(
      'hidden sm:inline-flex',
    );
    expect(screen.getByTestId('page-status-bar-trailing').className).not.toContain('hidden');
    expect(screen.getByTestId('inbox-next').className).not.toContain('hidden');
  });

  it('takes only the bar of the page on screen (a warm page draws none)', async () => {
    const [active, setActive] = createSignal(false);
    renderFrame(active);
    await screen.findByTestId('app-footer');
    expect(screen.queryByTestId('the-status-bar')).toBeNull();
    setActive(true);
    expect(await screen.findByTestId('the-status-bar')).toBeTruthy();
  });
});

describe("the status bar's inbox", () => {
  it('reads "[bell N] Alt+] Next in inbox" (the operator, 2026-11-19)', async () => {
    renderFrame();
    const group = await screen.findByTestId('inbox-navigation');
    const parts = [...group.querySelectorAll('[data-testid]')]
      .map(el => el.getAttribute('data-testid'))
      .filter(id => ['input-required-trigger', 'inbox-next'].includes(id!));
    expect(parts).toEqual(['input-required-trigger', 'inbox-next']);
    expect(screen.getByTestId('input-required-count').textContent).toBe('2');
    const next = screen.getByTestId('inbox-next');
    expect(next.tagName).toBe('BUTTON');
    expect(next.getAttribute('aria-keyshortcuts')).toBe('Alt+]');
    expect(next.getAttribute('aria-label')).toBe('Next in inbox (Alt+])');
    // The key before the label, a key cap (the shared `.kbd`, as the search
    // box's), as every hint of the bar.
    expect(next.firstElementChild!.textContent).toBe('Alt+]');
    expect(next.firstElementChild!.tagName).toBe('KBD');
    expect(next.firstElementChild!.classList.contains('kbd')).toBe(true);
    // Never brighter than its label (the operator, 2026-11-21): the key cap's
    // colour is the secondary text, the label's too.
    expect(next.lastElementChild!.className).toContain('text-secondary');
  });

  it("the bell's number sits inside its button, never over a neighbour", async () => {
    renderFrame();
    const count = await screen.findByTestId('input-required-count');
    expect(screen.getByTestId('input-required-trigger').contains(count)).toBe(true);
    expect(count.className.split(/\s+/)).not.toContain('absolute');
  });

  it("the shortcut groups and the inbox group use the bar's base size, 12 px", async () => {
    renderFrame();
    const footer = await screen.findByTestId('app-footer');
    expect(footer.className.split(/\s+/)).toContain('text-xs');
    expect(footer.className).not.toContain('text-[9px]');
    expect(screen.getByTestId('inbox-navigation').className.split(/\s+/)).toContain('text-xs');
  });

  it("walks the stories' stand-in inbox with Alt+] and Alt+[ from a text field", async () => {
    const history = createMemoryHistory();
    history.set({ value: '/' });
    render(() => (
      <StorybookProviders>
        <MemoryRouter history={history}>
          <Route
            path="/"
            component={() => (
              <FakeInboxProvider>
                <StatusBarInbox />
              </FakeInboxProvider>
            )}
          />
        </MemoryRouter>
      </StorybookProviders>
    ));
    const next = (await screen.findByTestId('inbox-next')) as HTMLButtonElement;
    const field = document.createElement('textarea');
    document.body.append(field);
    try {
      field.focus();
      // Onto the first item, then the second (the last): Next is spent.
      fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
      const press = fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
      expect(press).toBe(false);
      expect(next.disabled).toBe(true);
      // Alt+[ steps back (no button, but the key stays): Next leads on again.
      fireEvent.keyDown(field, { key: '“', code: 'BracketLeft', altKey: true });
      expect(next.disabled).toBe(false);
      // A bare ] types: nothing steps and nothing is prevented.
      expect(fireEvent.keyDown(field, { key: ']', code: 'BracketRight' })).toBe(true);
      expect(next.disabled).toBe(false);
    } finally {
      field.remove();
    }
  });
});

describe("the status bar's inbox by how many items wait", () => {
  const renderInbox = (count: number) => {
    const history = createMemoryHistory();
    history.set({ value: '/' });
    render(() => (
      <StorybookProviders>
        <MemoryRouter history={history}>
          <Route
            path="/"
            component={() => (
              <FakeInboxProvider items={storyInboxItems(count)}>
                <StatusBarInbox />
              </FakeInboxProvider>
            )}
          />
        </MemoryRouter>
      </StorybookProviders>
    ));
  };

  it('none: the bell without a number, Next in inbox disabled', async () => {
    renderInbox(0);
    await screen.findByTestId('inbox-navigation');
    expect(screen.queryByTestId('inbox-label')).toBeNull();
    expect(screen.queryByTestId('input-required-count')).toBeNull();
    expect((screen.getByTestId('inbox-next') as HTMLButtonElement).disabled).toBe(true);
  });

  it('one: the bell with 1; Next in inbox walks to it', async () => {
    renderInbox(1);
    expect((await screen.findByTestId('input-required-count')).textContent).toBe('1');
    const next = screen.getByTestId('inbox-next') as HTMLButtonElement;
    expect(next.disabled).toBe(false);
    fireEvent.click(next);
    expect(next.disabled).toBe(true);
  });

  it('twelve: the number is 12', async () => {
    renderInbox(12);
    expect((await screen.findByTestId('input-required-count')).textContent).toBe('12');
  });
});

describe('every shortcut the status bar shows is a button that runs its registry entry', () => {
  const renderWithFocus = (focusedElement: FocusState['focusedElement']) => {
    const createDraft = vi.fn(async () => null);
    const history = createMemoryHistory();
    history.set({ value: '/tasks/t-1' });
    const Inner = () => {
      const drafts = useDrafts();
      const focus = useFocus();
      return (
        <DraftContext.Provider value={{ ...drafts, createDraft }}>
          <FocusContext.Provider
            value={{
              ...focus,
              focusState: () => ({ focusedElement, focusedDraftAgentCount: 1 }) as FocusState,
            }}
          >
            <FakeInboxProvider>
              <AppFrame>
                <PageStatusBar trailing={<StatusBarInbox />} />
              </AppFrame>
            </FakeInboxProvider>
          </FocusContext.Provider>
        </DraftContext.Provider>
      );
    };
    render(() => (
      <StorybookProviders>
        <MemoryRouter history={history}>
          <Route path="/tasks/:id" component={Inner} />
        </MemoryRouter>
      </StorybookProviders>
    ));
    return { createDraft };
  };

  const shownHints = (footer: HTMLElement) =>
    [...footer.querySelectorAll<HTMLElement>('[data-shortcut]')].filter(
      el => !el.closest('[data-testid="shortcut-help"]'),
    );

  it('each rendered hint is a <button> named by its action and its keys', async () => {
    for (const context of ['none', 'session-card', 'draft-textarea'] as const) {
      renderWithFocus(context);
      const footer = await screen.findByTestId('app-footer');
      const hints = shownHints(footer);
      expect(hints.length).toBeGreaterThanOrEqual(4);
      for (const hint of hints) {
        expect(hint.tagName).toBe('BUTTON');
        expect(hint.getAttribute('aria-label')).toMatch(/^.+ \(.+\)$/);
        expect(hint.getAttribute('aria-keyshortcuts')).toBeTruthy();
      }
      // Nothing in the bar reads as a shortcut without being a button.
      expect(footer.querySelectorAll('span[aria-label^="Keyboard shortcut"]').length).toBe(0);
      cleanup();
    }
  });

  it('New conversation and All shortcuts run what their keys run', async () => {
    const { createDraft } = renderWithFocus('none');
    fireEvent.click(await screen.findByTestId('shortcut-new-conversation'));
    expect(createDraft).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(window, { key: 'n', ctrlKey: true });
    expect(createDraft).toHaveBeenCalledTimes(2);

    expect(screen.queryByTestId('shortcut-help')).toBeNull();
    fireEvent.click(screen.getByTestId('shortcut-all-shortcuts'));
    const help = screen.getByTestId('shortcut-help');
    // The full list includes what the bar no longer shows: Alt+[ steps back.
    expect(help.textContent).toContain('Previous in inbox');
    expect(help.textContent).toContain('Alt+[');
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByTestId('shortcut-help')).toBeNull();
    fireEvent.keyDown(window, { key: '?', ctrlKey: true, shiftKey: true });
    expect(screen.getByTestId('shortcut-help')).toBeTruthy();
  });

  it('a contextual hint presses its key on the focused element, and is disabled without one', async () => {
    renderWithFocus('none');
    const navigate = (await screen.findByTestId('shortcut-navigate')) as HTMLButtonElement;
    expect(navigate.disabled).toBe(true);
    const list = document.createElement('div');
    list.tabIndex = 0;
    document.body.append(list);
    const keys: string[] = [];
    list.addEventListener('keydown', event => keys.push(event.key));
    try {
      list.focus();
      expect(navigate.disabled).toBe(false);
      fireEvent.click(navigate);
      fireEvent.click(screen.getByTestId('shortcut-enter'));
      expect(keys).toEqual(['ArrowDown', 'Enter']);
      expect(document.activeElement).toBe(list);
    } finally {
      list.remove();
    }
  });

  it('Shift+Enter inserts a line break in the focused field and keeps its focus', async () => {
    renderWithFocus('draft-textarea');
    const newline = (await screen.findByTestId('shortcut-newline')) as HTMLButtonElement;
    const field = document.createElement('textarea');
    document.body.append(field);
    try {
      field.value = 'ab';
      field.focus();
      field.setSelectionRange(1, 1);
      const inputs: string[] = [];
      field.addEventListener('input', () => inputs.push(field.value));
      // The mouse-down does not take the focus from the field.
      expect(fireEvent.mouseDown(newline)).toBe(false);
      fireEvent.click(newline);
      expect(field.value).toBe('a\nb');
      expect(inputs).toEqual(['a\nb']);
      expect(document.activeElement).toBe(field);
    } finally {
      field.remove();
    }
  });
});

describe('the inbox keys', () => {
  it('are Alt+[ and Alt+] by the physical key, whatever character they type', () => {
    const key = (code: string, mods: Partial<KeyboardEvent> = {}) =>
      inboxStepForKey({ altKey: true, ctrlKey: false, metaKey: false, code, ...mods });
    expect(key('BracketRight')).toBe('next');
    expect(key('BracketLeft')).toBe('prev');
    expect(key('BracketLeft', { altKey: false })).toBeNull();
    expect(key('BracketLeft', { ctrlKey: true })).toBeNull();
    expect(key('BracketLeft', { metaKey: true })).toBeNull();
    expect(key('KeyA')).toBeNull();
  });
});
