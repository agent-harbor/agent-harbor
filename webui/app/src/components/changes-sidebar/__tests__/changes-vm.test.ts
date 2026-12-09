/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { Areq, BranchChanges, ChangeGroup, FileChange, ReviewRecord } from '../changes-api';
import { emptyReviewRecord } from '../changes-api';
import {
  ageInStage,
  areqsInScope,
  chooseInitialTab,
  filesForTab,
  managerCommentText,
  patchLineCounts,
  reflowParagraphs,
  scopeGroups,
  sidebarTabs,
  splitAreqs,
  undeliveredGroups,
} from '../changes-vm';

function areq(id: string, stage: Areq['stage'], extra: Partial<Areq> = {}): Areq {
  return {
    key: `agent-harbor:${id}`,
    id,
    repo: 'agent-harbor',
    specPath: 'specs/X.md',
    title: id,
    text: `text of ${id}`,
    stage,
    stageSince: '2026-11-15T00:00:00Z',
    stuck: false,
    milestones: [],
    sessions: [],
    ...extra,
  };
}

function file(path: string, category: FileChange['category'], wide = false): FileChange {
  return { path, status: 'modified', category, wide_blast_radius: wide };
}

function record(parts: Partial<ReviewRecord>): ReviewRecord {
  return { ...emptyReviewRecord(), ...parts };
}

function branch(
  name: string,
  rec: ReviewRecord,
  extra: Partial<BranchChanges> = {},
): BranchChanges {
  return {
    repo: 'agent-harbor',
    branch: name,
    stage: 'working',
    record: rec,
    byMilestone: [],
    byCommit: [],
    ...extra,
  };
}

describe('sidebarTabs', () => {
  it('orders AReqs, Specs, Implementation Details, Tests, Code (operator, 2026-11-19)', () => {
    const tabs = sidebarTabs({ keepImplementationDetails: true });
    expect(tabs.map(t => t.id)).toEqual(['areqs', 'spec', 'implementation', 'tests', 'code']);
    expect(tabs.map(t => t.label)).toEqual([
      'Requirements',
      'Specs',
      'Implementation Details',
      'Tests',
      'Code',
    ]);
  });

  it('drops Implementation Details when the operator answers Q13 that way', () => {
    expect(sidebarTabs({ keepImplementationDetails: false }).map(t => t.id)).toEqual([
      'areqs',
      'spec',
      'tests',
      'code',
    ]);
  });
});

describe('splitAreqs', () => {
  it('puts every proposed AREQ in needs-approval and approved-but-undelivered ones in the inventory', () => {
    const all = [
      areq('A-AREQ1', 'proposed'),
      areq('A-AREQ2', 'approved'),
      areq('A-AREQ3', 'planned'),
      areq('A-AREQ4', 'shipped'),
      areq('A-AREQ5', 'rejected'),
      areq('A-AREQ6', 'withdrawn'),
      areq('A-AREQ7', 'superseded'),
      areq('A-AREQ8', 'merged_into_agents'),
    ];
    const { needsApproval, undelivered } = splitAreqs(all);
    expect(needsApproval.map(a => a.id)).toEqual(['A-AREQ1']);
    expect(undelivered.map(a => a.id)).toEqual(['A-AREQ2', 'A-AREQ3', 'A-AREQ8']);
  });
});

describe('undeliveredGroups', () => {
  const items = [
    areq('A-AREQ3', 'planned', { initiative: 'Manager UX' }),
    areq('A-AREQ2', 'approved', { initiative: 'Manager UX' }),
    areq('A-AREQ9', 'approved'),
    areq('A-AREQ8', 'merged_into_agents', { initiative: 'Ledger' }),
  ];

  it('groups by lifecycle stage in lifecycle order', () => {
    expect(undeliveredGroups(items, 'stage').map(g => [g.key, g.items.length])).toEqual([
      ['approved', 2],
      ['planned', 1],
      ['merged_into_agents', 1],
    ]);
  });

  it('reads activeBranch, falling back to initiative', () => {
    const grouped = undeliveredGroups(
      [
        areq('A-AREQ1', 'approved', { activeBranch: 'branch:x' }),
        areq('A-AREQ2', 'approved', { initiative: 'old' }),
      ],
      'initiative',
    );
    expect(grouped.map(g => g.key).sort()).toEqual(['branch:x', 'old']);
  });

  it('groups by initiative, with a catch-all last', () => {
    expect(undeliveredGroups(items, 'initiative').map(g => [g.key, g.items.length])).toEqual([
      ['Ledger', 1],
      ['Manager UX', 2],
      ['', 1],
    ]);
  });
});

describe('areqsInScope', () => {
  it('joins the scope’s AREQ changes to the ledger, keeping the change kind', () => {
    const rec = record({
      areq_changes: [
        { id: 'A-AREQ1', path: 'specs/X.md', change: 'added' },
        { id: 'A-AREQ77', path: 'specs/Y.md', change: 'removed' },
      ],
    });
    const scoped = areqsInScope(rec, [areq('A-AREQ1', 'proposed')]);
    expect(scoped.map(s => [s.id, s.change, s.areq?.stage ?? null])).toEqual([
      ['A-AREQ1', 'added', 'proposed'],
      ['A-AREQ77', 'removed', null],
    ]);
  });
});

describe('scopeGroups (RS-AREQ10)', () => {
  const milestoneGroup: ChangeGroup = {
    key: 'FM16',
    label: 'The changes sidebar',
    kind: 'milestone',
    record: record({ spec_files: [file('specs/a.md', 'spec')] }),
  };
  const commitGroup: ChangeGroup = {
    key: 'abc1234',
    label: 'feat: tabs',
    kind: 'commit',
    record: record({ test_files: [file('t.spec.ts', 'test')] }),
  };

  it('manager scope: one group per active branch, every branch present', () => {
    const groups = scopeGroups(
      {
        kind: 'manager',
        branches: [
          branch('ux-home', record({ spec_files: [file('s.md', 'spec')] }), { stage: 'working' }),
          branch('ux-ledger', record({}), { stage: 'landing', sessionAlias: 'ledger' }),
        ],
      },
      'milestone',
    );
    expect(groups.map(g => g.key)).toEqual(['ux-home', 'ux-ledger']);
    expect(groups[1]?.subtitle).toContain('ledger');
    expect(groups[1]?.stageLabel).toBe('landing');
  });

  it('branch scope groups per milestone by default and per commit on request', () => {
    const b = branch('ux-changes', record({}), {
      byMilestone: [milestoneGroup],
      byCommit: [commitGroup],
    });
    expect(scopeGroups({ kind: 'branch', branch: b }, 'milestone').map(g => g.key)).toEqual([
      'FM16',
    ]);
    expect(scopeGroups({ kind: 'branch', branch: b }, 'commit').map(g => g.key)).toEqual([
      'abc1234',
    ]);
  });

  it('branch scope with no grouping data shows the branch as one group', () => {
    const b = branch('ux-changes', record({ spec_files: [file('s.md', 'spec')] }));
    const groups = scopeGroups({ kind: 'branch', branch: b }, 'milestone');
    expect(groups.map(g => g.key)).toEqual(['ux-changes']);
  });
});

describe('filesForTab', () => {
  const rec = record({
    wide_blast_radius: [file('specs/Big.md', 'spec', true)],
    spec_files: [file('specs/Big.md', 'spec', true), file('specs/Small.md', 'spec')],
    test_files: [file('a.test.ts', 'test')],
    implementation_files: [file('a.ts', 'implementation')],
    other_files: [file('README.md', 'other')],
  });

  it('maps each tab to its list; Code shows every changed file', () => {
    expect(filesForTab(rec, 'spec').map(f => f.path)).toEqual(['specs/Big.md', 'specs/Small.md']);
    expect(filesForTab(rec, 'tests').map(f => f.path)).toEqual(['a.test.ts']);
    expect(filesForTab(rec, 'implementation').map(f => f.path)).toEqual(['a.ts']);
    expect(
      filesForTab(rec, 'code')
        .map(f => f.path)
        .sort(),
    ).toEqual(['README.md', 'a.test.ts', 'a.ts', 'specs/Big.md', 'specs/Small.md'].sort());
  });
});

describe('chooseInitialTab (RS-AREQ13)', () => {
  const none = { needsApproval: 0, groups: [] as ReturnType<typeof scopeGroups> };

  it('opens the AREQs tab when something needs approval', () => {
    expect(chooseInitialTab({ ...none, needsApproval: 2 })).toBe('areqs');
  });

  it('otherwise the first tab with content', () => {
    const groups = scopeGroups(
      { kind: 'branch', branch: branch('b', record({ test_files: [file('t.ts', 'test')] })) },
      'milestone',
    );
    expect(chooseInitialTab({ needsApproval: 0, groups })).toBe('tests');
  });

  it('falls back to AREQs when there is nothing at all', () => {
    expect(chooseInitialTab(none)).toBe('areqs');
  });

  it("falls back to the page's own Code view when it has one", () => {
    expect(chooseInitialTab({ ...none, fallback: 'code' })).toBe('code');
    expect(chooseInitialTab({ ...none, needsApproval: 1, fallback: 'code' })).toBe('areqs');
  });
});

describe('ageInStage', () => {
  it('prints days, hours or minutes', () => {
    const now = Date.parse('2026-11-18T12:00:00Z');
    expect(ageInStage('2026-11-15T12:00:00Z', now)).toBe('3d');
    expect(ageInStage('2026-11-18T09:00:00Z', now)).toBe('3h');
    expect(ageInStage('2026-11-18T11:45:00Z', now)).toBe('15m');
    expect(ageInStage('not a date', now)).toBe('');
  });
});

describe('AREQ card text', () => {
  it("undoes the spec file's hard line breaks inside a paragraph", () => {
    const text =
      'A plan that cites an approved AREQ\nand waits on an approval\nis raised.\n\nSecond\nparagraph.';
    expect(reflowParagraphs(text)).toEqual([
      'A plan that cites an approved AREQ and waits on an approval is raised.',
      'Second paragraph.',
    ]);
  });

  it('keeps list items, their continuation lines and code fences', () => {
    const text = 'Intro:\n- one\n  continued\n- two\n\n```\na\n  b\n```';
    expect(reflowParagraphs(text)).toEqual([
      'Intro:',
      '- one continued',
      '- two',
      '```\na\n  b\n```',
    ]);
  });
});

describe('managerCommentText', () => {
  it('names the AREQ and the field, quotes the selection, then the comment', () => {
    expect(
      managerCommentText({
        target: {
          kind: 'areq',
          key: 'agent-harbor:FM-AREQ905@areq/add-fm-areq905',
          title: 'X',
          field: 'text',
        },
        quote: 'three days',
        comment: 'One day.',
      }),
    ).toBe(
      'Comment on AREQ agent-harbor:FM-AREQ905@areq/add-fm-areq905 ("X"), its text:\n\n> three days\n\nOne day.',
    );
  });

  it('names the file, the lines and the branch of a diff range', () => {
    const text = managerCommentText({
      target: { kind: 'diff', path: 'src/a.ts', lines: { from: 3, to: 5 }, branch: 'ux-changes' },
      quote: 'a\nb',
      comment: 'Why?',
    });
    expect(text).toBe('Comment on src/a.ts, lines 3–5 on branch ux-changes:\n\n> a\n> b\n\nWhy?');
  });
});

describe('patchLineCounts', () => {
  it('counts added and removed lines, not the file headers', () => {
    expect(patchLineCounts('--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-a\n+b\n+c\n d')).toEqual({
      added: 2,
      removed: 1,
    });
  });
});
