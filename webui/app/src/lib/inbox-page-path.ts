/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox's paths: the inbox page (`/inbox`, WINBOX-AREQ1) with its focused
 * item, and the scope a page keeps (`org_id`, `project_id`) when it links on.
 */

import { currentRequestScope } from '../state/live-store';

/** The page's request scope as its URL spells it (`org_id`, `project_id`). */
export function requestScopeQuery(): Record<string, string> {
  const scope = currentRequestScope();
  return {
    ...(scope.tenantId ? { org_id: scope.tenantId } : {}),
    ...(scope.projectId ? { project_id: scope.projectId } : {}),
  };
}

/** The inbox page's path, with the item focused (a session id) and the scope's query. */
export function inboxPageHref(item?: string, scope: Record<string, string> = {}): string {
  const query = new URLSearchParams({ ...scope, ...(item ? { item } : {}) }).toString();
  return `/inbox${query ? `?${query}` : ''}`;
}
