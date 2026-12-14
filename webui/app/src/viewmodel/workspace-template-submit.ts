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
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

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

/** How many configuration keys an apply changed. */
function keysChanged(count: number): string {
  return format(
    tn(
      '{$count} configuration key changed',
      '{$count} configuration keys changed',
      { count },
      { comment: 'The first half of "… changed and … created." after a template is applied.' },
    ),
  );
}

/** How many directories and READMEs an apply created. */
function directoriesCreated(count: number): string {
  return format(
    tn(
      '{$count} directory or README created',
      '{$count} directories and READMEs created',
      { count },
      { comment: 'The second half of "… changed and … created." after a template is applied.' },
    ),
  );
}

/** How many setup hints an apply left to follow up. */
function hintsToFollowUp(count: number): string {
  return format(
    tn('{$count} setup hint to follow up.', '{$count} setup hints to follow up.', { count }),
  );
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
  const keys = keysChanged(changed);
  const directories = directoriesCreated(created);
  const done = format(
    t({
      comment:
        'What applying a template did: "3 configuration keys changed" and "2 directories and READMEs created".',
    })`${keys} and ${directories}.`,
  );
  if (hints === 0) return done;
  const followUp = hintsToFollowUp(hints);
  return format(
    t({
      comment:
        'Two sentences: what applying a template did, then the setup hints left to follow up.',
    })`${done} ${followUp}`,
  );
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
  const name = workspace.name;
  const id = workspace.id;
  const template = request.template;
  try {
    const answer = await client.applyWorkspaceTemplate(workspace.id, applyRequestOf(request));
    const summary = describeApplied(answer);
    return {
      workspaceId: workspace.id,
      applied: true,
      notice: format(
        t({
          comment:
            'Placeholders: the workspace name, its id, the template id, then a summary of what applying it did.',
        })`Workspace "${name}" (${id}) was created and the ${template} template was applied: ${summary}`,
      ),
    };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return {
      workspaceId: workspace.id,
      applied: false,
      notice: format(
        t({
          comment:
            "Placeholders: the workspace name, its id, the template id, then the server's reason, verbatim.",
        })`Workspace "${name}" (${id}) was created, but the server did not apply the ${template} template: ${reason}`,
      ),
    };
  }
}
