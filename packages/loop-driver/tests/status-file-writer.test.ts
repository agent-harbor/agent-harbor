/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the status file writer.
 */

import { describe, it, expect } from 'vitest';
import {
  writeStatusFile,
  updateDocumentProperties,
  updateLastUpdated,
  updateMilestone,
  markDeliverableCompleted,
  updateVerificationStatus,
  advanceToNextMilestone,
  addOutstandingTask,
  removeOutstandingTask,
} from '../src/status-file/writer.js';
import { parseStatusFile } from '../src/status-file/parser.js';
import type { StatusFile } from '../src/types.js';

describe('writeStatusFile', () => {
  const createTestStatusFile = (): StatusFile => ({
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

  it('writes a status file that can be parsed back', () => {
    const original = createTestStatusFile();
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

    expect(parsed.milestones[0]?.deliverables).toHaveLength(2);
    expect(parsed.milestones[0]?.verification).toHaveLength(1);
  });

  it('includes implementation details when present', () => {
    const statusFile = createTestStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Implementation Details');
    expect(content).toContain('Using TypeScript with strict mode.');
  });

  it('includes key source files when present', () => {
    const statusFile = createTestStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Key Source Files');
    expect(content).toContain('src/main.ts - Main entry point');
  });

  it('includes outstanding tasks when present', () => {
    const statusFile = createTestStatusFile();
    const content = writeStatusFile(statusFile);

    expect(content).toContain('*** Outstanding Tasks');
    expect(content).toContain('- [ ] Add error handling');
  });
});

describe('update helpers', () => {
  const createTestStatusFile = (): StatusFile => ({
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

  describe('updateDocumentProperties', () => {
    it('updates specified properties', () => {
      const original = createTestStatusFile();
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
      const original = createTestStatusFile();
      const updated = updateLastUpdated(original);

      // Should be in YYYY-MM-DD format
      expect(updated.document.lastUpdated).toMatch(/^\d{4}-\d{2}-\d{2}$/);
      expect(updated.document.lastUpdated).not.toBe('2026-01-01');
    });
  });

  describe('updateMilestone', () => {
    it('updates milestone properties', () => {
      const original = createTestStatusFile();
      const updated = updateMilestone(original, 'M0', {
        status: 'completed',
      });

      expect(updated.milestones[0]?.status).toBe('completed');
      expect(original.milestones[0]?.status).toBe('in_progress'); // Original unchanged
    });
  });

  describe('markDeliverableCompleted', () => {
    it('marks a deliverable as completed', () => {
      const original = createTestStatusFile();
      const updated = markDeliverableCompleted(original, 'M0', 0);

      expect(updated.milestones[0]?.deliverables[0]?.completed).toBe(true);
      expect(original.milestones[0]?.deliverables[0]?.completed).toBe(false); // Original unchanged
    });
  });

  describe('updateVerificationStatus', () => {
    it('updates verification status', () => {
      const original = createTestStatusFile();
      const updated = updateVerificationStatus(original, 'M0', 't1', 'passing');

      expect(updated.milestones[0]?.verification[0]?.status).toBe('passing');
      expect(original.milestones[0]?.verification[0]?.status).toBe('pending'); // Original unchanged
    });
  });

  describe('advanceToNextMilestone', () => {
    it('advances to the next milestone', () => {
      const original = createTestStatusFile();
      const updated = advanceToNextMilestone(original);

      expect(updated).not.toBeNull();
      expect(updated?.document.currentMilestone).toBe('M1');
      expect(updated?.milestones[0]?.status).toBe('completed');
    });

    it('returns null at last milestone', () => {
      const original = createTestStatusFile();
      original.document.currentMilestone = 'M1';
      const updated = advanceToNextMilestone(original);

      expect(updated).toBeNull();
    });
  });

  describe('addOutstandingTask', () => {
    it('adds an outstanding task', () => {
      const original = createTestStatusFile();
      const updated = addOutstandingTask(original, 'M0', 'New task');

      expect(updated.milestones[0]?.outstandingTasks).toContain('New task');
    });
  });

  describe('removeOutstandingTask', () => {
    it('removes an outstanding task', () => {
      const original = createTestStatusFile();
      const withTask = addOutstandingTask(original, 'M0', 'Task to remove');
      const updated = removeOutstandingTask(withTask, 'M0', 0);

      expect(updated.milestones[0]?.outstandingTasks).not.toContain('Task to remove');
    });
  });
});
