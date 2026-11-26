/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Feature Catalog view-model (specs/Feature-Catalog-WebUI.md,
 * specs/Specialized-Spec-Renderers.md § Feature catalog).
 */

import { describe, expect, it } from 'vitest';

import {
  catalogProblems,
  changeSummaryText,
  diffCatalog,
  featureCatalogDir,
  layoutGraph,
  milestoneGroups,
  orderFeatures,
  parseFeatureFile,
  parseFeatureIndex,
  priorityBand,
  catalogReviewMessage,
  priorityGroups,
  stepPriority,
  summarizeChanges,
  upstreamOf,
  downstreamOf,
  featureEditKey,
  readFeatureProperty,
  setFeatureProperty,
  shownFieldValue,
  withFieldEdits,
  type FeatureComment,
  type FeatureEntry,
} from './feature-catalog-vm';

const f = (
  id: string,
  priority: string,
  dependsOn: string[] = [],
  extra: Partial<FeatureEntry> = {},
): FeatureEntry => ({
  id,
  name: id.replace(/-/g, ' '),
  description: '',
  status: 'proposed',
  priority: priority as FeatureEntry['priority'],
  complexity: 'medium',
  dependsOn,
  ...extra,
});

const EXAMPLE = `#+TITLE: Real-Time Collaboration

* Feature
  :PROPERTIES:
  :status: proposed
  :priority: P2
  :complexity: very_high
  :depends_on: user-authentication document-editing websocket-infrastructure
  :milestone: M2
  :estimated_effort: 3-4 weeks
  :END:

Enable multiple users to edit the same document simultaneously with live cursor
tracking, conflict resolution, and presence indicators.

* Acceptance Criteria

- [ ] Two users can open the same document and see each other's edits within 200ms
- [x] Undo/redo operates on the local user's changes only, not on remote edits

* Technical Description

The engine is built on CRDTs.

** Architecture

#+BEGIN_SRC mermaid
graph LR
#+END_SRC

* Notes

- Consider the awareness protocol.
`;

describe('parsing the file format (ah-lib/specs/Feature-Catalog.md)', () => {
  it('reads the spec’s example feature file', () => {
    const e = parseFeatureFile('specs/Collab/features/real-time-collaboration.org', EXAMPLE)!;
    expect(e).toMatchObject({
      id: 'real-time-collaboration',
      name: 'Real-Time Collaboration',
      priority: 'P2',
      complexity: 'very_high',
      dependsOn: ['user-authentication', 'document-editing', 'websocket-infrastructure'],
      milestone: 'M2',
      estimatedEffort: '3-4 weeks',
      acceptanceCriteria: [
        {
          text: "Two users can open the same document and see each other's edits within 200ms",
          done: false,
        },
        {
          text: "Undo/redo operates on the local user's changes only, not on remote edits",
          done: true,
        },
      ],
    });
    expect(e.description).toBe(
      'Enable multiple users to edit the same document simultaneously with live cursor tracking, conflict resolution, and presence indicators.',
    );
    expect(e.technical).toContain('** Architecture');
    expect(e.notes).toBe('- Consider the awareness protocol.');
  });

  it('is no feature without the Feature drawer', () => {
    expect(parseFeatureFile('x/features/a.org', '#+TITLE: A\n* Notes\n')).toBeUndefined();
  });

  it('the catalog directory and the index’s listing', () => {
    expect(featureCatalogDir('specs/Collab/features/a.org')).toBe('specs/Collab/features');
    expect(featureCatalogDir('specs/Collab/a.org')).toBeUndefined();
    expect(
      parseFeatureIndex('| [[file:a.org][a]] | proposed |\n| [[file:b-c.org][b-c]] | approved |'),
    ).toEqual(['a', 'b-c']);
    expect(
      parseFeatureIndex('| Feature | Status |\n|---+---|\n| a | proposed |\n| b | x |'),
    ).toEqual(['a', 'b']);
  });
});

describe('priorities: coarse and fine precision', () => {
  it('coarse groups under the level at or above', () => {
    expect(
      ['P1', 'P2', 'P4', 'P6', 'P9', 'P10'].map(p => priorityBand(p as never, 'coarse')),
    ).toEqual(['P1', 'P1', 'P3', 'P5', 'P7', 'P10']);
    expect(priorityBand('P4', 'fine')).toBe('P4');
  });

  it('steps along the precision’s scale, clamped', () => {
    expect(stepPriority('P5', -1, 'coarse')).toBe('P3');
    expect(stepPriority('P4', 1, 'coarse')).toBe('P5');
    expect(stepPriority('P1', -3, 'fine')).toBe('P1');
    expect(stepPriority('P9', 2, 'fine')).toBe('P10');
    expect(stepPriority('P4', 0, 'coarse')).toBe('P4');
  });
});

describe('ordering (Feature-Catalog-WebUI.md § Sorting Behavior)', () => {
  it('priority groups first, dependency order within each', () => {
    const features = [f('b', 'P1', ['a']), f('a', 'P2'), f('c', 'P5'), f('d', 'P5', ['c'])];
    expect(
      priorityGroups(features, 'coarse').map(g => [g.band, g.features.map(x => x.id)]),
    ).toEqual([
      ['P1', ['a', 'b']],
      ['P5', ['c', 'd']],
    ]);
    expect(orderFeatures(features, 'fine').map(x => x.id)).toEqual(['b', 'a', 'c', 'd']);
  });
});

describe('the dependency graph', () => {
  it('layers by the longest dependency chain', () => {
    const features = [f('a', 'P1'), f('b', 'P1', ['a']), f('c', 'P1', ['a', 'b']), f('d', 'P3')];
    const g = layoutGraph(features);
    expect(g.layers).toEqual([['a', 'd'], ['b'], ['c']]);
    expect(g.edges).toEqual([
      { from: 'a', to: 'b' },
      { from: 'a', to: 'c' },
      { from: 'b', to: 'c' },
    ]);
    expect([...upstreamOf(features, 'c')].sort()).toEqual(['a', 'b']);
    expect([...downstreamOf(features, 'a')].sort()).toEqual(['b', 'c']);
  });

  it('survives a cycle and reports it, with missing dependencies and priority inversions', () => {
    const features = [f('a', 'P1', ['b']), f('b', 'P5', ['a']), f('c', 'P2', ['ghost'])];
    expect(layoutGraph(features).nodes).toHaveLength(3);
    const problems = catalogProblems(features);
    expect(problems).toContainEqual({
      kind: 'missing_dependency',
      feature: 'c',
      dependency: 'ghost',
    });
    expect(problems).toContainEqual({ kind: 'priority_inversion', feature: 'a', dependency: 'b' });
    expect(problems.filter(p => p.kind === 'cycle')).toHaveLength(1);
  });
});

describe('milestones (Feature-Catalog-WebUI.md § Planning Phase Integration)', () => {
  it('groups by milestone in natural order and flags a dependency planned later', () => {
    const features = [
      f('a', 'P1', [], { milestone: 'M10' }),
      f('b', 'P1', ['a'], { milestone: 'M2' }),
      f('c', 'P3', ['d'], { milestone: 'M2' }),
      f('d', 'P3'),
    ];
    const groups = milestoneGroups(features);
    expect(groups.map(g => g.milestone)).toEqual(['M2', 'M10', null]);
    expect(groups[0]!.lateDependencies.get('b')).toEqual([{ dependency: 'a', milestone: 'M10' }]);
    expect(groups[0]!.lateDependencies.get('c')).toEqual([{ dependency: 'd', milestone: null }]);
  });
});

describe('the semantic diff', () => {
  it('added, removed and the fields that moved', () => {
    const before = [f('a', 'P5', ['x']), f('gone', 'P3')];
    const after = [f('a', 'P2', ['x', 'y']), f('new', 'P1')];
    const d = diffCatalog(before, after);
    expect(d.get('new')).toEqual({ kind: 'added' });
    expect(d.get('gone')?.kind).toBe('removed');
    expect(d.get('a')).toEqual({
      kind: 'modified',
      fields: [
        { field: 'priority', before: 'P5', after: 'P2' },
        { field: 'dependsOn', added: ['y'], removed: [] },
      ],
    });
    expect(changeSummaryText(summarizeChanges(d))).toBe(
      '1 added · 1 changed (1 re-prioritised) · 1 removed',
    );
  });

  it('without a before, the changed files are "edited"', () => {
    expect([...diffCatalog(undefined, [f('a', 'P1')], new Set(['a']))]).toEqual([
      ['a', { kind: 'edited' }],
    ]);
  });
});

describe('staged comments go to the Manager as one turn; priorities are not in it (SSR-AREQ16, UIA-AREQ9)', () => {
  it('nothing staged is no turn', () => {
    expect(catalogReviewMessage({ catalogDir: 'd', features: [f('a', 'P5')], comments: [] })).toBe(
      '',
    );
  });

  it('carries comments on a feature, a criterion and a selection, in the AREQ comments’ phrasing', () => {
    const features = [f('a-b', 'P5')];
    const comments: FeatureComment[] = [
      { id: '1', featureId: 'a-b', on: 'feature', quote: null, text: 'Split this in two.' },
      {
        id: '2',
        featureId: 'a-b',
        on: 'criterion',
        quote: 'Loads in 2 s',
        text: 'Say on which device.',
      },
      { id: '3', featureId: 'a-b', on: 'selection', quote: 'live\n cursors', text: 'Why?' },
    ];
    expect(catalogReviewMessage({ catalogDir: 'd', features, comments })).toBe(
      [
        'Review of the feature catalog `d/`:',
        '',
        'Comments:',
        '',
        '- On `a-b` (a b): Split this in two.',
        '- On `a-b` (a b), acceptance criterion "Loads in 2 s": Say on which device.',
        '- On `a-b` (a b), regarding "live cursors": Why?',
      ].join('\n'),
    );
  });
});

const FEATURE_FILE = [
  '#+TITLE: Export Formats',
  '',
  '* Feature',
  '  :PROPERTIES:',
  '  :status:     proposed',
  '  :priority:   P7',
  '  :depends_on: canvas-engine',
  '  :END:',
  '',
  'Export a board as PNG, SVG or PDF.',
  '',
  '* Notes',
  '  :priority: not a drawer property',
  '',
].join('\n');

describe('the structural drawer edit of a UI action (UI-Actions-On-Session-Files.md § The actions)', () => {
  it('reads a property of the Feature drawer, null when absent, undefined without the drawer', () => {
    expect(readFeatureProperty(FEATURE_FILE, 'priority')).toBe('P7');
    expect(readFeatureProperty(FEATURE_FILE, 'STATUS')).toBe('proposed');
    expect(readFeatureProperty(FEATURE_FILE, 'milestone')).toBeNull();
    expect(readFeatureProperty('#+TITLE: x\n\nno drawer\n', 'priority')).toBeUndefined();
  });

  it('replaces one value, keeping the indentation, the spacing and every other byte', () => {
    const edited = setFeatureProperty(FEATURE_FILE, 'priority', 'P5')!;
    expect(edited).toBe(FEATURE_FILE.replace(':priority:   P7', ':priority:   P5'));
    // The Notes section's look-alike line is not the drawer's.
    expect(edited).toContain('  :priority: not a drawer property');
  });

  it('inserts a missing property before :END: and removes one set to null', () => {
    const added = setFeatureProperty(FEATURE_FILE, 'milestone', 'M2')!;
    expect(added).toContain('  :depends_on: canvas-engine\n  :milestone: M2\n  :END:');
    expect(readFeatureProperty(added, 'milestone')).toBe('M2');
    const removed = setFeatureProperty(added, 'milestone', null)!;
    expect(removed).toBe(FEATURE_FILE);
    expect(setFeatureProperty(FEATURE_FILE, 'milestone', null)).toBe(FEATURE_FILE);
  });

  it('refuses a file without a Feature drawer (target_missing)', () => {
    expect(setFeatureProperty('#+TITLE: x\n* Feature\nText first.\n', 'priority', 'P1')).toBe(
      undefined,
    );
    expect(
      setFeatureProperty('* Feature\n  :PROPERTIES:\n  :status: proposed\n', 'priority', 'P1'),
    ).toBe(undefined);
  });
});

describe('the edits shown on the rows (UIA-AREQ10)', () => {
  const edit = (
    state: 'saving' | 'saved' | 'conflict' | 'not_saved' | 'refused',
    current?: string,
  ) => ({
    featureId: 'a',
    field: 'priority' as const,
    from: 'P7',
    to: 'P5',
    state,
    ...(current ? { current } : {}),
  });

  it('shows the new value while saving and saved, the file’s value on a conflict, the written one otherwise', () => {
    expect(shownFieldValue(edit('saving'), 'P7')).toBe('P5');
    expect(shownFieldValue(edit('saved'), 'P7')).toBe('P5');
    expect(shownFieldValue(edit('conflict', 'P4'), 'P7')).toBe('P4');
    expect(shownFieldValue(edit('not_saved'), 'P7')).toBe('P7');
    expect(shownFieldValue(edit('refused'), 'P7')).toBe('P7');
    expect(shownFieldValue(undefined, 'P7')).toBe('P7');
  });

  it('applies priority and status edits to the features the views draw', () => {
    const features = [f('a', 'P7'), f('b', 'P3')];
    const shown = withFieldEdits(features, {
      [featureEditKey('a', 'priority')]: edit('saved'),
      [featureEditKey('b', 'status')]: {
        featureId: 'b',
        field: 'status',
        from: 'proposed',
        to: 'approved',
        state: 'saving',
      },
    });
    expect(shown.map(x => [x.id, x.priority, x.status])).toEqual([
      ['a', 'P5', features[0]!.status],
      ['b', 'P3', 'approved'],
    ]);
    // Untouched features are the same objects.
    expect(withFieldEdits(features, {})[1]).toBe(features[1]);
  });
});
