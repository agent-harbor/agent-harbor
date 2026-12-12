/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

export type FileInspectionEmptyState = {
  message: string;
  tone: 'muted' | 'warning';
};

const DEFAULT_EMPTY_MESSAGE = t`No files match the current filters`;
/** Nothing changed at all (no filter hides anything): not a filter's result. */
const NO_FILES_MESSAGE = t`No files changed yet`;
const LOADING_MESSAGE = t`Inspecting session files...`;
const REMOTE_WORKSPACE_PENDING_MESSAGE = t`Workspace inspection will be available when the session workspace is ready.`;

/**
 * What the Modified Files panel says for a session that runs on another machine of the
 * fleet (task label `agentHarbor.server`) when this daemon does not relay its files: a
 * fact about where the files are, not a failure. Formatted in the current locale.
 */
export function fleetFilesUnavailableMessage(): string {
  return format(
    t`The files of a session on another machine are not available through this daemon.`,
  );
}

/**
 * The English source of {@link fleetFilesUnavailableMessage}: what it formats
 * to in `en`. Kept for callers that pin the English wording; the UI shows the
 * formatted message.
 */
export const FLEET_FILES_UNAVAILABLE_MESSAGE =
  'The files of a session on another machine are not available through this daemon.';

/** Whether a session is a fleet session: one the hub runs on another machine. */
export function isFleetSession(labels: Record<string, string> | undefined): boolean {
  return Boolean(labels?.['agentHarbor.server']);
}

/**
 * What the Modified Files panel says when its read failed with `status`: the fleet notice
 * for a 404 on a fleet session (the daemon does not relay the files), else `otherwise`.
 */
export function sessionFilesErrorText(
  status: number | undefined,
  labels: Record<string, string> | undefined,
  otherwise: () => string,
): string {
  return status === 404 && isFleetSession(labels) ? fleetFilesUnavailableMessage() : otherwise();
}

function isRemoteWorkspacePending(error: string): boolean {
  return (
    error.includes('uses remote workspace provider') &&
    error.includes('cannot inspect files or diffs without a live executor route')
  );
}

export function fileInspectionEmptyState(
  error: string | null,
  loading = false,
  /** Whether there are changed files the filters hide; false: none changed at all. */
  filtered = true,
): FileInspectionEmptyState {
  if (!error && loading) {
    return { message: format(LOADING_MESSAGE), tone: 'muted' };
  }

  if (!error) {
    return {
      message: format(filtered ? DEFAULT_EMPTY_MESSAGE : NO_FILES_MESSAGE),
      tone: 'muted',
    };
  }

  if (error === fleetFilesUnavailableMessage()) {
    return { message: error, tone: 'muted' };
  }

  if (isRemoteWorkspacePending(error)) {
    return { message: format(REMOTE_WORKSPACE_PENDING_MESSAGE), tone: 'muted' };
  }

  return { message: error, tone: 'warning' };
}
