/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useLocation } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';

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
    // The shell's one top bar (PageTopBar: the task, home and conversation
    // pages' bar; WUI-SH-3): its chrome surface, its 28 px controls and its
    // window-controls safe area (TOP-57..TOP-59), not a second bar of its own.
    <PageTopBar
      testId="navbar"
      left={
        <>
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
        </>
      }
      crumbs={<Breadcrumbs />}
      actions={
        <nav class="flex min-w-0 items-center gap-1" aria-label="Primary">
          <Show
            when={props.inputRequired}
            fallback={
              <button
                type="button"
                class={`relative ${barIconButtonClass()}`}
                onClick={() => props.onNotificationClick?.()}
                aria-label={`Notifications${(props.unreadNotificationCount ?? 0) > 0 ? ` (${props.unreadNotificationCount} unread)` : ''}`}
              >
                <svg
                  class="h-4 w-4"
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
      }
    />
  );
};
