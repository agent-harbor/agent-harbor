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
  /** The session no longer holds this handle (SH-AREQ5). */
  superseded?: boolean | undefined;
}

export interface SessionHandleDisplay {
  /** The text to draw, character for character as the server sent it. */
  text: string;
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
  return { text: handle.display, superseded: handle.superseded === true };
}
