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
 * - a connected server's `unreviewed_note`, on a daemon's merged inbox: that
 *   hub's Notes page, `<serverOrigin>/notes?note=<note id>`, an absolute URL
 *   ({@link followInboxHref}; § "A fleet's inbox through the local daemon",
 *   "Acting on an item"). The hub asks the user to sign in if it needs to;
 * - any other item without a session (a connected server's note with no
 *   `serverOrigin`; a call's verdict no session raised): the inbox page
 *   focused on it, where its card shows it.
 */
export function inboxItemHref(item: InboxItem, scope: Record<string, string> = {}): string {
  if (item.session) {
    const query = new URLSearchParams(scope).toString();
    return `/tasks/${encodeURIComponent(item.session.id)}${query ? `?${query}` : ''}`;
  }
  if (item.kind === 'unreviewed_note' && item.note) {
    const notePath = `/notes?${new URLSearchParams({ note: item.note.id }).toString()}`;
    if (!item.server) return notePath;
    // The page's scope is this daemon's, not the hub's, so it is not carried.
    if (item.serverOrigin) return `${item.serverOrigin}${notePath}`;
  }
  return inboxPageHref(inboxItemKey(item), scope);
}

/**
 * Follow an href {@link inboxItemHref} built: this app's own path through
 * the router (`route`), and another hub's page, an absolute `http(s)` URL the
 * router cannot open, as a document load (`load`, by default
 * `window.location.assign`).
 */
export function followInboxHref(
  href: string,
  route: (path: string) => void,
  load: (url: string) => void = url => window.location.assign(url),
): void {
  if (/^https?:\/\//i.test(href)) load(href);
  else route(href);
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
