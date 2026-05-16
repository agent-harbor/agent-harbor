/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export interface ShareTaskSession {
  id: string;
  branchId?: string;
}

export interface ShareTaskGroup {
  taskId: string;
  rootSessionId: string;
  sessions: ShareTaskSession[];
}

export interface ShareTaskRequest {
  identifier: string;
  scope: 'branch';
  ttl: string;
}

export function branchIdForShareTask(group: ShareTaskGroup): string | undefined {
  return (
    group.sessions.find(session => session.id === group.rootSessionId)?.branchId ??
    group.sessions.find(session => session.branchId !== undefined)?.branchId
  );
}

export function createShareTaskRequest(
  group: ShareTaskGroup,
  ttl = '24h',
): ShareTaskRequest | undefined {
  const branchId = branchIdForShareTask(group);
  if (branchId === undefined) {
    return undefined;
  }
  return {
    identifier: branchId,
    scope: 'branch',
    ttl,
  };
}
