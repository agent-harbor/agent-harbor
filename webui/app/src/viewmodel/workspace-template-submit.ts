/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What submitting the New Workspace template dialog does (Workspace-Templates
 * M7, `specs/Workspace-Templates.md` "Server-Side Template Apply"): create the
 * workspace record, then ask the server to apply the template to it.
 *
 * Applying can legitimately be refused: a record created here has no checkout
 * carrying its identity, so a server that hosts no checkout for it answers
 * `409`; a caller without workspace-administration permission gets `403`; the
 * planner refuses a bad override with `422`. None of that undoes the record,
 * so a refusal is reported next to the record's creation, with the reason and
 * the CLI command that applies the template from a checkout instead.
 *
 * Pure presentation logic over a narrow client interface (no SolidJS imports).
 */

import type {
  ApplyWorkspaceTemplateRequest,
  ApplyWorkspaceTemplateResponse,
} from '@agent-harbor/rest-client';

import type {
  WorkspaceTemplateRequest,
  WorkspaceTemplateSubmitResult,
} from './workspace-template-picker-vm';

/** The two REST calls the submission makes. */
export interface TemplateApplyClient {
  createWorkspace(data: { name: string }): Promise<{ id: string; name: string }>;
  applyWorkspaceTemplate(
    id: string,
    data: ApplyWorkspaceTemplateRequest,
  ): Promise<ApplyWorkspaceTemplateResponse>;
}

/** The apply request the dialog's selection stands for. */
export function applyRequestOf(request: WorkspaceTemplateRequest): ApplyWorkspaceTemplateRequest {
  return {
    template: request.template,
    overrides: { ...request.overrides },
    connectors: [...request.connectors],
  };
}

/** One sentence on what a successful apply did. */
export function describeApplied(answer: ApplyWorkspaceTemplateResponse): string {
  const changed = answer.plan.configuration.changes.filter(
    change => change.change !== 'unchanged',
  ).length;
  const created =
    (answer.applied?.directories_created.length ?? 0) +
    (answer.applied?.readmes_created.length ?? 0);
  const hints = answer.plan.hints.length;
  const hintText = hints > 0 ? ` ${hints} setup hint${hints === 1 ? '' : 's'} to follow up.` : '';
  return `${changed} configuration key${changed === 1 ? '' : 's'} changed and ${created} director${created === 1 ? 'y or README' : 'ies and READMEs'} created.${hintText}`;
}

/**
 * Create the workspace record, then apply the template to it. Creation
 * failures reject (the dialog stays open); an apply refusal resolves with
 * `applied: false` and the reason.
 */
export async function createWorkspaceAndApplyTemplate(
  client: TemplateApplyClient,
  request: WorkspaceTemplateRequest,
): Promise<WorkspaceTemplateSubmitResult> {
  const workspace = await client.createWorkspace({ name: request.name });
  try {
    const answer = await client.applyWorkspaceTemplate(workspace.id, applyRequestOf(request));
    return {
      workspaceId: workspace.id,
      applied: true,
      notice: `Workspace "${workspace.name}" (${workspace.id}) was created and the ${request.template} template was applied: ${describeApplied(answer)}`,
    };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return {
      workspaceId: workspace.id,
      applied: false,
      notice: `Workspace "${workspace.name}" (${workspace.id}) was created, but the server did not apply the ${request.template} template: ${reason}`,
    };
  }
}
