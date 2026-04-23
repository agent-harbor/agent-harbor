/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for org-mode status files.
 *
 * Status files are used to track progress on multi-milestone projects.
 * They follow the org-mode format with specific sections and properties.
 *
 * @see specs/Public/Status-Files.md
 */

// =============================================================================
// Status File Types
// =============================================================================

/**
 * Structured representation of a .status.org file.
 *
 * A status file tracks progress on a project, including milestones,
 * deliverables, and verification tests.
 */
export interface StatusFile {
  /** Title from #+TITLE header */
  title: string;

  /** Document-level properties */
  document: {
    /** Description of what should be done next */
    nextSteps: string;
    /** ISO date of last update (YYYY-MM-DD) */
    lastUpdated: string;
    /** ID of the current milestone being worked on */
    currentMilestone: string;
  };

  /** Introduction section */
  introduction: {
    /** High-level goals for this initiative */
    initiativeGoals: string;
    /** Paths to related specification files */
    relatedSpecs: string[];
    /** Freeform introduction content */
    content: string;
  };

  /** Milestones array (ordered) */
  milestones: Milestone[];

  /** Optional references section */
  references?: string[];
}

/**
 * A milestone in the status file.
 *
 * Milestones represent discrete phases of work, each with specific
 * deliverables and verification tests.
 */
export interface Milestone {
  /** Milestone ID (e.g., 'M0', 'M1', 'M2') */
  id: string;

  /** Human-readable milestone name */
  name: string;

  /** Current status of the milestone */
  status: MilestoneStatus;

  /** Deliverables with completion status */
  deliverables: Deliverable[];

  /** Verification entries (tests) */
  verification: VerificationEntry[];

  /** Implementation details (may be empty for planned milestones) */
  implementationDetails: string;

  /** Key source files relevant to this milestone */
  keySourceFiles: SourceFileEntry[];

  /** Outstanding tasks that need to be completed */
  outstandingTasks: string[];
}

/**
 * Possible status values for a milestone.
 */
export type MilestoneStatus = 'planned' | 'in_progress' | 'completed' | 'blocked';

/**
 * A deliverable item in a milestone.
 *
 * Deliverables are specific outputs or achievements that must be
 * completed for the milestone to be considered done.
 */
export interface Deliverable {
  /** Description of the deliverable */
  description: string;

  /** Whether the deliverable has been completed */
  completed: boolean;
}

/**
 * A verification entry in a milestone.
 *
 * Verification entries define tests that prove the deliverables
 * have been correctly implemented.
 */
export interface VerificationEntry {
  /** Test name (must be greppable to find the test) */
  testName: string;

  /** Human-readable description of what the test verifies */
  description: string;

  /** Current status of the test */
  status: VerificationStatus;

  /** Path to the file containing the test (required when not pending) */
  file?: string;
}

/**
 * Possible status values for a verification entry.
 */
export type VerificationStatus = 'pending' | 'passing' | 'failing';

/**
 * A key source file entry.
 *
 * Documents important source files relevant to a milestone.
 */
export interface SourceFileEntry {
  /** Path to the source file (relative to workspace root) */
  path: string;

  /** Description of what the file does */
  description: string;
}

// =============================================================================
// Error Types
// =============================================================================

/**
 * Error thrown when parsing a status file fails.
 */
export class StatusFileParseError extends Error {
  override readonly name = 'StatusFileParseError';

  /**
   * Creates a new parse error.
   *
   * @param message - Human-readable error message
   * @param line - Line number where the error occurred (1-indexed)
   * @param context - Additional context about the error
   */
  constructor(
    message: string,
    public readonly line?: number,
    public readonly context?: string,
  ) {
    super(line ? `Line ${line}: ${message}` : message);

    const ErrorWithStackTrace = Error as ErrorConstructor & {
      captureStackTrace?: (target: object, constructor: NewableFunction) => void;
    };
    if (ErrorWithStackTrace.captureStackTrace) {
      ErrorWithStackTrace.captureStackTrace(this, StatusFileParseError);
    }
  }
}
