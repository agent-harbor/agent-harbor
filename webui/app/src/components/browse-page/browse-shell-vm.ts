/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell of a browse page (a long list of cards in the centre column, the
 * focused card's contents in the right sidebar): the task page's layout with
 * the left sidebar of running sessions, the sidebars' remembered visibility
 * and maximize state, the top bar's search box, the app menu and the
 * workspace switcher. The workspace index (`/workspaces/:id/issues|areqs`,
 * WSIX-AREQ4) and the inbox page (`/inbox`, WINBOX-AREQ1) are built on it, so
 * the two pages have one shell, not two copies of it.
 */

import { createSignal, type Accessor } from 'solid-js';
import {
  createShownSidebars,
  createSidebarPreference,
} from '@agent-harbor/webui-shared/lib/sidebar-preference';
import { sidebarsStartHidden } from '@agent-harbor/webui-shared/lib/shell-layout';
import type { SessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';

import { createWorkspaceSidebarVM } from '../sidebar/workspace-sidebar-vm';
import type { WorkspaceSidebarServices } from '../sidebar/workspace-sidebar-services';
import { treeSearchBoxSources } from '../sidebar/tree-search';
import type { NavSection } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';

/** What a browse page's shell reaches: navigation, the menu, the switcher and the left sidebar. */
export interface BrowseShellServices {
  /** Navigates; `replace` swaps the history entry (selection changes). */
  navigate: (path: string, options?: { replace?: boolean }) => void;
  /** The app menu's sections; absent: no menu. */
  menuSections?: () => NavSection[];
  /** The workspace switcher, the top bar's first crumb. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /**
   * The left sidebar (running sessions, conversations), the task page's own;
   * its tree also feeds the top bar's global search.
   */
  sidebar: WorkspaceSidebarServices;
  /**
   * The top bar search box's session search and the values it completes
   * (specs/Hub-Synced-Session-Search.md, HSS4); absent: the box searches the
   * tree's conversations only.
   */
  search?: SessionSearchServices;
}

export interface BrowseShellOptions {
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
}

export function createBrowseShellVM(services: BrowseShellServices, opts: BrowseShellOptions = {}) {
  // As the user keeps them on every page (TOP-66, `ui.sidebar.*`). A window
  // too narrow for both sidebars beside the centre starts with both hidden
  // (the cards alone), and the width hides them without changing the choice;
  // widening shows them again (shell-layout.ts, WUI-SH-12).
  const sidebars = createShownSidebars(
    createSidebarPreference('left', opts.sidebars?.left),
    createSidebarPreference('right', opts.sidebars?.right),
    !opts.sidebars && sidebarsStartHidden(),
  );
  const [fullWidth, setFullWidth] = createSignal<'left' | 'right' | null>(null);
  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: sidebars.left.shown(),
      initialFilesVisible: sidebars.right.shown(),
    });
  const sidebar = createWorkspaceSidebarVM(services.sidebar, {
    selection: () => null,
    fullWidth: () => fullWidth() === 'left',
  });

  return {
    layout,
    sidebar,
    toggleTree: () => sidebars.left.set(v => !v),
    toggleDetail: () => sidebars.right.set(v => !v),
    /**
     * Shows the right sidebar with the focused card's contents, whether or not
     * it was shown (WSIX-AREQ4, amended 2026-11-24: no accordion). A maximized
     * left sidebar is restored so the contents show.
     */
    showContents: () => {
      if (fullWidth() === 'left') setFullWidth(null);
      sidebars.right.set(true);
    },
    /** The shell hid a sidebar for the width; the user's choice stays. */
    hideSidebar: sidebars.onSidebarHide,
    /** The window is wide enough again: what the width hid shows again. */
    sidebarsFit: sidebars.onSidebarsFit,
    fullWidth,
    setFullWidth,
    /**
     * The top bar's search box (specs/Hub-Synced-Session-Search.md, HSS4), as
     * on the home page: the hub's sessions and the tree's conversations, its
     * values, and opening a hit (its page).
     */
    searchSources: treeSearchBoxSources(services.sidebar.tree, services.search),
    searchValues: services.search?.values,
    openSearchHit: (href: string) => services.navigate(href),
    menuSections: services.menuSections as Accessor<NavSection[]> | undefined,
    workspaceSwitcher: services.workspaceSwitcher as WorkspaceSwitcherServices | undefined,
  };
}

export type BrowseShellVM = ReturnType<typeof createBrowseShellVM>;
