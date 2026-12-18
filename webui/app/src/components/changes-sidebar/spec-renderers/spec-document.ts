/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Specs tab's data path for one document (specs/Specialized-Spec-Renderers.md
 * SSR-AREQ6): the file as the session has it now through the session file
 * route (`GET /api/v1/sessions/{id}/files/content/*path`, the reader the
 * Tests tab reads milestones files with), and the file before the session's
 * change from the review record's patch. A feature catalog also reads the
 * files it did not change, found through its `Feature-Index.org`.
 */

import {
  FEATURE_INDEX_NAME,
  parseFeatureIndex,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { ChangeStatus, FileChange } from '../changes-api';
import { addedFileFromPatch, deletedFileFromPatch, reversePatch } from './patch';
import type { SpecDocument } from './spec-kinds';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** Reads one file of a session's workspace as text. */
export type SpecFileRead = (sessionId: string, path: string) => Promise<string>;

export interface LoadedSpecFile {
  path: string;
  /** `unchanged`: a catalog file the session did not touch, read for context. */
  status: ChangeStatus | 'unchanged';
  /** The file now; absent for a deleted file or one that could not be read. */
  head?: string;
  /** The file before the change; absent for an added file or when unknown. */
  base?: string;
  /** Whether `base` is the real before (false: the patch was missing or did not apply). */
  baseKnown: boolean;
  patch?: string;
}

export interface LoadedSpecDocument {
  doc: SpecDocument;
  files: LoadedSpecFile[];
  /** Files that could not be read, with why (shown, never silently dropped). */
  errors: { path: string; message: string }[];
}

async function loadChanged(
  file: FileChange,
  sessionId: string | undefined,
  read: SpecFileRead | undefined,
): Promise<LoadedSpecFile> {
  const patch = file.patch;
  const base: LoadedSpecFile = {
    path: file.path,
    status: file.status,
    baseKnown: false,
    ...(patch ? { patch } : {}),
  };
  if (file.status === 'deleted') {
    const before = deletedFileFromPatch(patch);
    return before !== undefined ? { ...base, base: before, baseKnown: true } : base;
  }
  let head: string | undefined;
  if (read && sessionId) head = await read(sessionId, file.path);
  if (file.status === 'added') {
    head ??= addedFileFromPatch(patch);
    if (head === undefined) throw new Error(format(t`not readable and the record has no patch`));
    return { ...base, head, baseKnown: true };
  }
  if (head === undefined) throw new Error(format(t`the session file route is not available`));

  const before = patch ? reversePatch(head, patch) : undefined;
  return before !== undefined
    ? { ...base, head, base: before, baseKnown: true }
    : { ...base, head };
}

/**
 * Load a document's files. Each changed file is read once; a catalog then
 * reads its index (changed or not) and every feature file the index lists
 * that the session did not change. A failed read becomes an entry of
 * `errors`; the rest still renders.
 */
export async function loadSpecDocument(input: {
  doc: SpecDocument;
  sessionId: string | undefined;
  read: SpecFileRead | undefined;
}): Promise<LoadedSpecDocument> {
  const { doc, sessionId, read } = input;
  const errors: LoadedSpecDocument['errors'] = [];
  const settle = async (path: string, load: () => Promise<LoadedSpecFile>) => {
    try {
      return await load();
    } catch (e) {
      errors.push({ path, message: e instanceof Error ? e.message : String(e) });
      return undefined;
    }
  };
  const changed = (
    await Promise.all(doc.files.map(f => settle(f.path, () => loadChanged(f, sessionId, read))))
  ).filter((f): f is LoadedSpecFile => f !== undefined);
  if (doc.kind !== 'feature-catalog' || !read || !sessionId) {
    return { doc, files: changed, errors };
  }
  const indexPath = `${doc.key}/${FEATURE_INDEX_NAME}`;
  const known = new Set(doc.files.map(f => f.path));
  let index = changed.find(f => f.path === indexPath);
  if (!index && !known.has(indexPath)) {
    index = await read(sessionId, indexPath).then(
      head => ({
        path: indexPath,
        status: 'unchanged' as const,
        head,
        base: head,
        baseKnown: true,
      }),
      () => undefined,
    );
  }
  const listed = index?.head ? parseFeatureIndex(index.head) : [];
  const unchanged = await Promise.all(
    listed
      .map(id => `${doc.key}/${id}.org`)
      .filter(path => !known.has(path))
      .map(path =>
        settle(path, async () => {
          const head = await read(sessionId, path);
          return { path, status: 'unchanged' as const, head, base: head, baseKnown: true };
        }),
      ),
  );
  return {
    doc,
    files: [
      ...changed,
      ...(index && !known.has(indexPath) ? [index] : []),
      ...unchanged.filter((f): f is LoadedSpecFile => f !== undefined),
    ],
    errors,
  };
}
