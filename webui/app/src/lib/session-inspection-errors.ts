/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export type FileInspectionEmptyState = {
  message: string;
  tone: 'muted' | 'warning';
};

const DEFAULT_EMPTY_MESSAGE = 'No files match the current filters';
const LOADING_MESSAGE = 'Inspecting session files...';
const REMOTE_WORKSPACE_PENDING_MESSAGE =
  'Workspace inspection will be available when the session workspace is ready.';

function isRemoteWorkspacePending(error: string): boolean {
  return (
    error.includes('uses remote workspace provider') &&
    error.includes('cannot inspect files or diffs without a live executor route')
  );
}

export function fileInspectionEmptyState(
  error: string | null,
  loading = false,
): FileInspectionEmptyState {
  if (!error && loading) {
    return { message: LOADING_MESSAGE, tone: 'muted' };
  }

  if (!error) {
    return { message: DEFAULT_EMPTY_MESSAGE, tone: 'muted' };
  }

  if (isRemoteWorkspacePending(error)) {
    return { message: REMOTE_WORKSPACE_PENDING_MESSAGE, tone: 'muted' };
  }

  return { message: error, tone: 'warning' };
}
