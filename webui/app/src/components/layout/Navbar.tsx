/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { A, useLocation } from '@solidjs/router';
import { For, Show, type JSX } from 'solid-js';

import agentHarborLogo from '../../assets/agent-harbor-logo.svg';
import { Breadcrumbs } from './Breadcrumbs';
import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import type { Workspace } from '@agent-harbor/rest-client';
import { ExecutorSummary } from './ExecutorSummary';
import { usePlatform } from '../../contexts/PlatformContext';
import { getHomePinnedPortalNavItems, getHomePortalNavSections } from '../../lib/nav-registry';
import { PortalMenu } from './PortalMenu';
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
  /** Number of unread notifications (0 hides badge). */
  unreadNotificationCount?: number;
  /** Called when the notification bell is clicked. */
  onNotificationClick?: () => void;
}

export const Navbar = (props: NavbarProps) => {
  const location = useLocation();

  const isActive = (path: string) => location.pathname === path;
  const { capabilities } = usePlatform();
  const homePinnedItems = () => getHomePinnedPortalNavItems(capabilities());
  const homePortalSections = () => getHomePortalNavSections(capabilities());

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
    <header class="relative z-30 border-b border-bdr-subtle bg-surface-page/80 px-3 py-3 backdrop-blur-md sm:px-6 sm:py-4">
      <div class="flex flex-wrap items-center gap-2">
        <div class="flex min-w-0 items-center gap-3">
          <img
            src={agentHarborLogo}
            alt="Agent Harbor Logo"
            class="h-8 w-8 drop-shadow-[0_0_8px_rgba(0,255,247,0.4)]"
            width="32"
            height="32"
          />
          <h1 class="truncate font-mono text-base font-bold tracking-tight text-heading sm:text-lg">
            Agent Harbor
          </h1>
        </div>
        <Show when={shouldShowWorkspaceSwitcher()}>
          <WorkspaceSwitcher
            workspaces={workspaces()}
            currentWorkspace={current()}
            {...(props.onSwitchWorkspace ? { onSwitch: props.onSwitchWorkspace } : {})}
            {...(props.onCreateWorkspace ? { onCreate: props.onCreateWorkspace } : {})}
            {...(props.templatePicker ? { templatePicker: props.templatePicker } : {})}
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
                  <span class="absolute -right-0.5 -top-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-brand-primary px-1 text-[10px] font-bold text-black">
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
            Portal pages reachable from the tasks view, the app's home screen
            (specs/WebUI-PRD.md § "Portal navigation from the home screen";
            Account-Limits-Dashboard AL46, AL47). The "Portal" menu lists every
            portal page the portal's own side navigation shows for this
            deployment; "Account limits" is also pinned as a direct link
            (AL46). Both lists are data from the nav registry
            (`getHomePortalNavSections`, `getHomePinnedPortalNavItems`), derived
            from the sidebar's entries; a page is added there, not here. Labels
            hide on narrow screens like their neighbors', so every control
            carries its name.
          */}
          <div class="flex items-center gap-1" role="group" aria-label="Portal">
            <For each={homePinnedItems()}>
              {item => (
                <A
                  href={item.href}
                  class={`
                    inline-flex items-center gap-1 rounded-lg px-2 py-2 font-mono text-sm font-medium
                    transition-all duration-200 sm:px-4
                    focus-visible:ring-2 focus-visible:ring-cyan-400
                    focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
                  `}
                  classList={{
                    'bg-surface-hover text-heading': isActive(item.href),
                    'text-secondary hover:text-heading hover:bg-surface-hover/50': !isActive(
                      item.href,
                    ),
                  }}
                  aria-current={isActive(item.href) ? 'page' : undefined}
                  aria-label={item.name}
                  title={item.name}
                  data-testid={`nav-portal-${item.href.replace(/^\/portal\/?/, '') || 'home'}`}
                >
                  <svg
                    class="h-4 w-4"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d={item.icon}
                    />
                  </svg>
                  <span class="hidden md:inline">{item.name}</span>
                </A>
              )}
            </For>
            <Show when={homePortalSections().length > 0}>
              <PortalMenu sections={homePortalSections()} isActive={isActive} />
            </Show>
          </div>
          <A
            href="/org-chart"
            class={`
              inline-flex items-center gap-1 rounded-lg px-2 py-2 font-mono text-sm font-medium
              transition-all duration-200 sm:px-4
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
            `}
            classList={{
              'bg-surface-hover text-heading': isActive('/org-chart'),
              'text-secondary hover:text-heading hover:bg-surface-hover/50':
                !isActive('/org-chart'),
            }}
            aria-current={location.pathname === '/org-chart' ? 'page' : undefined}
            aria-label="Org &amp; Heartbeat"
            data-testid="nav-org-chart"
          >
            <span aria-hidden="true">🏢</span>
            <span class="hidden md:inline">Org &amp; Heartbeat</span>
          </A>
          <A
            href="/analytics"
            class={`
              inline-flex items-center gap-1 rounded-lg px-2 py-2 font-mono text-sm font-medium
              transition-all duration-200 sm:px-4
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
            `}
            classList={{
              'bg-surface-hover text-heading': isActive('/analytics'),
              'text-secondary hover:text-heading hover:bg-surface-hover/50':
                !isActive('/analytics'),
            }}
            aria-current={location.pathname === '/analytics' ? 'page' : undefined}
            data-testid="nav-analytics"
          >
            <span aria-hidden="true">📊</span>
            <span class="hidden md:inline">Analytics</span>
          </A>
          <A
            href="/settings"
            class={`
              inline-flex items-center gap-1 rounded-lg px-2 py-2 font-mono text-sm font-medium
              transition-all duration-200 sm:px-4
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
            `}
            classList={{
              'bg-surface-hover text-heading': isActive('/settings'),
              'text-secondary hover:text-heading hover:bg-surface-hover/50': !isActive('/settings'),
            }}
            aria-current={location.pathname === '/settings' ? 'page' : undefined}
          >
            <span aria-hidden="true">⚙️</span>
            <span class="hidden md:inline">Settings</span>
          </A>
        </nav>
      </div>
    </header>
  );
};
