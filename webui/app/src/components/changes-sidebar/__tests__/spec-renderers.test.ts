/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * specs/Specialized-Spec-Renderers.md: kind detection (SSR-AREQ1), documents
 * (SSR-AREQ2), the registry's fallback (SSR-AREQ3), the data path and the
 * before-from-patch (SSR-AREQ6, SSR-AREQ7), and the renderers' inputs.
 */

import { describe, expect, it, vi } from 'vitest';
import { parseFeatureFile } from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { FileChange } from '../changes-api';
import { catalogInput } from '../spec-renderers/catalog-source';
import {
  CATALOG_DIR,
  MILESTONES_PATH,
  OVERVIEW_PATH,
  unifiedPatch,
  whiteboardChangedFiles,
  whiteboardFiles,
  whiteboardHeads,
} from '../spec-renderers/fixtures/whiteboard-session';
import { milestonesInput, parseMilestonePlan } from '../spec-renderers/milestones-source';
import { addedFileFromPatch, deletedFileFromPatch, reversePatch } from '../spec-renderers/patch';
import { hasSpecializedRenderer, rendererFor } from '../spec-renderers/registry';
import { loadSpecDocument } from '../spec-renderers/spec-document';
import {
  detectSpecKind,
  documentFileSummary,
  hasMilestonesMarkers,
  specDocuments,
} from '../spec-renderers/spec-kinds';

const change = (
  path: string,
  status: FileChange['status'] = 'modified',
  patch?: string,
): FileChange => ({
  path,
  status,
  category: 'spec',
  wide_blast_radius: false,
  ...(patch ? { patch } : {}),
});

const changedFiles = (): FileChange[] =>
  whiteboardChangedFiles().map(f => change(f.path, f.status, f.patch));

describe('SSR-AREQ1: a file’s kind comes from the format specs’ path conventions and markers', () => {
  it('a .org under features/ is a feature catalog file, the index included', () => {
    expect(detectSpecKind('specs/Whiteboard/features/canvas-engine.org')).toBe('feature-catalog');
    expect(detectSpecKind('specs/Whiteboard/features/Feature-Index.org')).toBe('feature-catalog');
  });

  it('a path match without the format’s markers falls back to the plain org view', () => {
    expect(detectSpecKind('specs/X/features/notes.org', '#+TITLE: Notes\n\n* Ideas\n')).toBe('org');
    const feature = whiteboardHeads()[`${CATALOG_DIR}/canvas-engine.org`]!;
    expect(detectSpecKind(`${CATALOG_DIR}/canvas-engine.org`, feature)).toBe('feature-catalog');
  });

  it('.milestones.org and .plan.org are milestones files; an org file elsewhere is one by its markers', () => {
    expect(detectSpecKind('milestones/Whiteboard.milestones.org')).toBe('milestones');
    expect(detectSpecKind('milestones/Home.plan.org')).toBe('milestones');
    const plan = whiteboardHeads()[MILESTONES_PATH]!;
    expect(hasMilestonesMarkers(plan)).toBe(true);
    expect(detectSpecKind('specs/Legacy-Status.org', plan)).toBe('milestones');
    expect(detectSpecKind('specs/Legacy-Status.org', '#+TITLE: x\n* Notes\n')).toBe('org');
  });

  it('everything else is the plain view by extension', () => {
    expect(detectSpecKind('specs/WebUI-PRD.md')).toBe('markdown');
    expect(detectSpecKind('specs/schema.toml')).toBe('text');
    expect(hasSpecializedRenderer('markdown')).toBe(false);
    expect(rendererFor('markdown').label).toBe('Markdown');
    expect(rendererFor('feature-catalog').label).toBe('Feature catalog');
    expect(rendererFor('milestones').label).toBe('Milestones');
  });
});

describe('SSR-AREQ2: the Specs tab lists documents', () => {
  it('a catalog’s changed files are one document; the specialized documents come first', () => {
    const docs = specDocuments([change(OVERVIEW_PATH, 'added'), ...changedFiles()]);
    expect(docs.map(d => [d.key, d.kind])).toEqual([
      [CATALOG_DIR, 'feature-catalog'],
      [MILESTONES_PATH, 'milestones'],
      [OVERVIEW_PATH, 'markdown'],
    ]);
    const catalog = docs[0]!;
    expect(catalog.files.map(f => f.path).sort()).toContain(`${CATALOG_DIR}/Feature-Index.org`);
    expect(documentFileSummary(catalog)).toBe('7 files changed: 3 added, 3 modified, 1 deleted');
  });
});

describe('SSR-AREQ7: the file before the change is the head with the patch undone', () => {
  it('reverses a modified file’s patch exactly', () => {
    for (const f of whiteboardFiles().filter(x => x.before && x.after && x.before !== x.after)) {
      const patch = unifiedPatch(f.path, f.before, f.after);
      expect(reversePatch(f.after!, patch)).toBe(f.before);
    }
  });

  it('reads an added file whole from its patch, and a deleted one', () => {
    const added = '#+TITLE: A\n\n* Feature\n';
    expect(addedFileFromPatch(unifiedPatch('a.org', undefined, added))).toBe(added.trimEnd());
    expect(deletedFileFromPatch(unifiedPatch('a.org', added, undefined))).toBe(added.trimEnd());
  });

  it('a patch that does not apply to the head gives no before (never a wrong one)', () => {
    const patch = unifiedPatch('x', 'a\nb\nc\n', 'a\nB\nc\n');
    expect(reversePatch('a\nZ\nc\n', patch)).toBeUndefined();
  });
});

describe('SSR-AREQ6: a document is read through the session file route', () => {
  it('reads the changed files and the catalog files the index lists, once each', async () => {
    const heads = whiteboardHeads();
    const read = vi.fn((_id: string, path: string) =>
      heads[path] !== undefined ? Promise.resolve(heads[path]!) : Promise.reject(new Error('404')),
    );
    const doc = specDocuments(changedFiles())[0]!;
    const loaded = await loadSpecDocument({ doc, sessionId: 's1', read });
    const paths = loaded.files.map(f => f.path);
    // 12 feature files now + the index; the deleted file is in the record, not on disk.
    expect(paths).toContain(`${CATALOG_DIR}/plugin-api.org`);
    expect(loaded.files.find(f => f.path.endsWith('plugin-api.org'))?.status).toBe('unchanged');
    expect(new Set(read.mock.calls.map(c => c[1])).size).toBe(read.mock.calls.length);
    expect(read).not.toHaveBeenCalledWith('s1', `${CATALOG_DIR}/templates-gallery.org`);
    expect(loaded.errors).toEqual([]);
  });

  it('without the route, an added file still renders from its patch; a modified one is an error', async () => {
    const doc = specDocuments(changedFiles())[0]!;
    const loaded = await loadSpecDocument({ doc, sessionId: 's1', read: undefined });
    expect(loaded.files.find(f => f.path.endsWith('offline-mode.org'))?.head).toContain(
      'Offline Mode',
    );
    expect(loaded.errors.map(e => e.path)).toContain(`${CATALOG_DIR}/real-time-collaboration.org`);
  });
});

describe('the Feature Catalog renderer’s input: the semantic diff of the catalog', () => {
  it('names what the session did per feature', async () => {
    const heads = whiteboardHeads();
    const doc = specDocuments(changedFiles())[0]!;
    const loaded = await loadSpecDocument({
      doc,
      sessionId: 's1',
      read: (_id, path) => Promise.resolve(heads[path]!),
    });
    const input = catalogInput(loaded);
    expect(input.features).toHaveLength(13);
    const kinds = Object.fromEntries([...input.changes].map(([id, c]) => [id, c.kind]));
    expect(kinds).toEqual({
      'real-time-collaboration': 'modified',
      'export-formats': 'modified',
      'comments-and-mentions': 'added',
      'version-history': 'added',
      'offline-mode': 'added',
      'templates-gallery': 'removed',
    });
    const collab = input.changes.get('real-time-collaboration');
    expect(collab?.kind === 'modified' && collab.fields.map(f => f.field)).toEqual([
      'priority',
      'dependsOn',
      'acceptanceCriteria',
    ]);
    expect(input.fileOf.get('canvas-engine')).toBe(`${CATALOG_DIR}/canvas-engine.org`);
  });

  it('a modified file whose patch does not apply is marked edited, without fields', async () => {
    const heads = { ...whiteboardHeads() };
    heads[`${CATALOG_DIR}/export-formats.org`] += '\n* Notes\n\n- moved on\n';
    const doc = specDocuments(changedFiles())[0]!;
    const loaded = await loadSpecDocument({
      doc,
      sessionId: 's1',
      read: (_id, path) => Promise.resolve(heads[path]!),
    });
    // The extra lines sit after the hunk, so the patch still applies: still "modified".
    expect(catalogInput(loaded).changes.get('export-formats')?.kind).toBe('modified');
    heads[`${CATALOG_DIR}/export-formats.org`] = heads[
      `${CATALOG_DIR}/export-formats.org`
    ]!.replace(':priority: P7', ':priority: P6');
    const again = await loadSpecDocument({
      doc,
      sessionId: 's1',
      read: (_id, path) => Promise.resolve(heads[path]!),
    });
    expect(catalogInput(again).changes.get('export-formats')).toEqual({ kind: 'edited' });
  });

  it('parses the file format’s fields', () => {
    const f = parseFeatureFile(
      `${CATALOG_DIR}/real-time-collaboration.org`,
      whiteboardHeads()[`${CATALOG_DIR}/real-time-collaboration.org`]!,
    )!;
    expect(f).toMatchObject({
      id: 'real-time-collaboration',
      name: 'Real-Time Collaboration',
      status: 'proposed',
      origin: 'developer',
      priority: 'P2',
      complexity: 'very_high',
      milestone: 'M3',
      estimatedEffort: '3-4 weeks',
      reportedBy: ['claude', 'codex', 'gemini', 'grok'],
    });
    expect(f.acceptanceCriteria).toHaveLength(7);
    expect(f.description).toMatch(/^Several people edit the same board/);
    expect(f.technical).toContain('** Trade-offs');
    expect(f.relatedSpecs).toContain('Collaboration Engine');
  });
});

describe('the Milestones renderer’s input', () => {
  it('parses the plan and what the session changed per milestone', async () => {
    const plan = parseMilestonePlan(whiteboardHeads()[MILESTONES_PATH]!);
    expect(plan.currentMilestone).toBe('M2');
    expect(plan.milestones.map(m => [m.id, m.status])).toEqual([
      ['M1', 'completed'],
      ['M2', 'planned'],
      ['M3', 'planned'],
      ['M4', 'planned'],
    ]);
    const doc = specDocuments(changedFiles()).find(d => d.kind === 'milestones')!;
    const heads = whiteboardHeads();
    const loaded = await loadSpecDocument({
      doc,
      sessionId: 's1',
      read: (_id, path) => Promise.resolve(heads[path]!),
    });
    const input = milestonesInput(loaded)!;
    expect(Object.fromEntries(input.changes)).toEqual({
      M1: { kind: 'modified', details: ['in progress → completed', '1 deliverable done'] },
      M2: { kind: 'modified', details: ['1 deliverable added'] },
      M4: { kind: 'added' },
    });
  });
});
