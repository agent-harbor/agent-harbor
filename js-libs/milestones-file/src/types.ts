/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for org-mode milestone files.
 *
 * Milestone files are used to track progress on multi-milestone projects.
 * They follow the org-mode format with specific sections and properties.
 *
 * @see specs/Milestones-Files.md
 */

// =============================================================================
// Status File Types
// =============================================================================

/**
 * Structured representation of a milestone org file.
 *
 * A milestone file tracks progress on a project, including milestones,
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

  /** Metadata for milestone wiki roots parsed from an index plus split pages. */
  wiki?: MilestoneWikiMetadata;
}

/**
 * A milestone in the milestone file.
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

  /** Dependency expression from :depends_on: or the wiki index. */
  dependsOn?: string;

  /** Optional :complexity: property value (absent when not set). */
  complexity?: MilestoneComplexity;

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
 * Accepted milestone status values in milestone/status files.
 *
 * `superseded` is terminal like `completed`/`blocked`: the milestone's product
 * path was retired and will never be implemented. It is deliberately absent
 * from `INCOMPLETE_MILESTONE_STATUSES`, so it never enters default work
 * selection. See `ah-lib/specs/Milestones-Files.md` §"Terminal statuses".
 */
export type MilestoneStatus =
  | 'planned'
  | 'in_progress'
  | 'partially_completed'
  | 'completed'
  | 'blocked'
  | 'superseded'
  | 'done';

/** Accepted milestone complexity hints. */
export type MilestoneComplexity = 'small' | 'medium' | 'large';

/**
 * Path metadata for a milestone wiki root.
 */
export interface MilestoneWikiMetadata {
  /** Absolute path to the wiki root index file. */
  rootPath: string;

  /** Whether rootPath is an index file or a split-only directory. */
  rootKind: 'file' | 'directory';

  /** Ordered root-index entries backing the parsed milestones. */
  entries: MilestoneWikiEntry[];
}

/**
 * One executable milestone entry in a milestone wiki root.
 */
export interface MilestoneWikiEntry {
  /** Milestone ID from the root execution index. */
  id: string;

  /** Title from the root execution index, when the index carries one. */
  title?: string;

  /** Status from the root execution index, when the index carries one. */
  status?: MilestoneStatus;

  /** Dependency expression from the root execution index, when present. */
  dependsOn?: string;

  /** Page target as written in the root execution index. */
  page: string;

  /** Absolute path to the split detail page. */
  pagePath: string;

  /** Optional execution order from a split-only directory page. */
  order?: number;
}

/**
 * A deliverable item in a milestone.
 *
 * Deliverables are specific outputs or achievements that must be
 * completed for the milestone to be considered done.
 */
export interface Deliverable {
  /** Description of the deliverable */
  description: string;

  /**
   * Whether the row's checkbox is ticked: the row is addressed. A ticked row
   * is implemented unless it carries an `addressed:` line.
   */
  completed: boolean;

  /**
   * The value of the row's `addressed:` line, after `addressed:` and trimmed:
   * `<status> (decided <YYYY-MM-DD> by <decider>) <reason>` for a ticked row
   * addressed without being implemented (ah-lib/specs/Milestones-Files.md
   * "Deliverable Rows"). Absent when the row has none. Only a named human
   * decides one, so tooling never adds it; the schema rule
   * `deliverables.addressed` judges its grammar and reports through the
   * parser's diagnostics.
   */
  addressed?: string;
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

  /** Proof that the test does not pass vacuously (alias: anti_vacuity) */
  vacuityGuard?: string;

  /** Counter-case verifying no false positives on baseline/unaffected inputs (alias: control_arm) */
  negativeControl?: string;

  /** Concrete mutation applied to confirm the test turns red (aliases: mutation, falsifier) */
  falsifyingMutation?: string;

  /** Rationale for mocked boundaries */
  allowedMocks?: string;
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
 * Error thrown when parsing a milestone file fails.
 */
export class StatusFileParseError extends Error {
  override readonly name = 'StatusFileParseError';

  /**
   * Creates a new parse error.
   *
   * @param message - Human-readable error message
   * @param line - Line number where the error occurred (1-indexed)
   * @param context - Additional context about the error
   * @param ruleId - The `milestones-file.schema.toml` rule that rejected the
   *   document, when the schema (rather than a domain rule) did
   */
  constructor(
    message: string,
    public readonly line?: number,
    public readonly context?: string,
    public readonly ruleId?: string,
  ) {
    super(line ? `Line ${line}: ${message}` : message);

    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, StatusFileParseError);
    }
  }
}
