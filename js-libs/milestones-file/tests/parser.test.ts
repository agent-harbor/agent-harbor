/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the milestone file parser.
 */

import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import {
  parseStatusFile,
  parseStatusFileFromPath,
  getCurrentMilestone,
  getNextMilestone,
  findFirstIncompleteMilestone,
  isMilestoneIncomplete,
  areAllDeliverablesCompleted,
  areAllTestsPassing,
  isMilestoneReady,
} from '../src/parser.js';
import type { StatusFile, Milestone } from '../src/types.js';

describe('parseStatusFile', () => {
  it('parses a basic status file', () => {
    const content = `#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Implement feature X
  :last_updated: 2026-01-20
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a test project
  :related_specs: [[file:spec.md][Spec]]
  :END:

  This is the introduction.

* Milestones

** M0: Initial Setup
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Create project structure
    - [ ] Add configuration

*** Verification
    - test_name: test_setup
      file: tests/setup.test.ts
      description: Verifies initial setup
      status: passing
`;

    const result = parseStatusFile(content);

    expect(result.title).toBe('Test Status');
    expect(result.document.nextSteps).toBe('Implement feature X');
    expect(result.document.lastUpdated).toBe('2026-01-20');
    expect(result.document.currentMilestone).toBe('M0');

    expect(result.introduction.initiativeGoals).toBe('Build a test project');
    expect(result.introduction.relatedSpecs).toEqual(['spec.md']);
    expect(result.introduction.content).toBe('This is the introduction.');

    expect(result.milestones).toHaveLength(1);
    expect(result.milestones[0]?.id).toBe('M0');
    expect(result.milestones[0]?.name).toBe('Initial Setup');
    expect(result.milestones[0]?.status).toBe('in_progress');

    expect(result.milestones[0]?.deliverables).toHaveLength(2);
    expect(result.milestones[0]?.deliverables[0]?.description).toBe('Create project structure');
    expect(result.milestones[0]?.deliverables[0]?.completed).toBe(true);
    expect(result.milestones[0]?.deliverables[1]?.description).toBe('Add configuration');
    expect(result.milestones[0]?.deliverables[1]?.completed).toBe(false);

    expect(result.milestones[0]?.verification).toHaveLength(1);
    expect(result.milestones[0]?.verification[0]?.testName).toBe('test_setup');
    expect(result.milestones[0]?.verification[0]?.file).toBe('tests/setup.test.ts');
    expect(result.milestones[0]?.verification[0]?.status).toBe('passing');
  });

  it('parses multiple milestones', () => {
    const content = `#+TITLE: Multi-Milestone Test

* Document
  :PROPERTIES:
  :next_steps: Continue work
  :last_updated: 2026-01-20
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test multiple milestones
  :related_specs:
  :END:

* Milestones

** M0: First Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] First deliverable

*** Verification
    - test_name: test_first
      description: First test
      status: passing

** M1: Second Milestone
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Second deliverable

*** Verification
    - test_name: test_second
      description: Second test
      status: pending

** M2: Third Milestone
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Third deliverable

*** Verification
    - test_name: test_third
      description: Third test
      status: pending
`;

    const result = parseStatusFile(content);

    expect(result.milestones).toHaveLength(3);
    expect(result.milestones[0]?.id).toBe('M0');
    expect(result.milestones[0]?.status).toBe('completed');
    expect(result.milestones[1]?.id).toBe('M1');
    expect(result.milestones[1]?.status).toBe('in_progress');
    expect(result.milestones[2]?.id).toBe('M2');
    expect(result.milestones[2]?.status).toBe('planned');
  });

  it('parses optional sections', () => {
    const content = `#+TITLE: Full Status File

* Document
  :PROPERTIES:
  :next_steps: Finish implementation
  :last_updated: 2026-01-20
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Complete test
  :related_specs:
  :END:

* Milestones

** M0: Main Milestone
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Main deliverable

*** Verification
    - test_name: test_main
      description: Main test
      status: passing

*** Implementation Details
    This section contains implementation details.
    Multiple lines are supported.

*** Key Source Files
    - src/main.ts - Main entry point
    - src/utils.ts - Utility functions

*** Outstanding Tasks
    - [ ] Add error handling
    - [ ] Improve performance

* References
  - [[file:ref1.md][Reference 1]]
  - [[file:ref2.md][Reference 2]]
`;

    const result = parseStatusFile(content);

    expect(result.milestones[0]?.implementationDetails).toContain('implementation details');
    expect(result.milestones[0]?.keySourceFiles).toHaveLength(2);
    expect(result.milestones[0]?.keySourceFiles[0]?.path).toBe('src/main.ts');
    expect(result.milestones[0]?.keySourceFiles[0]?.description).toBe('Main entry point');
    expect(result.milestones[0]?.outstandingTasks).toHaveLength(2);
    expect(result.milestones[0]?.outstandingTasks[0]).toBe('Add error handling');

    expect(result.references).toHaveLength(2);
    expect(result.references).toContain('ref1.md');
    expect(result.references).toContain('ref2.md');
  });

  it('parses split milestone detail pages with suffix milestone ids', () => {
    const content = `#+TITLE: M8B Detail

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M8B
  :milestone_index: ../../GRIP-Implementation.milestones.org
  :END:

* Milestone Content

** M8B: Typed IR Bridge
   :PROPERTIES:
   :status: planned
   :depends_on: M8
   :END:

*** Deliverables
    - [ ] Build bridge

*** Verification
    - test_name: bridge_test
      description: Verifies bridge
      status: pending
`;

    const result = parseStatusFile(content);

    expect(result.document.currentMilestone).toBe('M8B');
    expect(result.milestones).toHaveLength(1);
    expect(result.milestones[0]?.id).toBe('M8B');
    expect(result.milestones[0]?.dependsOn).toBe('M8');
    expect(result.milestones[0]?.deliverables[0]?.description).toBe('Build bridge');
  });

  it('parses PREFIX-<digits> milestone ids (Milestones-Files.md "Milestone ID Format")', () => {
    const ids = ['DEL-4', 'CXP-EVM-6', 'YH-3a', 'M-S0L-12', 'P0-M1', 'IP-M1', 'M0b', 'F.13'];
    const milestones = ids
      .map(
        id => `** ${id}: Milestone ${id}
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Work

*** Verification
    - test_name: t
      description: d
      status: pending
`,
      )
      .join('\n');
    // `9: ...` has a numeric core with no prefix: a heading, not a milestone.
    const content = `#+TITLE: Prefix ids

* Document
  :PROPERTIES:
  :current_milestone: DEL-4
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: exercise the milestone ID grammar
  :related_specs:
  :END:

* Milestones

${milestones}
** 9: Not a milestone
`;

    const result = parseStatusFile(content);

    expect(result.document.currentMilestone).toBe('DEL-4');
    expect(result.milestones.map(m => m.id)).toEqual(ids);
  });

  it('resolves milestone wiki roots through the ordered milestone index', async () => {
    const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'milestones-file-wiki-'));
    const detailDir = path.join(tempDir, 'milestones');
    await fs.mkdir(detailDir);

    await fs.writeFile(
      path.join(detailDir, 'M8.milestones.org'),
      `#+TITLE: M8

* Split Milestone Page

* Milestone Content

** M8: Base
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Base deliverable

*** Verification
    - test_name: base_test
      description: Base test
      status: passing
`,
      'utf-8',
    );
    await fs.writeFile(
      path.join(detailDir, 'M8B.milestones.org'),
      `#+TITLE: M8B

* Split Milestone Page

* Milestone Content

** M8B: Bridge
   :PROPERTIES:
   :status: planned
   :depends_on: M8
   :END:

*** Deliverables
    - [ ] Bridge deliverable

*** Verification
    - test_name: bridge_test
      description: Bridge test
      status: pending
`,
      'utf-8',
    );

    const rootPath = path.join(tempDir, 'GRIP-Implementation.milestones.org');
    await fs.writeFile(
      rootPath,
      `#+TITLE: Wiki Root

* Document
  :PROPERTIES:
  :next_steps: Continue
  :last_updated: 2026-06-29
  :current_milestone: M8
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test wiki root
  :related_specs:
  :END:

* Milestone Index

  | Milestone | Title  | Group | Status    | Depends on | Page                                    |
  |-----------+--------+-------+-----------+------------+-----------------------------------------|
  | M8        | Base   | Core  | completed |            | [[file:milestones/M8.milestones.org][M8]]   |
  | M8B       | Bridge | Core  | planned   | M8         | [[file:milestones/M8B.milestones.org][M8B]] |
`,
      'utf-8',
    );

    const result = await parseStatusFileFromPath(rootPath);

    expect(result.wiki?.rootPath).toBe(rootPath);
    expect(result.milestones.map(m => m.id)).toEqual(['M8', 'M8B']);
    expect(result.milestones[1]?.name).toBe('Bridge');
    expect(result.milestones[1]?.dependsOn).toBe('M8');
    expect(result.milestones[1]?.deliverables[0]?.description).toBe('Bridge deliverable');
  });

  it('resolves milestone wiki roots through grouped milestone tables', async () => {
    const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'milestones-file-groups-'));
    const detailDir = path.join(tempDir, 'milestones');
    await fs.mkdir(detailDir);

    await fs.writeFile(
      path.join(detailDir, 'M0.milestones.org'),
      `#+TITLE: M0

* Split Milestone Page

* Milestone Content

** M0: Bootstrap
   :PROPERTIES:
   :status: in_progress
   :depends_on:
   :END:

*** Deliverables
    - [ ] Bootstrap deliverable

*** Verification
    - test_name: bootstrap_test
      description: Bootstrap test
      status: pending
`,
      'utf-8',
    );
    await fs.writeFile(
      path.join(detailDir, 'M1.milestones.org'),
      `#+TITLE: M1

* Split Milestone Page

* Milestone Content

** M1: Compiler Identity
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Identity deliverable

*** Verification
    - test_name: identity_test
      description: Identity test
      status: pending
`,
      'utf-8',
    );

    const rootPath = path.join(tempDir, 'GRIP-Implementation.milestones.org');
    await fs.writeFile(
      rootPath,
      `#+TITLE: Wiki Root

* Document
  :PROPERTIES:
  :next_steps: Continue
  :last_updated: 2026-06-30
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test grouped wiki root
  :related_specs:
  :END:

* Milestone Groups
** Foundation
   | Milestone | Status | Depends on | Page |
   |-----------+--------+------------+------|
   | M0 | in_progress | None | [[file:milestones/M0.milestones.org][M0: Bootstrap]] |

** Compiler
   | Notes | Owner |
   |-------+-------|
   | prose | docs  |

   | Milestone | Page |
   |-----------+------|
   | M1 | [[file:milestones/M1.milestones.org][M1: Compiler Identity]] |
`,
      'utf-8',
    );

    const result = await parseStatusFileFromPath(rootPath);

    expect(result.wiki?.rootKind).toBe('file');
    expect(result.wiki?.entries.map(entry => entry.id)).toEqual(['M0', 'M1']);
    expect(result.milestones.map(milestone => milestone.id)).toEqual(['M0', 'M1']);
    expect(result.milestones[0]?.name).toBe('Bootstrap');
    expect(result.milestones[1]?.name).toBe('Compiler Identity');
    expect(result.milestones[1]?.dependsOn).toBe('M0');
    expect(result.milestones[1]?.deliverables[0]?.description).toBe('Identity deliverable');
  });

  it('parses split-only milestone directories by page order metadata', async () => {
    const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'milestones-file-directory-'));
    const detailDir = path.join(tempDir, 'implementation');
    await fs.mkdir(detailDir);

    await fs.writeFile(
      path.join(detailDir, 'M8B.milestones.org'),
      `#+TITLE: M8B

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M8B
  :milestone_order: 2
  :milestone_group: Core
  :END:

* Milestone Content

** M8B: Bridge
   :PROPERTIES:
   :status: planned
   :depends_on: M8
   :END:

*** Deliverables
    - [ ] Bridge deliverable

*** Verification
    - test_name: bridge_test
      description: Bridge test
      status: pending
`,
      'utf-8',
    );
    await fs.writeFile(
      path.join(detailDir, 'M8.milestones.org'),
      `#+TITLE: M8

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M8
  :milestone_order: 1
  :milestone_group: Core
  :END:

* Milestone Content

** M8: Base
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Base deliverable

*** Verification
    - test_name: base_test
      description: Base test
      status: passing
`,
      'utf-8',
    );

    const result = await parseStatusFileFromPath(detailDir);

    expect(result.wiki?.rootKind).toBe('directory');
    expect(result.milestones.map(m => m.id)).toEqual(['M8', 'M8B']);
    expect(result.document.currentMilestone).toBe('M8');
    expect(result.milestones[1]?.dependsOn).toBe('M8');
  });

  it('complexity_property_parsed: :complexity: round-trips and is absent-tolerant', () => {
    const content = `#+TITLE: Complexity Test

* Document
  :PROPERTIES:
  :next_steps: test complexity
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Verify :complexity: parsing
  :related_specs:
  :END:

* Milestones

** M1: With Complexity
   :PROPERTIES:
   :status: planned
   :complexity: large
   :END:

*** Deliverables
    - [ ] Something

*** Verification
    - test_name: test_complexity
      description: Complexity parses
      status: pending

** M2: Medium Complexity
   :PROPERTIES:
   :status: planned
   :complexity: medium
   :END:

*** Deliverables
    - [ ] Something else

*** Verification
    - test_name: test_medium
      description: Medium complexity
      status: pending

** M3: No Complexity Property
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Another thing

*** Verification
    - test_name: test_none
      description: No complexity set
      status: pending
`;

    const result = parseStatusFile(content);

    expect(result.milestones).toHaveLength(3);

    // :complexity: large is parsed and exposed
    expect(result.milestones[0]?.id).toBe('M1');
    expect(result.milestones[0]?.complexity).toBe('large');

    // :complexity: medium is parsed and exposed
    expect(result.milestones[1]?.id).toBe('M2');
    expect(result.milestones[1]?.complexity).toBe('medium');

    // absent :complexity: yields undefined (absent-tolerant)
    expect(result.milestones[2]?.id).toBe('M3');
    expect(result.milestones[2]?.complexity).toBeUndefined();
  });
});

describe('milestone utilities', () => {
  const createTestStatusFile = (): StatusFile => ({
    title: 'Test',
    document: {
      nextSteps: 'Continue',
      lastUpdated: '2026-01-20',
      currentMilestone: 'M1',
    },
    introduction: {
      initiativeGoals: 'Test',
      relatedSpecs: [],
      content: '',
    },
    milestones: [
      {
        id: 'M0',
        name: 'First',
        status: 'completed',
        deliverables: [{ description: 'D1', completed: true }],
        verification: [{ testName: 't1', description: 'd', status: 'passing' }],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      },
      {
        id: 'M1',
        name: 'Second',
        status: 'in_progress',
        deliverables: [
          { description: 'D2', completed: true },
          { description: 'D3', completed: false },
        ],
        verification: [
          { testName: 't2', description: 'd', status: 'passing' },
          { testName: 't3', description: 'd', status: 'failing' },
        ],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      },
      {
        id: 'M2',
        name: 'Third',
        status: 'planned',
        deliverables: [{ description: 'D4', completed: false }],
        verification: [{ testName: 't4', description: 'd', status: 'pending' }],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      },
    ],
  });

  describe('getCurrentMilestone', () => {
    it('returns the current milestone', () => {
      const statusFile = createTestStatusFile();
      const current = getCurrentMilestone(statusFile);

      expect(current?.id).toBe('M1');
      expect(current?.name).toBe('Second');
    });

    it('returns undefined if current milestone not found', () => {
      const statusFile = createTestStatusFile();
      statusFile.document.currentMilestone = 'M99';
      const current = getCurrentMilestone(statusFile);

      expect(current).toBeUndefined();
    });
  });

  describe('getNextMilestone', () => {
    it('returns the next milestone', () => {
      const statusFile = createTestStatusFile();
      const next = getNextMilestone(statusFile);

      expect(next?.id).toBe('M2');
      expect(next?.name).toBe('Third');
    });

    it('returns undefined at last milestone', () => {
      const statusFile = createTestStatusFile();
      statusFile.document.currentMilestone = 'M2';
      const next = getNextMilestone(statusFile);

      expect(next).toBeUndefined();
    });
  });

  describe('isMilestoneIncomplete', () => {
    it('treats planned/in_progress/partially_completed/empty as incomplete', () => {
      const sf = createTestStatusFile();
      const byId = (id: string) => sf.milestones.find(m => m.id === id)!;
      expect(isMilestoneIncomplete(byId('M1'))).toBe(true); // in_progress
      expect(isMilestoneIncomplete(byId('M2'))).toBe(true); // planned
    });

    it('treats completed as not incomplete', () => {
      const sf = createTestStatusFile();
      const m0 = sf.milestones.find(m => m.id === 'M0')!; // completed
      expect(isMilestoneIncomplete(m0)).toBe(false);
    });

    // `superseded` names a retired product path: the work will never be done
    // because a later plan replaced it. It is terminal, exactly like
    // `completed`/`blocked` — see `ah-lib/specs/Milestones-Files.md`
    // §"Terminal statuses". If it ever leaked into the incomplete set, default
    // work selection would dispatch an agent to build a product path the
    // project deliberately abandoned, so pin it here rather than relying on
    // the status merely being absent from a list.
    it.each(['superseded', 'blocked', 'completed', 'done'] as const)(
      'treats the terminal status %s as not incomplete',
      status => {
        const sf = createTestStatusFile();
        const m = sf.milestones.find(x => x.id === 'M1')!;
        m.status = status;
        expect(isMilestoneIncomplete(m)).toBe(false);
      },
    );

    // The companion property: a superseded milestone must never be what
    // `findFirstIncompleteMilestone` hands back, even when it sorts first.
    it('never selects a superseded milestone as the next work item', () => {
      const sf = createTestStatusFile();
      sf.milestones[0].status = 'superseded'; // M0
      sf.milestones[1].status = 'superseded'; // M1
      const first = findFirstIncompleteMilestone(sf);
      expect(first?.id).toBe('M2');
    });
  });

  describe('findFirstIncompleteMilestone', () => {
    it('skips completed milestones and returns the first incomplete one', () => {
      // M0 completed, M1 in_progress -> should return M1 even though the
      // document pointer names M1 already; the key case is a stale pointer.
      const sf = createTestStatusFile();
      const first = findFirstIncompleteMilestone(sf);
      expect(first?.id).toBe('M1');
    });

    it('returns the first incomplete even when the pointer names a completed milestone', () => {
      // Regression for the loop-driver defect: :current_milestone: points at a
      // COMPLETED milestone (M0). Selection must skip to the first incomplete.
      const sf = createTestStatusFile();
      sf.document.currentMilestone = 'M0'; // completed, stale pointer
      // Mark M1 completed too so the first incomplete is M2.
      sf.milestones[1].status = 'completed';
      const first = findFirstIncompleteMilestone(sf);
      expect(first?.id).toBe('M2');
    });

    it('returns undefined when every milestone is completed', () => {
      const sf = createTestStatusFile();
      for (const m of sf.milestones) m.status = 'completed';
      expect(findFirstIncompleteMilestone(sf)).toBeUndefined();
    });
  });

  describe('areAllDeliverablesCompleted', () => {
    it('returns true when all deliverables are completed', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [
          { description: 'D1', completed: true },
          { description: 'D2', completed: true },
        ],
        verification: [],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(areAllDeliverablesCompleted(milestone)).toBe(true);
    });

    it('returns false when some deliverables are incomplete', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [
          { description: 'D1', completed: true },
          { description: 'D2', completed: false },
        ],
        verification: [],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(areAllDeliverablesCompleted(milestone)).toBe(false);
    });
  });

  describe('areAllTestsPassing', () => {
    it('returns true when all tests are passing', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [],
        verification: [
          { testName: 't1', description: 'd', status: 'passing' },
          { testName: 't2', description: 'd', status: 'passing' },
        ],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(areAllTestsPassing(milestone)).toBe(true);
    });

    it('returns false when some tests are not passing', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [],
        verification: [
          { testName: 't1', description: 'd', status: 'passing' },
          { testName: 't2', description: 'd', status: 'failing' },
        ],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(areAllTestsPassing(milestone)).toBe(false);
    });
  });

  describe('isMilestoneReady', () => {
    it('returns true when all deliverables and tests are done', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [{ description: 'D1', completed: true }],
        verification: [{ testName: 't1', description: 'd', status: 'passing' }],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(isMilestoneReady(milestone)).toBe(true);
    });

    it('returns false when deliverables are incomplete', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [{ description: 'D1', completed: false }],
        verification: [{ testName: 't1', description: 'd', status: 'passing' }],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(isMilestoneReady(milestone)).toBe(false);
    });

    it('returns false when tests are not passing', () => {
      const milestone: Milestone = {
        id: 'M0',
        name: 'Test',
        status: 'in_progress',
        deliverables: [{ description: 'D1', completed: true }],
        verification: [{ testName: 't1', description: 'd', status: 'pending' }],
        implementationDetails: '',
        keySourceFiles: [],
        outstandingTasks: [],
      };

      expect(isMilestoneReady(milestone)).toBe(false);
    });
  });

  describe('requireProseSections', () => {
    const MILESTONES_ONLY = `#+TITLE: Milestones Only

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Do the thing
`;

    it('rejects a plan with no prose sections by default', () => {
      // The default is the right answer for anything that WRITES a plan: a file
      // missing them is malformed and should be reported before it is committed.
      // The message is the schema's (`sections.required` in
      // ah-lib/specs/milestones-file.schema.toml), not one this parser words.
      expect(() => parseStatusFile(MILESTONES_ONLY)).toThrow(
        /^Missing required section: \* Document$/,
      );
    });

    it('parses the milestones when the caller only needs them', () => {
      // An execution loop deciding what to work on next must not enforce document
      // structure — `ah lint` does that, and `ah milestone complete` runs it before
      // anything closes.
      const parsed = parseStatusFile(MILESTONES_ONLY, { requireProseSections: false });
      expect(parsed.milestones.map(m => m.id)).toEqual(['M0']);
      expect(parsed.document.currentMilestone).toBe('M0');
      expect(parsed.introduction.initiativeGoals).toBe('');
    });

    it('still refuses a file with no milestones at all', () => {
      // Relaxing the prose sections must not relax the part that makes it a plan.
      expect(() =>
        parseStatusFile('#+TITLE: Empty\n\n* Document\n', { requireProseSections: false }),
      ).toThrow(
        /^Missing required section: \* Milestones, \* Milestone Index, or \* Milestone Groups$/,
      );
    });
  });

  describe('high-assurance verification fields', () => {
    const HIGH_ASSURANCE_PLAN = `#+TITLE: High Assurance Plan

* Document
  :PROPERTIES:
  :next_steps: Next
  :last_updated: 2026-06-01
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: Specs
  :END:

* Milestones

** M0: Core Engine
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Implement core engine

*** Verification
    - test_name: test_with_canonical_fields
      file: packages/core/src/engine.test.ts
      description: Verifies core engine with mutation testing
      status: passing
      vacuity_guard: Asserts engine emits events > 0
      negative_control: Empty input produces InvalidConfigError
      falsifying_mutation: Inverting state check causes assertion failure
      allowed_mocks: Simulated timer to avoid physical clock wait

    - test_name: test_with_aliases
      file: packages/core/src/engine.test.ts
      description: Verifies aliases for high-assurance fields
      status: passing
      anti_vacuity: Asserts list count > 0
      control_arm: Unaffected input remains unchanged
      mutation: Inverting condition triggers failure
`;

    it('parses canonical high-assurance verification fields and aliases', () => {
      const parsed = parseStatusFile(HIGH_ASSURANCE_PLAN);
      const v0 = parsed.milestones[0]?.verification[0];
      expect(v0).toBeDefined();
      expect(v0?.vacuityGuard).toBe('Asserts engine emits events > 0');
      expect(v0?.negativeControl).toBe('Empty input produces InvalidConfigError');
      expect(v0?.falsifyingMutation).toBe('Inverting state check causes assertion failure');
      expect(v0?.allowedMocks).toBe('Simulated timer to avoid physical clock wait');

      const v1 = parsed.milestones[0]?.verification[1];
      expect(v1).toBeDefined();
      expect(v1?.vacuityGuard).toBe('Asserts list count > 0');
      expect(v1?.negativeControl).toBe('Unaffected input remains unchanged');
      expect(v1?.falsifyingMutation).toBe('Inverting condition triggers failure');
      expect(v1?.allowedMocks).toBeUndefined();
    });
  });
});
