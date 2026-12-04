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

import type { BrowseShellServices } from '../../components/browse-page/browse-shell-vm';

/** `GET /api/v1/workspaces/{id}/issues|areqs[/…]` (Workspace-Index.md § REST API). */
export interface WorkspaceIndexApi {
  listIssues(workspaceId: string): Promise<WorkspaceIssueList>;
  getIssue(workspaceId: string, name: string): Promise<WorkspaceIssueDetail>;
  listAreqs(workspaceId: string): Promise<WorkspaceAreqList>;
  getAreq(workspaceId: string, id: string): Promise<WorkspaceAreqDetail>;
}

/** The index's reads and the browse page's shell (navigation, menu, switcher, left sidebar). */
export interface WorkspaceIndexServices extends BrowseShellServices {
  api: WorkspaceIndexApi;
}
