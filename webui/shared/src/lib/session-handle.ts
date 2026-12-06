// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * How the WebUI shows a session's handle (WSID-AREQ1 in specs/WebUI-PRD.md;
 * SH-AREQ6 in specs/Session-Handles.md).
 *
 * The page never builds a handle. The server sends `handle` on the session
 * record as `{ scope, qualifier, name, display }`, where `display` is
 * `<qualifier>:<name>` and a child session's name is already its parent's name
 * followed by `.<suffix>`. This module only decides what to show: `display`,
 * exactly as sent, or nothing. A session without a handle (an older server, a
 * session written before handles existed) shows no handle and no placeholder,
 * and never falls back to its raw id.
 */

/** The wire shape of `handle` that the display needs. */
export interface SessionHandleLike {
  display: string;
  /** The name part (`<name>` of `<qualifier>:<name>`); older servers may omit it. */
  name?: string | undefined;
  /** The scope's qualifier (the host, in a home fleet); older servers may omit it. */
  qualifier?: string | undefined;
  /** The session no longer holds this handle (SH-AREQ5). */
  superseded?: boolean | undefined;
}

export interface SessionHandleDisplay {
  /** The text to draw, character for character as the server sent it. */
  text: string;
  /**
   * The name part, which the narrow sidebar shows (the fleet's tmux window
   * name; operator, 2026-11-30). The wire's `name`, else `text` after its
   * first `:`, else all of `text`.
   */
  name: string;
  /** The qualifier (the host, in a home fleet): the wire's, else `text` before its first `:`. */
  qualifier: string;
  /** True when the session no longer holds the handle, so it is drawn as a past name. */
  superseded: boolean;
}

/**
 * The handle to show for a session record, or `undefined` when there is none.
 * An empty or whitespace-only `display` counts as none: it would draw an empty
 * chip.
 */
export function sessionHandleDisplay(
  session: { handle?: SessionHandleLike | null | undefined } | null | undefined,
): SessionHandleDisplay | undefined {
  const handle = session?.handle;
  if (!handle || typeof handle.display !== 'string' || handle.display.trim() === '') {
    return undefined;
  }
  const colon = handle.display.indexOf(':');
  const name =
    typeof handle.name === 'string' && handle.name !== ''
      ? handle.name
      : colon >= 0
        ? handle.display.slice(colon + 1)
        : handle.display;
  const qualifier =
    typeof handle.qualifier === 'string'
      ? handle.qualifier
      : colon >= 0
        ? handle.display.slice(0, colon)
        : '';
  return { text: handle.display, name, qualifier, superseded: handle.superseded === true };
}

/**
 * The title a session is named by (SH-AREQ6, operator 2026-11-30): its handle
 * when it holds one, else `fallback` (today's title: the description, else the
 * derived title). `form` picks the full `host:name` (cards, the task page
 * header, the inbox) or the name part alone (the narrow sidebar). A superseded
 * handle is not the session's name any more, so it does not title it.
 */
export function sessionNameTitle(
  handle: SessionHandleDisplay | undefined,
  fallback: string,
  form: 'full' | 'name',
): string {
  if (!handle || handle.superseded) return fallback;
  return form === 'full' ? handle.text : handle.name;
}
