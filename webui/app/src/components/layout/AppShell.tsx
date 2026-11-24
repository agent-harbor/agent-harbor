/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The running app's shell around a page: the inbox, the {@link AppFrame}
 * (window-controls safe area, status bar) and the shell's one top bar
 * ({@link Navbar}) with the live workspace crumb and search. The `(app)`
 * layout and the Portal and Admin layouts all render their pages in it, so
 * every page of the app sits in one frame (the operator, 2026-11-24:
 * specs/Design-System/WebUI/portal-and-admin.md). The story counterpart is
 * `stories/app-page-frame.tsx`.
 */

import { useNavigate } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { AppFrame } from './AppFrame';
import { Navbar } from './Navbar';
import { InboxProvider } from '../../contexts/InboxContext';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { sharedHomeApi } from '../sidebar/live-services';
import { treeSearchCompletions } from '../sidebar/tree-search';

export interface AppShellProps {
  /** False for a page that carries its own top bar (default: the shell's bar). */
  navbar?: boolean;
  /** The page's title in the bar (its `h1`); absent: the app menu's entry for the route. */
  title?: string | undefined;
  children: JSX.Element;
}

export function AppShell(props: AppShellProps): JSX.Element {
  const navigate = useNavigate();
  const workspaceSwitcher = createLiveWorkspaceSwitcherServices();
  // The shell bar's search, as on the home page: conversations and sessions.
  const search = {
    complete: (query: string) => treeSearchCompletions(sharedHomeApi(), query),
    onSelect: (completion: { id: string }) => navigate(completion.id),
  };
  return (
    <InboxProvider>
      <AppFrame
        navbar={
          <Show when={props.navbar ?? true}>
            <Navbar workspaceSwitcher={workspaceSwitcher} search={search} title={props.title} />
          </Show>
        }
      >
        {props.children}
      </AppFrame>
    </InboxProvider>
  );
}
