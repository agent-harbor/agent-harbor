/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox's paths: the inbox page (`/inbox`, WINBOX-AREQ1) with its focused
 * item, and the scope a page keeps (`org_id`, `project_id`) when it links on.
 */

import type { InboxItem } from '@agent-harbor/rest-client';
import { inboxItemKey } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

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

/**
 * The page an inbox item opens (Prev / Next, a card's link), with the scope's
 * query where the page keeps one:
 *
 * - a session's item: its session's task page, `/tasks/<session id>`;
 * - an `unreviewed_note` of this hub: the Notes page focused on the note,
 *   `/notes?note=<note id>` (specs/Inbox-Prioritization.md § Inbox Items,
 *   "Only the user acts on it");
 * - any other item without a session (a connected server's note, whose hub
 *   this page cannot open; a call's verdict no session raised): the inbox
 *   page focused on it, where its card shows it.
 */
export function inboxItemHref(item: InboxItem, scope: Record<string, string> = {}): string {
  if (item.session) {
    const query = new URLSearchParams(scope).toString();
    return `/tasks/${encodeURIComponent(item.session.id)}${query ? `?${query}` : ''}`;
  }
  if (item.kind === 'unreviewed_note' && item.note && !item.server) {
    return `/notes?${new URLSearchParams({ note: item.note.id }).toString()}`;
  }
  return inboxPageHref(inboxItemKey(item), scope);
}

/**
 * The inbox key ({@link inboxItemKey}) of the note the Notes page focuses,
 * `note:<id>`, so the note's item is the one on screen; `null` on any other
 * page, or on the Notes page with no note focused. (A task page reports the
 * session it focuses itself: its route may name a task.)
 */
export function inboxNoteKeyOfPage(pathname: string, search: string): string | null {
  if (pathname.replace(/\/+$/, '') !== '/notes') return null;
  const note = new URLSearchParams(search).get('note');
  return note ? `note:${note}` : null;
}
