/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session directory the terminal links resolve against
 * (specs/WebUI-Terminal-Links.md § "Session directory", TLINK-AREQ2).
 *
 * One store for the whole app, like the sidebar's list (TDP-AREQ14): a
 * navigation from one task page to another keeps what was read. The
 * directory is read from the hub's session list the first time a terminal
 * asks for a session token, and again only on a miss, at most once per
 * {@link DIRECTORY_REFRESH_INTERVAL_MS}, so hovering over git hashes cannot
 * turn into a stream of list reads. Concurrent requests share one read, and a
 * failed read keeps the last good directory.
 */

import type { Session } from '@agent-harbor/rest-client';
import {
  SessionLinkDirectory,
  type SessionDirectoryEntry,
} from '@agent-harbor/webui-shared/lib/session-link-directory';

/** The least time between two reads of the session list. */
export const DIRECTORY_REFRESH_INTERVAL_MS = 30_000;

export interface SessionLinkDirectoryStoreDeps {
  /** Reads the hub's session list (`GET /api/v1/sessions`). */
  listSessions: () => Promise<Session[]>;
  /** Milliseconds now; injectable for tests. */
  now?: () => number;
}

export interface SessionLinkDirectoryStore {
  /** The directory last read, if any read has succeeded. */
  current(): SessionLinkDirectory | undefined;
  /** Reads the list unless one was read recently; resolves to the directory to use. */
  refresh(): Promise<SessionLinkDirectory | undefined>;
}

/** The directory entry of one listed session: its id, label, host and handle. */
export function directoryEntryOf(session: Session): SessionDirectoryEntry {
  const entry: SessionDirectoryEntry = { id: session.id };
  const label = session.description?.trim();
  if (label) entry.label = label;
  const host = session.workspace?.host?.trim();
  if (host) entry.host = host;
  // A handle that moved to another session (Session-Handles.md SH-AREQ5) is
  // kept, flagged: it reaches the holder, and the description of a session
  // that had a handle is never its `<host>:<label>` spelling.
  const handle = session.handle?.display?.trim();
  if (handle) {
    entry.handle = handle;
    if (session.handle?.superseded) entry.handleSuperseded = true;
  }
  return entry;
}

export function createSessionLinkDirectoryStore(
  deps: SessionLinkDirectoryStoreDeps,
): SessionLinkDirectoryStore {
  const now = deps.now ?? (() => Date.now());
  let directory: SessionLinkDirectory | undefined;
  let lastReadAt: number | undefined;
  let inFlight: Promise<SessionLinkDirectory | undefined> | undefined;

  return {
    current: () => directory,
    refresh() {
      if (inFlight) return inFlight;
      if (lastReadAt !== undefined && now() - lastReadAt < DIRECTORY_REFRESH_INTERVAL_MS) {
        return Promise.resolve(directory);
      }
      lastReadAt = now();
      inFlight = deps
        .listSessions()
        .then(
          sessions => {
            directory = new SessionLinkDirectory(sessions.map(directoryEntryOf));
            return directory;
          },
          // A failed read keeps what was read before.
          () => directory,
        )
        .finally(() => {
          inFlight = undefined;
        });
      return inFlight;
    },
  };
}
