/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useLocation } from '@solidjs/router';
import { Show } from 'solid-js';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';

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
          {/* No inbox controls here: the inbox (its bell and Next in inbox)
              is the status bar's on every page, this one included (the
              footer draws it when the page has no bar of its own); Prev and
              Next in a top bar were task navigation on pages with no task. */}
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
