/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Click-to-open-file: opening a resolved file link into the Task Details files
 * sidebar (see `specs/Clickable-Identifiers.md`, § "WebUI (Task Details page)").
 *
 * A link target from the executor's source map opens either as a diff (for a
 * session-modified file, via the existing `handleFileClick`/`requestSessionFileDiff`
 * path) or read-only (for an unmodified file, fetched via
 * `GET /sessions/{id}/files/content/*path`). This module owns that decision +
 * the read-only fetch so both the Task Details route and its tests exercise the
 * exact same logic.
 */

import type {
  SessionFileDocument,
  SessionFileMetadata,
  SessionFileQuery,
} from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import type { FilePreviewState } from '@agent-harbor/webui-shared/components/task-details/FileDiff';

/** The subset of the REST client the read-only file open needs. */
export interface FileContentApi {
  getSessionFileMetadata(
    id: string,
    path: string,
    query?: SessionFileQuery,
  ): Promise<SessionFileMetadata>;
  readSessionFile(
    id: string,
    path: string,
    options?: { range?: string; snapshotId?: string },
  ): Promise<SessionFileDocument>;
}

/** An unmodified file opened read-only in the sidebar. */
export interface OpenedReadonlyFile {
  path: string;
  line?: number;
  state: FilePreviewState;
}

/** Dependencies the opener needs from the Task Details route. */
export interface FileLinkOpenerDeps {
  /** Focused session id (or undefined when none). */
  getSessionId: () => string | undefined;
  /** Snapshot id to scope file reads to (time-travel), or undefined for HEAD. */
  getSnapshotId: () => string | undefined;
  /** Whether the target is one of the session's modified files. */
  isModified: (target: LinkTarget) => boolean;
  /** Open the modified file's diff and scroll to it (the `handleFileClick` path). */
  openDiff: (path: string) => void;
  /** Update the read-only opened-file state (or clear with `null`). */
  setReadonly: (value: OpenedReadonlyFile | null) => void;
  /** Turn an API error into a display string. */
  describeError: (error: unknown, fallback: string) => string;
  /** REST client for the file-content reads. */
  api: FileContentApi;
}

/**
 * Load an unmodified file's content and surface it read-only in the sidebar.
 * Exposed for the route and for tests; normally reached via the opener returned
 * by {@link createFileLinkOpener}.
 */
export async function loadReadonlyFile(
  deps: FileLinkOpenerDeps,
  target: LinkTarget,
): Promise<void> {
  const sessionId = deps.getSessionId();
  if (!sessionId) return;
  const path = target.path;
  const line = target.line ?? undefined;
  const withLine = line !== undefined ? { line } : {};

  deps.setReadonly({ path, ...withLine, state: { loading: true } });
  try {
    const snapshotId = deps.getSnapshotId();
    const metadata = await deps.api.getSessionFileMetadata(
      sessionId,
      path,
      snapshotId ? { snapshotId } : undefined,
    );
    const document = await deps.api.readSessionFile(sessionId, path, {
      range: 'bytes=0-65535',
      ...(snapshotId ? { snapshotId } : {}),
    });
    const contentType = document.contentType ?? metadata.contentType;
    const binary = metadata.binary || !contentType?.startsWith('text/');
    const preview: FilePreviewState = {
      loading: false,
      metadata: {
        binary,
        snapshotId: document.snapshotId ?? metadata.snapshot.id,
      },
      bytesLoaded: document.contentLength ?? document.blob.size,
    };
    if (contentType !== undefined) preview.metadata!.contentType = contentType;
    if (metadata.sizeBytes !== undefined) preview.metadata!.sizeBytes = metadata.sizeBytes;
    if (!binary) preview.text = await document.blob.text();
    deps.setReadonly({ path, ...withLine, state: preview });
  } catch (error) {
    deps.setReadonly({
      path,
      ...withLine,
      state: { loading: false, error: deps.describeError(error, format(t`Failed to load file`)) },
    });
  }
}

/**
 * Build the click-to-open handler wired to the activity timeline. Modified
 * files open as a diff; unmodified files open read-only. There is no
 * client-side path detection or per-click resolution round-trip — the target
 * comes straight from the executor's source map.
 */
export function createFileLinkOpener(deps: FileLinkOpenerDeps): (target: LinkTarget) => void {
  return (target: LinkTarget) => {
    if (deps.isModified(target)) {
      deps.setReadonly(null);
      deps.openDiff(target.path);
      return;
    }
    void loadReadonlyFile(deps, target);
  };
}
