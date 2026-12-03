/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the workspace index page's ViewModel may reach
 * (specs/Workspace-Index.md, WSIX-AREQ4; specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3/4): the index's reads, navigation, the app menu, the workspace
 * switcher and the left sidebar. The live route builds them over the REST client; a story or a test
 * supplies the generated stand-in data.
 */

import type {
  WorkspaceAreqDetail,
  WorkspaceAreqList,
  WorkspaceIssueDetail,
  WorkspaceIssueList,
} from '@agent-harbor/rest-client';

import type { SessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';

import type { WorkspaceSidebarServices } from '../../components/sidebar/workspace-sidebar-services';
import type { NavSection } from '../../lib/nav-registry';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';

/** `GET /api/v1/workspaces/{id}/issues|areqs[/…]` (Workspace-Index.md § REST API). */
export interface WorkspaceIndexApi {
  listIssues(workspaceId: string): Promise<WorkspaceIssueList>;
  getIssue(workspaceId: string, name: string): Promise<WorkspaceIssueDetail>;
  listAreqs(workspaceId: string): Promise<WorkspaceAreqList>;
  getAreq(workspaceId: string, id: string): Promise<WorkspaceAreqDetail>;
}

export interface WorkspaceIndexServices {
  api: WorkspaceIndexApi;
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
