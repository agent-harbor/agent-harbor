/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export type FileInspectionEmptyState = {
  message: string;
  tone: 'muted' | 'warning';
};

const DEFAULT_EMPTY_MESSAGE = 'No files match the current filters';
/** Nothing changed at all (no filter hides anything): not a filter's result. */
const NO_FILES_MESSAGE = 'No files changed yet';
const LOADING_MESSAGE = 'Inspecting session files...';
const REMOTE_WORKSPACE_PENDING_MESSAGE =
  'Workspace inspection will be available when the session workspace is ready.';

/**
 * What the Modified Files panel says for a session that runs on another machine of the
 * fleet (task label `agentHarbor.server`) when this daemon does not relay its files: a
 * fact about where the files are, not a failure.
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
  return status === 404 && isFleetSession(labels) ? FLEET_FILES_UNAVAILABLE_MESSAGE : otherwise();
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
    return { message: LOADING_MESSAGE, tone: 'muted' };
  }

  if (!error) {
    return { message: filtered ? DEFAULT_EMPTY_MESSAGE : NO_FILES_MESSAGE, tone: 'muted' };
  }

  if (error === FLEET_FILES_UNAVAILABLE_MESSAGE) {
    return { message: error, tone: 'muted' };
  }

  if (isRemoteWorkspacePending(error)) {
    return { message: REMOTE_WORKSPACE_PENDING_MESSAGE, tone: 'muted' };
  }

  return { message: error, tone: 'warning' };
}
