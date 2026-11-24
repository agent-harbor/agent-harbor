/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useLocation } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { Breadcrumbs } from './Breadcrumbs';
import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import type { Workspace } from '@agent-harbor/rest-client';
import { ExecutorSummary } from './ExecutorSummary';
import { usePlatform } from '../../contexts/PlatformContext';
import { getAppMenuSections } from '../../lib/nav-registry';
import { HamburgerMenu } from './HamburgerMenu';
import type { WorkspaceSwitcherProps } from './WorkspaceSwitcher';

/** Default workspace shown when no workspace data is loaded yet. */
const defaultWorkspace: Workspace = {
  id: 'default',
  name: 'Agent Harbor',
  slug: 'agent-harbor',
  repoCount: 0,
  createdAt: '',
  isDefault: true,
};

export interface NavbarProps {
  /** Live input inbox, supplied by the application session context. */
  inputRequired?: JSX.Element;
  /** Available workspaces for the switcher. Falls back to a single default. */
  workspaces?: Workspace[];
  /** Currently active workspace. Falls back to defaultWorkspace. */
  currentWorkspace?: Workspace;
  /** Called when the user selects a different workspace. */
  onSwitchWorkspace?: (workspace: Workspace) => void;
  /** Called when the user clicks "Create Workspace". */
  onCreateWorkspace?: () => void;
  /** The New Workspace template picker; see `WorkspaceSwitcherProps.templatePicker`. */
  templatePicker?: WorkspaceSwitcherProps['templatePicker'];
  /** The switcher rows' issue and AREQ counts; see `WorkspaceSwitcherProps.loadIndexSummary`. */
  loadIndexSummary?: WorkspaceSwitcherProps['loadIndexSummary'];
  /** Number of unread notifications (0 hides badge). */
  unreadNotificationCount?: number;
  /** Called when the notification bell is clicked. */
  onNotificationClick?: () => void;
}

export const Navbar = (props: NavbarProps) => {
  const location = useLocation();

  const isActive = (path: string) => location.pathname === path;
  const platform = usePlatform();
  // A browser signed in to a hub that requires sign-in can end its session
  // from the menu (WSIGN-AREQ3).
  const menuSections = () =>
    getAppMenuSections(platform.capabilities(), {
      signedInToHub: platform.webSession() !== null,
    });

  const workspaces = () => props.workspaces ?? [defaultWorkspace];
  const current = () => props.currentWorkspace ?? defaultWorkspace;
  const shouldShowWorkspaceSwitcher = () =>
    workspaces().length > 1 ||
    Boolean(props.onCreateWorkspace) ||
    Boolean(props.templatePicker) ||
    !current().isDefault;

  return (
    // `relative z-30`: the backdrop blur makes the header a stacking context,
    // and without a z-index the page content after it paints over its
    // dropdowns (the Portal pages menu, the workspace switcher).
    //
    // `window-titlebar` and `window-inset:`: in the macOS app the bar is the
    // window's drag area, starts after the OS window controls and centres its
    // 36 px row on them (14 + 18 = --window-controls-center-y; TOP-57..TOP-59).
    <header class="window-titlebar relative z-30 border-b border-bdr-subtle bg-surface-page/80 px-3 py-3 backdrop-blur-md sm:px-6 sm:py-4 window-inset:py-3.5 window-inset:pl-[var(--window-controls-inset-start)]">
      <div class="flex flex-wrap items-center gap-2">
        {/* The brand label is the hamburger menu (TDP-AREQ8). */}
        <HamburgerMenu sections={menuSections()} isActive={isActive} />
        <Show when={shouldShowWorkspaceSwitcher()}>
          <WorkspaceSwitcher
            workspaces={workspaces()}
            currentWorkspace={current()}
            {...(props.onSwitchWorkspace ? { onSwitch: props.onSwitchWorkspace } : {})}
            {...(props.onCreateWorkspace ? { onCreate: props.onCreateWorkspace } : {})}
            {...(props.templatePicker ? { templatePicker: props.templatePicker } : {})}
            {...(props.loadIndexSummary ? { loadIndexSummary: props.loadIndexSummary } : {})}
          />
        </Show>
        <Breadcrumbs />
        <nav
          class="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-1"
          aria-label="Primary"
        >
          <Show
            when={props.inputRequired}
            fallback={
              <button
                type="button"
                class="relative rounded-lg p-2 text-secondary transition-all duration-200 hover:bg-surface-hover/50 hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400 focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page"
                onClick={() => props.onNotificationClick?.()}
                aria-label={`Notifications${(props.unreadNotificationCount ?? 0) > 0 ? ` (${props.unreadNotificationCount} unread)` : ''}`}
              >
                <svg
                  class="h-5 w-5"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="2"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M14.857 17.082a23.848 23.848 0 0 0 5.454-1.31A8.967 8.967 0 0 1 18 9.75V9A6 6 0 0 0 6 9v.75a8.967 8.967 0 0 1-2.312 6.022c1.733.64 3.56 1.085 5.455 1.31m5.714 0a24.255 24.255 0 0 1-5.714 0m5.714 0a3 3 0 1 1-5.714 0"
                  />
                </svg>
                <Show when={(props.unreadNotificationCount ?? 0) > 0}>
                  <span class="absolute -right-0.5 -top-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-brand-primary px-1 text-[11px] font-bold tabular-nums text-on-brand">
                    {props.unreadNotificationCount! > 99 ? '99+' : props.unreadNotificationCount}
                  </span>
                </Show>
              </button>
            }
          >
            {props.inputRequired}
          </Show>

          <ExecutorSummary />
          {/*
            The standalone /remote-view route was retired with the globally
            reachable ad-hoc remote-view session (Interactive-Login-Requests M6).
            The login surface is now the request-scoped card in the Inbox task,
            reached through the LOGIN REQUIRED blocked-bucket card, not a global
            nav destination.
          */}
          {/*
            Portal, Account limits, Analytics, Org & Heartbeat and Settings are
            entries of the hamburger menu at the left of the bar, not controls
            here (specs/WebUI-Task-Details-Page.md, TDP-AREQ6 and TDP-AREQ8): the
            bar keeps only what is relevant to the current work.
          */}
        </nav>
      </div>
    </header>
  );
};
