/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The REST calls behind the terminal links (specs/WebUI-Terminal-Links.md
 * TLINK-AREQ2), shaped for {@link TerminalLinkResolverDeps}.
 *
 * The one rule here is telling an answer from a failure: a `404` means "the
 * hub does not know this session" or "the workspace has no such file", and a
 * `409` that a handle is claimed by two live sessions (TLINK-AREQ9); the
 * resolver caches either as a "no". Anything else (a network error, a `5xx`, a
 * refused step-up) is a failure, thrown so the resolver asks again later.
 *
 * `fileExists` reads `GET /sessions/{id}/files/{path}`, which the hub relays to a
 * direct session's machine but which answers only for a file the session
 * changed: an unchanged file is a 404 there. So where it is the only check (a
 * session whose workspace is withheld) only changed files link, until
 * `resolve-path` is relayed too
 * (issues/2026-11-05-resolve-path-indexes-the-hub-for-a-direct-session).
 */

import { ApiClientError } from '@agent-harbor/rest-client';
import type {
  ResolvePathRequest,
  ResolvePathResponse,
  Session,
  SessionFileMetadata,
  SessionFileQuery,
} from '@agent-harbor/rest-client';
import { normalizeLinkTarget } from '@agent-harbor/webui-shared/lib/linkify';

import type { TerminalLinkResolverDeps } from './terminal-smart-links';

/** The subset of the REST client the terminal links use. */
export interface TerminalLinkApi {
  getSession(id: string): Promise<Session>;
  resolveSessionPath(id: string, request: ResolvePathRequest): Promise<ResolvePathResponse>;
  getSessionFileMetadata(
    id: string,
    path: string,
    query?: SessionFileQuery,
  ): Promise<SessionFileMetadata>;
}

function isNotFound(error: unknown): boolean {
  return error instanceof ApiClientError && error.status === 404;
}

function isAmbiguousHandle(error: unknown): boolean {
  return error instanceof ApiClientError && error.status === 409;
}

/** The resolver's network dependencies, answered by `api`. */
export function terminalLinkLookups(
  api: TerminalLinkApi,
): Pick<TerminalLinkResolverDeps, 'lookupSession' | 'resolvePath' | 'fileExists'> {
  return {
    async lookupSession(id) {
      try {
        // A handle (`<host>:<name>`) goes in the path as a segment, so its
        // `:` and `@` are percent-encoded; a UUID is unchanged by it.
        const session = await api.getSession(encodeURIComponent(id));
        if (!session.id) return null;
        const label = session.description?.trim();
        const handle = session.handle?.display?.trim();
        return { id: session.id, ...(label ? { label } : {}), ...(handle ? { handle } : {}) };
      } catch (error) {
        // `409 ambiguous_session_reference`: two live sessions answer to the
        // handle, so it names neither (TLINK-AREQ9); an answer, like `404`.
        if (isNotFound(error) || isAmbiguousHandle(error)) return null;
        throw error;
      }
    },
    async resolvePath(sessionId, request) {
      const response = await api.resolveSessionPath(sessionId, {
        token: request.token,
        ...(request.line !== undefined ? { line: request.line } : {}),
        ...(request.col !== undefined ? { col: request.col } : {}),
        ...(request.atSnapshot ? { at_snapshot: request.atSnapshot } : {}),
      });
      return (response?.candidates ?? []).map(normalizeLinkTarget);
    },
    async fileExists(sessionId, path, snapshotId) {
      try {
        const metadata = await api.getSessionFileMetadata(
          sessionId,
          path,
          snapshotId ? { snapshotId } : undefined,
        );
        // The route describes a file the session changed; a file it deleted
        // no longer exists, so there is nothing to open.
        return metadata != null && metadata.status !== 'deleted';
      } catch (error) {
        if (isNotFound(error)) return false;
        throw error;
      }
    },
  };
}
