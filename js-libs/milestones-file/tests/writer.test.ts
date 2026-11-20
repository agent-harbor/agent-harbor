/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the milestone file writer.
 */

import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import {
  writeStatusFile,
  writeStatusFileToPath,
  setCurrentMilestoneInText,
  setMilestoneStatusInText,
  setCurrentMilestoneInFile,
  setMilestoneStatusInFile,
  updateDocumentProperties,
  updateLastUpdated,
  updateMilestone,
  markDeliverableCompleted,
  updateVerificationStatus,
  advanceToNextMilestone,
  addOutstandingTask,
  removeOutstandingTask,
} from '../src/writer.js';
import { parseStatusFile, parseStatusFileFromPath } from '../src/parser.js';
import type { StatusFile } from '../src/types.js';

/**
 * Fully populated single-milestone fixture. It carries every optional
 * section the serializer knows about (`:complexity:`, a verification
 * `file:`, implementation details, key source files, an outstanding task)
 * so that write -> parse round-trip tests actually exercise them.
 *
 * Hoisted to module scope because both describe('writeStatusFile') and the
 * high-assurance round-trip test in describe('surgical single-file updates')
 * need it. It is deliberately NOT merged with
 * createMinimalTwoMilestoneStatusFile below: the two fixtures have different
 * shapes and their callers assert over those differences.
 */
const createFullyPopulatedStatusFile = (): StatusFile => ({
  title: 'Test Status',
  document: {
    nextSteps: 'Implement feature X',
    lastUpdated: '2026-01-20',
    currentMilestone: 'M0',
  },
  introduction: {
    initiativeGoals: 'Build a test project',
    relatedSpecs: ['spec.md', 'design.md'],
    content: 'This is the introduction.',
  },
  milestones: [
    {
      id: 'M0',
      name: 'Initial Setup',
      status: 'in_progress',
      complexity: 'medium',
      deliverables: [
        { description: 'Create project structure', completed: true },
        { description: 'Add configuration', completed: false },
      ],
      verification: [
        {
          testName: 'test_setup',
          description: 'Verifies initial setup',
          status: 'passing',
          file: 'tests/setup.test.ts',
        },
      ],
      implementationDetails: 'Using TypeScript with strict mode.',
      keySourceFiles: [{ path: 'src/main.ts', description: 'Main entry point' }],
      outstandingTasks: ['Add error handling'],
    },
  ],
});

/**
 * Minimal two-milestone fixture (M0 in_progress, M1 planned) with two
 * deliverables and two verification entries on M0.
 *
 * The pure in-memory update helpers depend on exactly this shape:
 * advanceToNextMilestone needs a milestone after M0, and the deliverable /
 * verification index lookups need two of each. It is intentionally sparse
 * (empty goals, no complexity, no key source files) and is never serialized,
 * so it must not be replaced by the fully populated fixture above.
 */
const createMinimalTwoMilestoneStatusFile = (): StatusFile => ({
  title: 'Test',
  document: {
    nextSteps: 'Original next steps',
    lastUpdated: '2026-01-01',
    currentMilestone: 'M0',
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
      status: 'in_progress',
      deliverables: [
        { description: 'D1', completed: false },
        { description: 'D2', completed: false },
      ],
      verification: [
        { testName: 't1', description: 'd', status: 'pending' },
        { testName: 't2', description: 'd', status: 'pending' },
      ],
      implementationDetails: '',
      keySourceFiles: [],
      outstandingTasks: [],
    },
    {
      id: 'M1',
      name: 'Second',
      status: 'planned',
      deliverables: [],
      verification: [],
      implementationDetails: '',
      keySourceFiles: [],
      outstandingTasks: [],
    },
  ],
});

describe('writeStatusFile', () => {
  it('writes a status file that can be parsed back', () => {
    const original = createFullyPopulatedStatusFile();
    const content = writeStatusFile(original);
    const parsed = parseStatusFile(content);

    expect(parsed.title).toBe(original.title);
    expect(parsed.document.nextSteps).toBe(original.document.nextSteps);
    expect(parsed.document.lastUpdated).toBe(original.document.lastUpdated);
    expect(parsed.document.currentMilestone).toBe(original.document.currentMilestone);

    expect(parsed.introduction.initiativeGoals).toBe(original.introduction.initiativeGoals);
    expect(parsed.introduction.content).toBe(original.introduction.content);

    expect(parsed.milestones).toHaveLength(1);
    expect(parsed.milestones[0]?.id).toBe('M0');
    expect(parsed.milestones[0]?.name).toBe('Initial Setup');
    expect(parsed.milestones[0]?.status).toBe('in_progress');
    expect(parsed.milestones[0]?.complexity).toBe('medium');

    expect(parsed.milestones[0]?.deliverables).toHaveLength(2);
    expect(parsed.milestones[0]?.verification).toHaveLength(1);
  });

  it('round-trips a deliverable row addressed without being implemented', () => {
    // ah-lib/specs/Milestones-Files.md "Deliverable Rows": the `addressed:`
    // line is written back indented under its row, and reads back unchanged.
    const original = createFullyPopulatedStatusFile();
    const addressed =
      'not-applicable (decided 2026-11-18 by Zahary Karadjov) the key was provided and the bench ran';
    const withRow = updateMilestone(original, 'M0', {
      deliverables: [
        { description: 'Implemented row', completed: true },
        { description: 'If no key is provided, skip the milestone.', completed: true, addressed },
      ],
    });
    const content = writeStatusFile(withRow);
    expect(content).toContain(
      `    - [x] If no key is provided, skip the milestone.\n      addressed: ${addressed}\n`,
    );
    const parsed = parseStatusFile(content);
    expect(parsed.milestones[0]?.deliverables).toEqual(withRow.milestones[0]?.deliverables);
    // Writing what was read changes nothing.
    expect(writeStatusFile(parsed)).toBe(content);
  });

  it('includes implementation details when present', () => {
    const statusFile = createFullyPopulatedStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Implementation Details');
    expect(content).toContain('Using TypeScript with strict mode.');
  });

  it('includes key source files when present', () => {
    const statusFile = createFullyPopulatedStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Key Source Files');
    expect(content).toContain('src/main.ts - Main entry point');
  });

  it('includes outstanding tasks when present', () => {
    const statusFile = createFullyPopulatedStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Outstanding Tasks');
    expect(content).toContain('- [ ] Add error handling');
  });

  it('complexity_property_parsed: round-trips milestone complexity and keeps absence tolerant', () => {
    const withComplexity = createFullyPopulatedStatusFile();
    const withComplexityContent = writeStatusFile(withComplexity);
    const withComplexityParsed = parseStatusFile(withComplexityContent);

    expect(withComplexityContent).toContain(':complexity: medium');
    expect(withComplexityParsed.milestones[0]?.complexity).toBe('medium');

    const withoutComplexity: StatusFile = {
      ...withComplexity,
      milestones: withComplexity.milestones.map(milestone => {
        const { complexity: _complexity, ...rest } = milestone;
        return rest;
      }),
    };
    const withoutComplexityContent = writeStatusFile(withoutComplexity);
    const withoutComplexityParsed = parseStatusFile(withoutComplexityContent);

    expect(withoutComplexityContent).not.toContain(':complexity:');
    expect(withoutComplexityParsed.milestones[0]?.complexity).toBeUndefined();
  });
});

describe('update helpers', () => {
  describe('updateDocumentProperties', () => {
    it('updates specified properties', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = updateDocumentProperties(original, {
        nextSteps: 'New next steps',
      });

      expect(updated.document.nextSteps).toBe('New next steps');
      expect(updated.document.lastUpdated).toBe('2026-01-01'); // Unchanged
      expect(original.document.nextSteps).toBe('Original next steps'); // Original unchanged
    });
  });

  describe('updateLastUpdated', () => {
    it("updates to today's date", () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = updateLastUpdated(original);

      // Should be in YYYY-MM-DD format
      expect(updated.document.lastUpdated).toMatch(/^\d{4}-\d{2}-\d{2}$/);
      expect(updated.document.lastUpdated).not.toBe('2026-01-01');
    });
  });

  describe('updateMilestone', () => {
    it('updates milestone properties', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = updateMilestone(original, 'M0', {
        status: 'completed',
      });

      expect(updated.milestones[0]?.status).toBe('completed');
      expect(original.milestones[0]?.status).toBe('in_progress'); // Original unchanged
    });
  });

  describe('markDeliverableCompleted', () => {
    it('marks a deliverable as completed', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = markDeliverableCompleted(original, 'M0', 0);

      expect(updated.milestones[0]?.deliverables[0]?.completed).toBe(true);
      expect(original.milestones[0]?.deliverables[0]?.completed).toBe(false); // Original unchanged
    });
    it('leaves a row addressed without being implemented as it was', () => {
      // An agent ticks rows; it never adds or changes an `addressed:` line.
      const original = createMinimalTwoMilestoneStatusFile();
      const decided = updateMilestone(original, 'M0', {
        deliverables: [
          {
            description: 'Decided row',
            completed: false,
            addressed: 'finding (decided 2026-11-17 by Zahary Karadjov) no control',
          },
        ],
      });
      const updated = markDeliverableCompleted(decided, 'M0', 0);
      expect(updated.milestones[0]?.deliverables[0]).toEqual({
        description: 'Decided row',
        completed: true,
        addressed: 'finding (decided 2026-11-17 by Zahary Karadjov) no control',
      });
    });
  });

  describe('updateVerificationStatus', () => {
    it('updates verification status', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = updateVerificationStatus(original, 'M0', 't1', 'passing');

      expect(updated.milestones[0]?.verification[0]?.status).toBe('passing');
      expect(original.milestones[0]?.verification[0]?.status).toBe('pending'); // Original unchanged
    });
  });

  describe('advanceToNextMilestone', () => {
    it('advances to the next milestone', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = advanceToNextMilestone(original);

      expect(updated).not.toBeNull();
      expect(updated?.document.currentMilestone).toBe('M1');
      expect(updated?.milestones[0]?.status).toBe('completed');
    });

    it('returns null at last milestone', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      original.document.currentMilestone = 'M1';
      const updated = advanceToNextMilestone(original);

      expect(updated).toBeNull();
    });
  });

  describe('addOutstandingTask', () => {
    it('adds an outstanding task', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const updated = addOutstandingTask(original, 'M0', 'New task');

      expect(updated.milestones[0]?.outstandingTasks).toContain('New task');
    });
  });

  describe('removeOutstandingTask', () => {
    it('removes an outstanding task', () => {
      const original = createMinimalTwoMilestoneStatusFile();
      const withTask = addOutstandingTask(original, 'M0', 'Task to remove');
      const updated = removeOutstandingTask(withTask, 'M0', 0);

      expect(updated.milestones[0]?.outstandingTasks).not.toContain('Task to remove');
    });
  });
});

describe('writeStatusFileToPath', () => {
  it('updates milestone wiki roots and detail pages without flattening the wiki', async () => {
    const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'milestones-file-writer-wiki-'));
    const detailDir = path.join(tempDir, 'milestones');
    await fs.mkdir(detailDir);

    const m0Path = path.join(detailDir, 'M0.milestones.org');
    const m1Path = path.join(detailDir, 'M1.milestones.org');
    await fs.writeFile(
      m0Path,
      `#+TITLE: M0

* Split Milestone Page

* Milestone Content

** M0: First
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] First deliverable

*** Verification
    - test_name: first_test
      description: First test
      status: passing
`,
      'utf-8',
    );
    await fs.writeFile(
      m1Path,
      `#+TITLE: M1

* Split Milestone Page

* Milestone Content

** M1: Second
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Second deliverable

*** Verification
    - test_name: second_test
      description: Second test
      status: pending
`,
      'utf-8',
    );

    const rootPath = path.join(tempDir, 'Plan.milestones.org');
    await fs.writeFile(
      rootPath,
      `#+TITLE: Wiki Root

* Document
  :PROPERTIES:
  :next_steps: Continue
  :last_updated: 2026-06-01
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test wiki writer
  :related_specs:
  :END:

* Milestone Index

  | Milestone | Title  | Status      | Depends on | Page                             |
  |-----------+--------+-------------+------------+----------------------------------|
  | M0        | First  | in_progress |            | [[file:milestones/M0.milestones.org][M0]] |
  | M1        | Second | planned     | M0         | [[file:milestones/M1.milestones.org][M1]] |

* Milestone Groups
  This context section must survive write-back.

  | Milestone | Status      | Page                             |
  |-----------+-------------+----------------------------------|
  | M0        | in_progress | [[file:milestones/M0.milestones.org][M0]] |
  | M1        | planned     | [[file:milestones/M1.milestones.org][M1]] |
`,
      'utf-8',
    );

    const parsed = await parseStatusFileFromPath(rootPath);
    const advanced = advanceToNextMilestone(parsed);
    expect(advanced).not.toBeNull();
    await writeStatusFileToPath(rootPath, advanced!);

    const rootContent = await fs.readFile(rootPath, 'utf-8');
    const m0Content = await fs.readFile(m0Path, 'utf-8');
    const m1Content = await fs.readFile(m1Path, 'utf-8');

    expect(rootContent).toContain(':current_milestone: M1');
    expect(rootContent).toContain('* Milestone Index');
    expect(rootContent).toContain('* Milestone Groups');
    expect(rootContent).toMatch(/\|\s*M0\s*\|\s*First\s*\|\s*completed\s*\|/);
    expect(rootContent).toMatch(/\|\s*M0\s*\|\s*completed\s*\|/);
    expect(m0Content).toContain(':status: completed');
    expect(m1Content).toContain(':status: planned');
  });

  it('updates split-only milestone directories without requiring a root index', async () => {
    const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'milestones-file-writer-dir-'));

    const m0Path = path.join(tempDir, 'M0.milestones.org');
    const m1Path = path.join(tempDir, 'M1.milestones.org');
    await fs.writeFile(
      m0Path,
      `#+TITLE: M0

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M0
  :milestone_order: 1
  :END:

* Milestone Content

** M0: First
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] First deliverable

*** Verification
    - test_name: first_test
      description: First test
      status: passing
`,
      'utf-8',
    );
    await fs.writeFile(
      m1Path,
      `#+TITLE: M1

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M1
  :milestone_order: 2
  :END:

* Milestone Content

** M1: Second
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Second deliverable

*** Verification
    - test_name: second_test
      description: Second test
      status: pending
`,
      'utf-8',
    );

    const parsed = await parseStatusFileFromPath(tempDir);
    const advanced = advanceToNextMilestone(parsed);
    expect(advanced).not.toBeNull();
    await writeStatusFileToPath(tempDir, advanced!);

    expect(await fs.readFile(m0Path, 'utf-8')).toContain(':status: completed');
    expect(await fs.readFile(m1Path, 'utf-8')).toContain(':status: planned');
  });
});

describe('surgical single-file updates (non-destructive)', () => {
  // A representative single-file plan with human-authored content the lossy
  // full re-serializer would mangle: org =emphasis=, a multi-line prose
  // paragraph, and milestone properties beyond status (`:phase:`,
  // `:depends_on:`). These MUST survive a pointer / status update untouched.
  const RICH_PLAN = `#+TITLE: Rich Plan

* Document
  :PROPERTIES:
  :next_steps: Start with =M2=; it unblocks M4.
  :last_updated: 2026-07-02
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Keep =ah ask= authenticated.
  :related_specs: [[file:README.md][Browser-Automation/README.md]] (Session Acquisition)
  :END:

  The =ah ask= flow drives an Electron-hosted Chromium. That works only
  while the managed profile holds a valid session. Acquiring it is the hard
  part.

* Milestones

** M1: Foundations
   :PROPERTIES:
   :status: completed
   :phase: 0
   :depends_on:
   :END:

*** Deliverables
    - [x] =ah ask= quiet by default

** M2: Detection
   :PROPERTIES:
   :status: planned
   :phase: 1 (Linux)
   :depends_on:
   :END:

*** Deliverables
    - [ ] Adopt =rookie= (MIT)
`;

  it('setCurrentMilestoneInText changes only the pointer, preserving all else', () => {
    const out = setCurrentMilestoneInText(RICH_PLAN, 'M2');
    expect(out).toContain(':current_milestone: M2');
    expect(out).not.toContain(':current_milestone: M1');
    // Everything else must be byte-for-byte identical.
    expect(out.replace(':current_milestone: M2', ':current_milestone: M1')).toBe(RICH_PLAN);
    // Explicitly assert the fields the lossy serializer used to destroy.
    expect(out).toContain('=ah ask=');
    expect(out).toContain(':phase: 0');
    expect(out).toContain(':phase: 1 (Linux)');
    expect(out).toContain('[[file:README.md][Browser-Automation/README.md]] (Session Acquisition)');
    expect(out).toContain(
      'while the managed profile holds a valid session. Acquiring it is the hard',
    );
  });

  it('setMilestoneStatusInText changes only the targeted status', () => {
    const out = setMilestoneStatusInText(RICH_PLAN, 'M2', 'completed');
    // M2 flipped
    expect(out).toMatch(/\*\* M2: Detection\n {3}:PROPERTIES:\n {3}:status: completed/);
    // M1 untouched (still completed), emphasis + properties intact
    expect(out).toMatch(/\*\* M1: Foundations\n {3}:PROPERTIES:\n {3}:status: completed/);
    expect(out).toContain('=rookie= (MIT)');
    expect(out).toContain(':phase: 1 (Linux)');
  });

  it('setMilestoneStatusInFile writes status + advances pointer surgically', async () => {
    const tempDir = path.join(os.tmpdir(), `ms-surgical-${Date.now()}`);
    const file = path.join(tempDir, 'plan.milestones.org');
    await fs.mkdir(tempDir, { recursive: true });
    await fs.writeFile(file, RICH_PLAN, 'utf-8');

    await setMilestoneStatusInFile(file, 'M1', 'completed', 'M2');
    const out = await fs.readFile(file, 'utf-8');

    expect(out).toContain(':current_milestone: M2');
    expect(out).toMatch(/\*\* M1: Foundations\n {3}:PROPERTIES:\n {3}:status: completed/);
    // No human-authored content lost.
    expect(out).toContain('=ah ask= quiet by default');
    expect(out).toContain(':phase: 0');
    expect(out).toContain(':depends_on:');
    expect(out).toContain('The =ah ask= flow drives an Electron-hosted Chromium.');

    await fs.rm(tempDir, { recursive: true, force: true });
  });

  it('setCurrentMilestoneInFile round-trips without losing content', async () => {
    const tempDir = path.join(os.tmpdir(), `ms-surgical2-${Date.now()}`);
    const file = path.join(tempDir, 'plan.milestones.org');
    await fs.mkdir(tempDir, { recursive: true });
    await fs.writeFile(file, RICH_PLAN, 'utf-8');

    await setCurrentMilestoneInFile(file, 'M2');
    const out = await fs.readFile(file, 'utf-8');
    expect(out).toBe(RICH_PLAN.replace(':current_milestone: M1', ':current_milestone: M2'));

    await fs.rm(tempDir, { recursive: true, force: true });
  });

  it('formats and round-trips high-assurance verification fields', () => {
    const original = createFullyPopulatedStatusFile();
    original.milestones[0]!.verification = [
      {
        testName: 'test_with_all_fields',
        file: 'tests/all.test.ts',
        description: 'Verifies all fields',
        status: 'passing',
        vacuityGuard: 'Asserts count > 0',
        negativeControl: 'Invalid input fails',
        falsifyingMutation: 'Inverting condition fails',
        allowedMocks: 'Simulated network socket',
      },
    ];

    const content = writeStatusFile(original);
    expect(content).toContain('vacuity_guard: Asserts count > 0');
    expect(content).toContain('negative_control: Invalid input fails');
    expect(content).toContain('falsifying_mutation: Inverting condition fails');
    expect(content).toContain('allowed_mocks: Simulated network socket');

    const parsed = parseStatusFile(content);
    const v = parsed.milestones[0]?.verification[0];
    expect(v?.vacuityGuard).toBe('Asserts count > 0');
    expect(v?.negativeControl).toBe('Invalid input fails');
    expect(v?.falsifyingMutation).toBe('Inverting condition fails');
    expect(v?.allowedMocks).toBe('Simulated network socket');
  });
});
