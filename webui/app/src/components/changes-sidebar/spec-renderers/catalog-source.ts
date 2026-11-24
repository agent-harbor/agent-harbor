/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A loaded catalog document as the Feature Catalog renderer's input: the
 * features now, and what the session changed in them (the semantic diff of
 * the catalog before and after). Pure.
 */

import {
  diffCatalog,
  isFeatureIndex,
  parseFeatureFile,
  type FeatureChange,
  type FeatureEntry,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { LoadedSpecDocument } from './spec-document';

export interface CatalogInput {
  /** The catalog directory (`specs/<Project>/features`). */
  dir: string;
  features: FeatureEntry[];
  changes: Map<string, FeatureChange>;
  /** Per feature id, its file (the Source and Diff views open it). */
  fileOf: Map<string, string>;
  /** The index's text, when read. */
  index?: string;
}

const idOf = (path: string) => path.slice(path.lastIndexOf('/') + 1).replace(/\.org$/, '');

export function catalogInput(loaded: LoadedSpecDocument): CatalogInput {
  const after: FeatureEntry[] = [];
  const before: FeatureEntry[] = [];
  const unknownBase = new Set<string>();
  const fileOf = new Map<string, string>();
  let index: string | undefined;
  for (const file of loaded.files) {
    if (isFeatureIndex(file.path)) {
      if (file.head !== undefined) index = file.head;
      continue;
    }
    fileOf.set(idOf(file.path), file.path);
    const now = file.head !== undefined ? parseFeatureFile(file.path, file.head) : undefined;
    if (now) after.push(now);
    if (file.status === 'added') continue;
    if (!file.baseKnown) {
      // Edited, but the before is unknown: no field-level diff, only "edited".
      if (now) {
        before.push(now);
        unknownBase.add(now.id);
      }
      continue;
    }
    const then = file.base !== undefined ? parseFeatureFile(file.path, file.base) : undefined;
    if (then) before.push(then);
  }
  const changes = diffCatalog(before, after);
  for (const id of unknownBase) changes.set(id, { kind: 'edited' });
  return {
    dir: loaded.doc.key,
    features: after,
    changes,
    fileOf,
    ...(index !== undefined ? { index } : {}),
  };
}
