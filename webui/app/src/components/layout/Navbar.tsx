/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { A, useLocation } from '@solidjs/router';
import { Show } from 'solid-js';

import agentHarborLogo from '../../assets/agent-harbor-logo.svg';
import { Breadcrumbs } from './Breadcrumbs';
import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import type { Workspace } from '@agent-harbor/rest-client';
import { ExecutorSummary } from './ExecutorSummary';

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
  /** Available workspaces for the switcher. Falls back to a single default. */
  workspaces?: Workspace[];
  /** Currently active workspace. Falls back to defaultWorkspace. */
  currentWorkspace?: Workspace;
  /** Called when the user selects a different workspace. */
  onSwitchWorkspace?: (workspace: Workspace) => void;
  /** Called when the user clicks "Create Workspace". */
  onCreateWorkspace?: () => void;
  /** Number of unread notifications (0 hides badge). */
  unreadNotificationCount?: number;
  /** Called when the notification bell is clicked. */
  onNotificationClick?: () => void;
}

export const Navbar = (props: NavbarProps) => {
  const location = useLocation();

  const isActive = (path: string) => location.pathname === path;

  const workspaces = () => props.workspaces ?? [defaultWorkspace];
  const current = () => props.currentWorkspace ?? defaultWorkspace;

  return (
    <header class="border-b border-bdr-subtle bg-surface-page/80 px-6 py-4 backdrop-blur-md">
      <div class="flex items-center">
        <div class="flex items-center space-x-3">
          <img
            src={agentHarborLogo}
            alt="Agent Harbor Logo"
            class="h-8 w-8 drop-shadow-[0_0_8px_rgba(0,255,247,0.4)]"
            width="32"
            height="32"
          />
          <h1 class="font-mono text-lg font-bold tracking-tight text-heading">Agent Harbor</h1>
        </div>
        <WorkspaceSwitcher
          workspaces={workspaces()}
          currentWorkspace={current()}
          {...(props.onSwitchWorkspace ? { onSwitch: props.onSwitchWorkspace } : {})}
          {...(props.onCreateWorkspace ? { onCreate: props.onCreateWorkspace } : {})}
        />
        <Breadcrumbs />
        <nav class="flex items-center space-x-1" aria-label="Primary">
          {/* Notification bell */}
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

          <ExecutorSummary />
          <A
            href="/remote-view"
            class={`
              rounded-lg px-4 py-2 font-mono text-sm font-medium transition-all duration-200
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
            `}
            classList={{
              'bg-surface-hover text-heading': isActive('/remote-view'),
              'text-secondary hover:text-heading hover:bg-surface-hover/50':
                !isActive('/remote-view'),
            }}
            aria-current={location.pathname === '/remote-view' ? 'page' : undefined}
          >
            <span aria-hidden="true">🖥️</span> Remote View
          </A>
          <A
            href="/analytics"
            class={`
              rounded-lg px-4 py-2 font-mono text-sm font-medium transition-all duration-200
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
            <span aria-hidden="true">📊</span> Analytics
          </A>
          <A
            href="/settings"
            class={`
              rounded-lg px-4 py-2 font-mono text-sm font-medium transition-all duration-200
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
            `}
            classList={{
              'bg-surface-hover text-heading': isActive('/settings'),
              'text-secondary hover:text-heading hover:bg-surface-hover/50': !isActive('/settings'),
            }}
            aria-current={location.pathname === '/settings' ? 'page' : undefined}
          >
            <span aria-hidden="true">⚙️</span> Settings
          </A>
        </nav>
      </div>
    </header>
  );
};
