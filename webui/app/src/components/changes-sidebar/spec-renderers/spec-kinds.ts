/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Which kind of spec document a changed file is, and how the Specs tab groups
 * changed files into documents (specs/Specialized-Spec-Renderers.md SSR-AREQ1,
 * SSR-AREQ2). Detection uses only what the format specs define: the path
 * convention first, then the file format's markers; nothing is guessed from
 * prose. Pure.
 */

import {
  featureCatalogDir,
  hasFeatureMarkers,
  isFeatureIndex,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { FileChange } from '../changes-api';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

/**
 * The document kinds. `feature-catalog` and `milestones` have specialized
 * renderers; `markdown`, `org` and `text` are the fallback (the plain view).
 */
export type SpecKind = 'feature-catalog' | 'milestones' | 'markdown' | 'org' | 'text';

export const SPECIALIZED_KINDS: readonly SpecKind[] = ['feature-catalog', 'milestones'];

/** A milestone heading of the milestones format (`** M3: Name`, `** FM16: …`). */
const MILESTONE_HEADING = /^\*\*\s+(?:(?:TODO|DONE|DOING|WAITING)\s+)?[A-Za-z][\w.-]*\d[\w.-]*:\s/m;

/** The milestones format's markers: a `* Milestones` section holding `** <ID>: <Name>` headings. */
export function hasMilestonesMarkers(text: string): boolean {
  const at = text.search(/^\*\s+Milestones\s*$/m);
  return at >= 0 && MILESTONE_HEADING.test(text.slice(at));
}

/**
 * The kind of one file: by path (ah-lib/specs/Feature-Catalog.md: a `.org`
 * under a `features/` directory; ah-lib/specs/Milestones-Files.md:
 * `.milestones.org`, `.plan.org`), then by content when it is known — a
 * path match whose content lacks the format's markers falls back to the
 * plain view, and an org file elsewhere with the milestones markers (the
 * legacy `specs/` location) is still a milestones file.
 */
export function detectSpecKind(path: string, text?: string): SpecKind {
  const lower = path.toLowerCase();
  if (featureCatalogDir(path) !== undefined) {
    if (text === undefined || isFeatureIndex(path) || hasFeatureMarkers(text)) {
      return 'feature-catalog';
    }
    return 'org';
  }
  if (lower.endsWith('.milestones.org') || lower.endsWith('.plan.org')) {
    return text === undefined || hasMilestonesMarkers(text) ? 'milestones' : 'org';
  }
  if (lower.endsWith('.org')) {
    return text !== undefined && hasMilestonesMarkers(text) ? 'milestones' : 'org';
  }
  if (/\.(md|markdown|mdx)$/.test(lower)) return 'markdown';
  return 'text';
}

/**
 * One document of the Specs tab: a single file, or — for a feature catalog —
 * the catalog directory, whose changed files are its feature files and index.
 */
export interface SpecDocument {
  /** The file path, or the catalog directory. */
  key: string;
  kind: SpecKind;
  /** The changed files the document is made of. */
  files: FileChange[];
}

/**
 * The documents of a list of changed spec files: a catalog's files collapse
 * into one document per catalog directory (it is one catalog however many of
 * its files changed); every other file is its own document. Order: the
 * specialized documents first (catalogs, then milestones), then the files in
 * their record order.
 */
export function specDocuments(files: readonly FileChange[]): SpecDocument[] {
  const docs: SpecDocument[] = [];
  const byKey = new Map<string, SpecDocument>();
  for (const file of files) {
    const dir = featureCatalogDir(file.path);
    const key = dir ?? file.path;
    const existing = byKey.get(key);
    if (existing) {
      if (!existing.files.some(f => f.path === file.path)) existing.files.push(file);
      continue;
    }
    const doc: SpecDocument = {
      key,
      kind: dir !== undefined ? 'feature-catalog' : detectSpecKind(file.path),
      files: [file],
    };
    byKey.set(key, doc);
    docs.push(doc);
  }
  const rank = (d: SpecDocument) => {
    const i = SPECIALIZED_KINDS.indexOf(d.kind);
    return i < 0 ? SPECIALIZED_KINDS.length : i;
  };
  return docs
    .map((d, i) => ({ d, i }))
    .sort((a, b) => rank(a.d) - rank(b.d) || a.i - b.i)
    .map(x => x.d);
}

/** A catalog document's one-line summary from its files alone (before anything is read). */
export function documentFileSummary(doc: SpecDocument): string {
  const tally = (s: FileChange['status']) => doc.files.filter(f => f.status === s).length;
  const added = tally('added');
  const modified = tally('modified');
  const deleted = tally('deleted');
  const parts = [
    added ? format(t({ comment: 'added: a number of files' })`${added} added`) : '',
    modified ? format(t({ comment: 'modified: a number of files' })`${modified} modified`) : '',
    deleted ? format(t({ comment: 'deleted: a number of files' })`${deleted} deleted`) : '',
  ].filter(Boolean);
  const count = doc.files.length;
  if (parts.length === 0) {
    return format(tn('{$count} file changed', '{$count} files changed', { count }));
  }
  const details = parts.join(', ');
  return format(
    tn(
      '{$count} file changed: {$details}',
      '{$count} files changed: {$details}',
      {
        count,
        details,
      },
      { comment: 'details: how many were added, modified and deleted' },
    ),
  );
}
