/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useLocation } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import {
  PageTopBar,
  TopBarSearch,
  type SearchCompletion,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';

import { PageTitleCrumbs, PageWorkspaceSwitcher } from './PageWorkspaceSwitcher';
import { ExecutorSummary } from './ExecutorSummary';
import { usePlatform } from '../../contexts/PlatformContext';
import { getAppMenuSections, type NavSection } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import { HamburgerMenu } from './HamburgerMenu';

export interface NavbarProps {
  /** Live input inbox, supplied by the application session context. */
  inputRequired?: JSX.Element;
  /**
   * The workspace item that leads the crumbs, as on the task, home and
   * conversation pages (TDP-AREQ2); absent: the default workspace.
   */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /** The page's title, the crumb after the workspace; absent: the menu entry of the route. */
  title?: JSX.Element;
  /** The shell bar's search (TDP-AREQ20): its completions and opening one. */
  search?: {
    complete: (query: string) => Promise<SearchCompletion[]>;
    onSelect: (completion: SearchCompletion) => void;
  };
  /** Number of unread notifications (0 hides badge). */
  unreadNotificationCount?: number;
  /** Called when the notification bell is clicked. */
  onNotificationClick?: () => void;
}

/** The app menu's entry for a path: the page's title in the crumbs. */
function menuTitle(sections: NavSection[], pathname: string): string | undefined {
  for (const section of sections) {
    for (const item of section.items) {
      if (item.exact || item.href === '/' ? pathname === item.href : pathname.startsWith(item.href))
        return item.name;
    }
  }
  return undefined;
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

  return (
    // The shell's one top bar (PageTopBar: the task, home and conversation
    // pages' bar; WUI-SH-3): its chrome surface, its 28 px controls and its
    // window-controls safe area (TOP-57..TOP-59), not a second bar of its own.
    <PageTopBar
      testId="navbar"
      left={
        // The brand label is the hamburger menu (TDP-AREQ8).
        <HamburgerMenu sections={menuSections()} isActive={isActive} />
      }
      crumbs={
        // The shell bar's crumbs: the workspace item, then the page's title.
        <Show
          when={props.title ?? menuTitle(menuSections(), location.pathname)}
          fallback={<PageWorkspaceSwitcher services={props.workspaceSwitcher} />}
        >
          {title => <PageTitleCrumbs services={props.workspaceSwitcher} title={title()} />}
        </Show>
      }
      actions={
        <nav class="flex min-w-0 items-center gap-1" aria-label="Primary">
          <Show
            when={props.inputRequired}
            fallback={
              <button
                type="button"
                class={`gap-1 px-1.5 ${barIconButtonClass({ size: 'none' })} h-7 min-w-7`}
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
                {/* The count inside the button's box, after the bell (TOP-35). */}
                <Show when={(props.unreadNotificationCount ?? 0) > 0}>
                  <span class="flex h-4 min-w-4 items-center justify-center rounded-full bg-brand-primary px-1 text-[11px] font-bold tabular-nums text-on-brand">
                    {props.unreadNotificationCount! > 99 ? '99+' : props.unreadNotificationCount}
                  </span>
                </Show>
              </button>
            }
          >
            {props.inputRequired}
          </Show>

          <ExecutorSummary />
          <Show when={props.search}>
            {search => (
              <TopBarSearch
                complete={search().complete}
                onSelect={search().onSelect}
                bindShortcut
                testId="navbar-search"
              />
            )}
          </Show>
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
