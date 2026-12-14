/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure route-breadcrumb helpers for the Task Details page.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

export type TaskDetailsRouteBreadcrumbKind = 'workspace' | 'session' | 'task';

export interface TaskDetailsRouteBreadcrumbLabel {
  kind: TaskDetailsRouteBreadcrumbKind;
  label: string;
}

export interface TaskDetailsRouteBreadcrumbInput {
  taskId: string | null | undefined;
  workspaceName: string | null | undefined;
}

export function compactTaskDetailsOpaqueId(value: string): string {
  const maxLength = 28;
  if (value.length <= maxLength) return value;

  return `${value.slice(0, 12)}...${value.slice(-8)}`;
}

export function buildTaskDetailsSessionOptionLabel(input: {
  role: string | null | undefined;
  id: string;
}): string {
  const compactId = compactTaskDetailsOpaqueId(input.id.trim());
  // The role is the server's word for the session and stays as sent.
  const role = input.role?.trim();
  if (role) return `${role} ${compactId}`;
  return format(
    t({
      comment: 'A session selector entry for a session with no role; compactId is its shortened id',
    })`session ${compactId}`,
  );
}

function buildSessionLabel(taskId: string): string {
  const compact = compactTaskDetailsOpaqueId(taskId);
  if (compact.startsWith('session-') || compact.startsWith('vm-session-')) {
    return compact;
  }
  return `session-${compact}`;
}

/**
 * Builds the compact app-shell breadcrumb labels for Task Details.
 *
 * Local AHR sessions often have no VCS URL, so callers should derive
 * `workspaceName` from the session workspace mount path before calling this
 * helper. Avoiding the generic literal "workspace" keeps the app shell aligned
 * with the in-page SessionBreadcrumbs component and Storybook designs.
 */
export function buildTaskDetailsRouteBreadcrumbLabels(
  input: TaskDetailsRouteBreadcrumbInput,
): TaskDetailsRouteBreadcrumbLabel[] {
  const taskId = input.taskId?.trim();
  if (!taskId) return [];

  const workspaceName =
    input.workspaceName?.trim() ||
    format(t({ ctx: 'workspace', comment: 'The breadcrumb of a workspace with no name' })`Unknown`);
  const compactId = compactTaskDetailsOpaqueId(taskId);
  return [
    { kind: 'workspace', label: workspaceName },
    { kind: 'session', label: buildSessionLabel(taskId) },
    {
      kind: 'task',
      label: format(
        t({ comment: "A task's breadcrumb; compactId is its shortened id" })`Task ${compactId}`,
      ),
    },
  ];
}
