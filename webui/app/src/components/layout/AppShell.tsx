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
 * `stories/app-page-frame.tsx`, which draws {@link AppShellView} over the
 * stand-ins.
 */

import { useNavigate } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { AppFrame } from './AppFrame';
import { Navbar, type NavbarProps } from './Navbar';
import { InboxProvider } from '../../contexts/InboxContext';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { sharedHomeApi } from '../sidebar/live-services';
import { treeSearchCompletions } from '../sidebar/tree-search';

export interface AppShellViewProps {
  /** False for a page that carries its own top bar (default: the shell's bar). */
  navbar?: boolean;
  /** The page's title in the bar (its `h1`); absent: the app menu's entry for the route. */
  title?: string | undefined;
  /** The bar's workspace crumb. */
  workspaceSwitcher: NonNullable<NavbarProps['workspaceSwitcher']>;
  /** The bar's search completion. */
  search: NonNullable<NavbarProps['search']>;
  children: JSX.Element;
}

/**
 * The shell's View: the {@link AppFrame} and its one top bar over the services
 * it is given. {@link AppShell} gives it the live ones inside the live inbox;
 * a story gives it stand-ins inside the stand-in inbox, so both draw this one
 * frame.
 */
export function AppShellView(props: AppShellViewProps): JSX.Element {
  return (
    <AppFrame
      navbar={
        <Show when={props.navbar ?? true}>
          <Navbar
            workspaceSwitcher={props.workspaceSwitcher}
            search={props.search}
            title={props.title}
          />
        </Show>
      }
    >
      {props.children}
    </AppFrame>
  );
}

export type AppShellProps = Omit<AppShellViewProps, 'workspaceSwitcher' | 'search'>;

/** The running app's shell: {@link AppShellView} over the live services, in the live inbox. */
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
      <AppShellView
        {...(props.navbar === undefined ? {} : { navbar: props.navbar })}
        title={props.title}
        workspaceSwitcher={workspaceSwitcher}
        search={search}
      >
        {props.children}
      </AppShellView>
    </InboxProvider>
  );
}
