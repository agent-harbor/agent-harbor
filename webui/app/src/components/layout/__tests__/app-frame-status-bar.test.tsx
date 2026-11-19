/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The bottom of a page is ONE row (the operator, 2026-11-19: "the status bar
 * should be a single row") of three groups, as before the merge: the New
 * conversation hint at the left, the shortcuts in the middle, the page's
 * status bar (its chips and the inbox) at the right. As the window narrows
 * the page's chips go first, then the shortcuts, then the hint; the inbox stays.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it } from 'vitest';
import { createSignal } from 'solid-js';

import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { StorybookProviders } from '../../../stories/MockProviders';
import { FakeInboxProvider, storyInboxItems } from '../../../stories/fixtures/inbox';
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
  it("draws the page bar as the footer's right group: hint, shortcuts, then chips and inbox", async () => {
    renderFrame();
    const footer = await screen.findByTestId('app-footer');
    const bar = await screen.findByTestId('the-status-bar');
    expect(footer.contains(bar)).toBe(true);
    expect(screen.getByTestId('page').contains(bar)).toBe(false);
    expect(footer.hasAttribute('data-page-bar')).toBe(true);
    expect(footer.className).toContain('h-8');
    // Three groups: the middle one centred between two equal sides.
    expect(footer.className).toContain('grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)]');
    const left = screen.getByTestId('app-footer-left');
    const middle = screen.getByTestId('app-footer-middle');
    const right = screen.getByTestId('app-footer-right');
    expect([...footer.children]).toEqual([left, middle, right]);
    expect(left.textContent).toContain('New conversation');
    // The session's chips are the left group's, after the hint.
    expect(left.contains(screen.getByTestId('chip-start'))).toBe(true);
    expect(middle.textContent).toContain('Navigate');
    expect(right.contains(bar)).toBe(true);
    const trailing = screen.getByTestId('page-status-bar-trailing');
    expect(trailing.contains(screen.getByTestId('inbox'))).toBe(true);
  });

  it('hides the chips first, then the shortcuts, then the hint, and never the inbox', async () => {
    renderFrame();
    await screen.findByTestId('app-footer');
    expect(screen.getByTestId('page-status-bar-start').className).toContain('hidden 2xl:flex');
    expect(screen.getByTestId('chip-end').parentElement!.className).toContain('hidden xl:flex');
    expect(screen.getByTestId('app-footer-middle').className).toContain('lg:flex');
    expect(screen.getByTestId('app-footer-left').querySelector('button')!.className).toContain(
      'hidden md:block',
    );
    expect(screen.getByTestId('page-status-bar-trailing').className).not.toContain('hidden');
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
  it('reads "Your input needed: [bell N] Alt+[ [Prev] [Next] Alt+]" (the operator, 2026-11-19)', async () => {
    renderFrame();
    const group = await screen.findByTestId('inbox-navigation');
    const parts = [...group.querySelectorAll('[data-testid]')]
      .map(el => el.getAttribute('data-testid'))
      .filter(id =>
        [
          'inbox-label',
          'input-required-trigger',
          'inbox-prev-key',
          'inbox-prev',
          'inbox-next',
          'inbox-next-key',
        ].includes(id!),
      );
    expect(parts).toEqual([
      'inbox-label',
      'input-required-trigger',
      'inbox-prev-key',
      'inbox-prev',
      'inbox-next',
      'inbox-next-key',
    ]);
    expect(screen.getByTestId('inbox-label').textContent).toBe('Your input needed:');
    expect(screen.getByTestId('input-required-count').textContent).toBe('2');
    const prev = screen.getByTestId('inbox-prev');
    const next = screen.getByTestId('inbox-next');
    expect(prev.textContent!.trim()).toBe('Prev');
    expect(next.textContent!.trim()).toBe('Next');
    // Visible buttons.
    expect(prev.className.split(/\s+/)).toContain('border');
    expect(next.className.split(/\s+/)).toContain('border');
    expect(screen.getByTestId('inbox-prev-key').textContent).toBe('Alt+[');
    expect(screen.getByTestId('inbox-next-key').textContent).toBe('Alt+]');
    expect(screen.getByTestId('inbox-prev-key').className).toContain('font-bold');
    expect(prev.getAttribute('aria-keyshortcuts')).toBe('Alt+[');
    expect(next.getAttribute('aria-keyshortcuts')).toBe('Alt+]');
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
    const prev = (await screen.findByTestId('inbox-prev')) as HTMLButtonElement;
    const next = screen.getByTestId('inbox-next') as HTMLButtonElement;
    const field = document.createElement('textarea');
    document.body.append(field);
    try {
      field.focus();
      // Onto the first item, then the second: Prev opens, Next closes.
      fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
      const press = fireEvent.keyDown(field, { key: '‘', code: 'BracketRight', altKey: true });
      expect(press).toBe(false);
      expect(prev.disabled).toBe(false);
      expect(next.disabled).toBe(true);
      fireEvent.keyDown(field, { key: '“', code: 'BracketLeft', altKey: true });
      expect(prev.disabled).toBe(true);
      // A bare ] types: nothing steps and nothing is prevented.
      expect(fireEvent.keyDown(field, { key: ']', code: 'BracketRight' })).toBe(true);
      expect(prev.disabled).toBe(true);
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

  it('none: "No input needed", the bell without a number, Prev and Next disabled', async () => {
    renderInbox(0);
    expect((await screen.findByTestId('inbox-label')).textContent).toBe('No input needed');
    expect(screen.queryByTestId('input-required-count')).toBeNull();
    expect((screen.getByTestId('inbox-prev') as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId('inbox-next') as HTMLButtonElement).disabled).toBe(true);
  });

  it('one: "Your input needed:" and 1; Next walks to it', async () => {
    renderInbox(1);
    expect((await screen.findByTestId('inbox-label')).textContent).toBe('Your input needed:');
    expect(screen.getByTestId('input-required-count').textContent).toBe('1');
    expect((screen.getByTestId('inbox-next') as HTMLButtonElement).disabled).toBe(false);
  });

  it('twelve: the number is 12', async () => {
    renderInbox(12);
    expect((await screen.findByTestId('input-required-count')).textContent).toBe('12');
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
