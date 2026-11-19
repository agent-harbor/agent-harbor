/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The bottom of a page is ONE row (the operator, 2026-11-19: "the status bar
 * should be a single row"): the app frame's footer takes the page's status
 * bar beside its keyboard hints, and as the window narrows the hints and the
 * page's chips go before the inbox does.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it } from 'vitest';
import { createSignal } from 'solid-js';

import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { StorybookProviders } from '../../../stories/MockProviders';
import { FakeInboxProvider } from '../../../stories/fixtures/inbox';
import { StatusBarInbox } from '../../common/InboxNavigation';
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
  it('draws the page bar inside the footer, one row, the inbox at the right end', async () => {
    renderFrame();
    const footer = await screen.findByTestId('app-footer');
    const bar = await screen.findByTestId('the-status-bar');
    expect(footer.contains(bar)).toBe(true);
    expect(screen.getByTestId('page').contains(bar)).toBe(false);
    expect(footer.hasAttribute('data-page-bar')).toBe(true);
    expect(footer.className).toContain('flex-nowrap');
    expect(footer.className).toContain('h-8');
    // The hints lead, the inbox ends the row.
    const hints = footer.querySelector('[aria-label="Actions"]')!;
    expect(hints.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const trailing = screen.getByTestId('page-status-bar-trailing');
    expect(trailing.contains(screen.getByTestId('inbox'))).toBe(true);
  });

  it('hides the hints first, then the chips, and never the inbox, as the window narrows', async () => {
    renderFrame();
    const footer = await screen.findByTestId('app-footer');
    expect(footer.querySelector('[aria-label="Actions"]')!.className).toContain('hidden xl:block');
    expect(screen.getByTestId('page-status-bar-start').className).toContain('hidden lg:flex');
    expect(screen.getByTestId('chip-end').parentElement!.className).toContain('hidden md:flex');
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
  it('shows the [ and ] shortcuts of Prev and Next, as the footer shows its hints', async () => {
    renderFrame();
    const prev = await screen.findByTestId('inbox-prev');
    const next = screen.getByTestId('inbox-next');
    expect(prev.textContent!.replace(/\s+/g, ' ').trim()).toBe('[ Prev');
    expect(next.textContent!.replace(/\s+/g, ' ').trim()).toBe('] Next');
    expect(screen.getByTestId('inbox-prev-key').className).toContain('font-bold');
    expect(prev.getAttribute('aria-keyshortcuts')).toBe('[');
    expect(next.getAttribute('aria-keyshortcuts')).toBe(']');
  });
});
