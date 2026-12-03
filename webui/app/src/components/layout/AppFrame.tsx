/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The frame every app page sits in: an optional top navigation, the page, and
 * the footer (WTA-AREQ3). The `(app)` route layout and the Storybook page
 * stories both use it, so a page story shows the page in the same frame as the
 * running app and no story declares a frame of its own.
 */

import { createSignal, type JSX } from 'solid-js';

import {
  StatusBarSlotContext,
  type StatusBarSlot,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';

import { Footer } from './Footer';

export interface AppFrameProps {
  /** The global navigation; a page with its own top bar passes none. */
  navbar?: JSX.Element;
  /**
   * Rows of the shell's bottom band above the status bar, as the call bar
   * (WebUI-PRD.md WCALL-AREQ4). The status bar itself stays one row.
   */
  band?: JSX.Element;
  children: JSX.Element;
}

export function AppFrame(props: AppFrameProps): JSX.Element {
  // A page's status bar (PageStatusBar) goes into the footer: ONE bottom row
  // (the operator, 2026-11-19: "the status bar should be a single row"; the
  // footer's hints and the page's bar used to be two rows).
  const [element, setElement] = createSignal<HTMLElement | null>(null);
  const [startElement, setStartElement] = createSignal<HTMLElement | null>(null);
  const [inboxElement, setInboxElement] = createSignal<HTMLElement | null>(null);
  const [pageBars, setPageBars] = createSignal(0);
  const slot: StatusBarSlot = {
    element,
    startElement,
    inboxElement,
    register: () => {
      setPageBars(n => n + 1);
      return () => setPageBars(n => n - 1);
    },
  };
  return (
    <StatusBarSlotContext.Provider value={slot}>
      <div class="app-frame flex h-screen flex-col bg-surface-page" data-testid="app-frame">
        {/* In the desktop app, a frame with no top bar shows a blank drag band
            here so the OS window controls sit in it, not over the page
            (WUI-SH-9; hidden otherwise, see app.css). */}
        <div class="window-titlebar-band" aria-hidden="true" data-testid="window-titlebar-band" />
        {/* The top band pads by the safe-area insets once (WUI-PHONE-AREQ1). */}
        <div data-shell-band="top">{props.navbar}</div>
        <main id="main" class="min-h-0 flex-1 overflow-hidden">
          {props.children}
        </main>
        {/* The bottom band: the rows above the status bar (the call bar) and the
            status bar; its last row clears the home indicator, once. */}
        <div data-shell-band="bottom">
          {props.band}
          <Footer
            slotRef={setElement}
            startSlotRef={setStartElement}
            inboxSlotRef={setInboxElement}
            pageBar={pageBars() > 0}
          />
        </div>
      </div>
    </StatusBarSlotContext.Provider>
  );
}
