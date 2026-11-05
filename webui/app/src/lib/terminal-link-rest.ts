/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The REST calls behind the terminal links (specs/WebUI-Terminal-Links.md
 * TLINK-AREQ2), shaped for {@link TerminalLinkResolverDeps}.
 *
 * The one rule here is telling an answer from a failure: a `404` means "the
 * hub does not know this session" or "the workspace has no such file", which
 * the resolver caches as a "no"; anything else (a network error, a `5xx`, a
 * refused step-up) is a failure, thrown so the resolver asks again later.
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

/** The resolver's network dependencies, answered by `api`. */
export function terminalLinkLookups(
  api: TerminalLinkApi,
): Pick<TerminalLinkResolverDeps, 'lookupSession' | 'resolvePath' | 'fileExists'> {
  return {
    async lookupSession(id) {
      try {
        const session = await api.getSession(id);
        if (!session.id) return null;
        const label = session.description?.trim();
        return { id: session.id, ...(label ? { label } : {}) };
      } catch (error) {
        if (isNotFound(error)) return null;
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
        return metadata != null;
      } catch (error) {
        if (isNotFound(error)) return false;
        throw error;
      }
    },
  };
}
