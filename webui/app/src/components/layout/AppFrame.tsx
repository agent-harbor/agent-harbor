/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The frame every app page sits in: an optional top navigation, the page, and
 * the footer (WTA-AREQ3). The `(app)` route layout and the Storybook page
 * stories both use it, so a page story shows the page in the same frame as the
 * running app and no story declares a frame of its own.
 */

import type { JSX } from 'solid-js';

import { Footer } from './Footer';

export interface AppFrameProps {
  /** The global navigation; a page with its own top bar passes none. */
  navbar?: JSX.Element;
  children: JSX.Element;
}

export function AppFrame(props: AppFrameProps): JSX.Element {
  return (
    <div class="flex h-screen flex-col bg-surface-page" data-testid="app-frame">
      {props.navbar}
      <main id="main" class="flex-1 overflow-hidden">
        {props.children}
      </main>
      <Footer />
    </div>
  );
}
