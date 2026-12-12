/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useLocation } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { SessionSearchBox } from '@agent-harbor/webui-shared/components/task-details/SessionSearchBox';
import type { SessionSearchValues } from '@agent-harbor/webui-shared/lib/session-search-query';
import type { SearchSource } from '@agent-harbor/webui-shared/lib/session-search-results';

import { PageTitleCrumbs, PageWorkspaceSwitcher } from './PageWorkspaceSwitcher';
import { ExecutorSummary } from './ExecutorSummary';
import type { ExecutorSummaryService } from '~/services/executor-summary';
import { usePlatform } from '../../contexts/PlatformContext';
import { getAppMenuSections, type NavSection } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import { HamburgerMenu } from './HamburgerMenu';

export interface NavbarProps {
  /** The executor-summary service the bar's executor button reads (the shell's). */
  executors: ExecutorSummaryService;
  /**
   * The workspace item that leads the crumbs, as on the task, home and
   * conversation pages (TDP-AREQ2); absent: the default workspace.
   */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /** The page's title, the crumb after the workspace; absent: the menu entry of the route. */
  title?: JSX.Element | undefined;
  /**
   * The shell bar's search box (specs/Hub-Synced-Session-Search.md, HSS4): the
   * kinds of item it searches, the values it completes, and opening a hit.
   */
  search?: NavbarSearch;
  /** The left sidebar's toggle, at the row's start before the menu (TOP-66). */
  leftToggle?: JSX.Element;
  /** The right sidebar's toggle, at the row's end; disabled on a page with no side panel (TOP-66). */
  rightToggle?: JSX.Element;
}

/** The services of the shell bar's search box. */
export interface NavbarSearch {
  sources: readonly SearchSource[];
  values?: () => Promise<SessionSearchValues>;
  navigate: (href: string) => void;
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
        // The left toggle, then the brand label, the hamburger menu (TDP-AREQ8),
        // at the places the task, home and conversation pages' bars have them.
        <>
          {props.leftToggle}
          <HamburgerMenu sections={menuSections()} isActive={isActive} />
        </>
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
        <nav
          class="flex min-w-0 items-center gap-2"
          aria-label={format(
            t({ comment: 'The accessible name of the top bar’s main navigation' })`Primary`,
          )}
        >
          {/* No inbox controls here: the inbox (its bell and Next in inbox)
              is the status bar's on every page, this one included (the
              footer draws it when the page has no bar of its own); Prev and
              Next in a top bar were task navigation on pages with no task. */}
          <ExecutorSummary read={props.executors} />
          <Show when={props.search}>
            {search => (
              <SessionSearchBox
                sources={search().sources}
                {...(search().values ? { values: search().values } : {})}
                navigate={search().navigate}
                bindShortcuts
                testId="session-search"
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
      right={props.rightToggle}
    />
  );
};
