/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A page story's frame: the production `AppFrame` with the app's `Navbar`, as
 * `routes/(app).tsx` renders every page that has no top bar of its own. The
 * Navbar carries the window-controls safe area (WUI-SH-9), so a page title
 * never sits under the macOS traffic lights. Its crumb is the workspace crumb
 * every page shows (the live routes pass the live switcher services): the
 * story workspaces with their counters, not the no-data "Agent Harbor"
 * fallback. Wrap it in `StorybookProviders`.
 */

import type { JSX } from 'solid-js';

import { AppFrame } from '../components/layout/AppFrame';
import { Navbar } from '../components/layout/Navbar';
import { FakeInboxProvider } from '../stand-ins/inbox';
import { createFakeWorkspaceSwitcher } from '../stand-ins/workspaces';

export function AppPageFrame(props: {
  children: JSX.Element;
  /** The page's title in the bar's crumbs (a story's location has no route). */
  title?: string;
}): JSX.Element {
  return (
    <FakeInboxProvider>
      <AppFrame
        navbar={
          <Navbar
            {...(props.title ? { title: props.title } : {})}
            workspaceSwitcher={createFakeWorkspaceSwitcher()}
            // The shell bar's search; a story has nothing to complete.
            search={{ complete: async () => [], onSelect: () => {} }}
          />
        }
      >
        {props.children}
      </AppFrame>
    </FakeInboxProvider>
  );
}
