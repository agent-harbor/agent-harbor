/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live workspace switcher services, as the app's navbar has always wired
 * them: the default workspace and the New Workspace template picker over the
 * REST API.
 */

import type { Workspace } from '@agent-harbor/rest-client';

import { apiClient } from './api';
import { createWorkspaceAndApplyTemplate } from '../viewmodel/workspace-template-submit';
import type {
  LoadTemplates,
  SubmitWorkspaceTemplate,
} from '../viewmodel/workspace-template-picker-vm';
import type { WorkspaceSwitcherServices } from '../viewmodel/workspace-switcher-services';

/** The template catalog: `GET /api/v1/extensions?category=workspace-template`. */
const loadWorkspaceTemplates: LoadTemplates = () => apiClient.listWorkspaceTemplates();

/**
 * Submitting the New Workspace dialog creates the workspace record
 * (`POST /api/v1/workspaces`) and asks the server to apply the template to it
 * (`POST /api/v1/workspaces/{id}/template`). The server applies only to a
 * checkout it hosts, so a refusal is reported with the CLI command instead
 * (see `createWorkspaceAndApplyTemplate`).
 */
const submitWorkspaceTemplate: SubmitWorkspaceTemplate = request =>
  createWorkspaceAndApplyTemplate(apiClient, request);

/**
 * A row's counts: `GET /api/v1/workspaces/{id}/index` (specs/Workspace-Index.md).
 * A server that does not host the checkout answers `409`, and one without the
 * route `404`; either rejects, and the row shows no counters (WSIX-AREQ2).
 */
const loadWorkspaceIndexSummary = (workspace: Workspace) =>
  apiClient.getWorkspaceIndex(workspace.id);

export function createLiveWorkspaceSwitcherServices(): WorkspaceSwitcherServices {
  return {
    templatePicker: { loadTemplates: loadWorkspaceTemplates, onSubmit: submitWorkspaceTemplate },
    loadIndexSummary: loadWorkspaceIndexSummary,
    // The crumb's name for a workspace's own index pages (WSIX-AREQ8).
    loadWorkspace: id => apiClient.getWorkspace(id),
  };
}
