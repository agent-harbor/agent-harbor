/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 9: Code Review Integration ViewModel
 *
 * Pure presentation ViewModel for code review panel functionality.
 * Handles status icons, reviewer labels, severity colors, finding counts,
 * and sorting for code review results.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous. Can be tested entirely without browser
 * or TestClock.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/Public/Code-Review-Agents/
 *
 * **Usage**:
 * ```typescript
 * getReviewStatusIcon('passed');       // 'check-circle'
 * getReviewStatusColor('failed');      // 'error'
 * getReviewerLabel('security');        // 'Security'
 * getReviewerIcon('performance');      // 'gauge'
 * countBySeverity(findings);           // { critical: 1, warning: 2, info: 3 }
 * sortFindings(findings);             // sorted by severity: critical > warning > info
 * getFindingSeverityColor('critical'); // 'error'
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Type of code reviewer.
 */
export type ReviewerType = 'security' | 'performance' | 'dry' | 'test-integrity' | 'general';

/**
 * Status of a code review.
 */
export type ReviewStatus = 'pending' | 'passed' | 'failed' | 'warning';

/**
 * Severity level of a code review finding.
 */
export type FindingSeverity = 'critical' | 'warning' | 'info';

/**
 * A single finding from a code review.
 */
export interface CodeReviewFinding {
  /** Severity level of the finding */
  severity: FindingSeverity;
  /** File path where the finding was identified */
  file: string;
  /** Line number in the file, if applicable */
  line?: number;
  /** Description of the finding */
  message: string;
  /** Suggested fix, if available */
  suggestion?: string;
}

/**
 * Result of a code review by a specific reviewer.
 */
export interface CodeReviewResult {
  /** Unique identifier */
  id: string;
  /** Session this review belongs to */
  sessionId: string;
  /** Type of reviewer that performed the review */
  reviewerType: ReviewerType;
  /** Overall status of the review */
  status: ReviewStatus;
  /** Summary of the review */
  summary: string;
  /** Individual findings */
  findings: CodeReviewFinding[];
  /** ISO 8601 timestamp of when the review was performed */
  reviewedAt: string;
}

/**
 * Count of findings grouped by severity.
 */
export interface SeverityCounts {
  critical: number;
  warning: number;
  info: number;
}

// =============================================================================
// Constants
// =============================================================================

/** All valid reviewer types */
export const ALL_REVIEWER_TYPES: readonly ReviewerType[] = [
  'security',
  'performance',
  'dry',
  'test-integrity',
  'general',
] as const;

/** All valid review statuses */
export const ALL_REVIEW_STATUSES: readonly ReviewStatus[] = [
  'pending',
  'passed',
  'failed',
  'warning',
] as const;

/** All valid finding severities, ordered by priority */
export const ALL_SEVERITIES: readonly FindingSeverity[] = ['critical', 'warning', 'info'] as const;

/** Severity priority for sorting (lower number = higher priority) */
const SEVERITY_PRIORITY: Record<FindingSeverity, number> = {
  critical: 0,
  warning: 1,
  info: 2,
};

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic icon name for a review status.
 *
 * @param status - Review status
 * @returns Semantic icon name
 */
export function getReviewStatusIcon(status: ReviewStatus): string {
  switch (status) {
    case 'pending':
      return 'clock';
    case 'passed':
      return 'check-circle';
    case 'failed':
      return 'x-circle';
    case 'warning':
      return 'alert-triangle';
    default:
      return 'circle';
  }
}

/**
 * Returns a semantic color name for a review status.
 *
 * The View layer maps these to actual CSS colors.
 *
 * @param status - Review status
 * @returns Semantic color name
 */
export function getReviewStatusColor(status: ReviewStatus): string {
  switch (status) {
    case 'pending':
      return 'muted';
    case 'passed':
      return 'success';
    case 'failed':
      return 'error';
    case 'warning':
      return 'warning';
    default:
      return 'muted';
  }
}

/**
 * Returns a human-readable label for a reviewer type.
 *
 * @param type - Reviewer type
 * @returns Display label
 */
export function getReviewerLabel(type: ReviewerType): string {
  switch (type) {
    case 'security':
      return 'Security';
    case 'performance':
      return 'Performance';
    case 'dry':
      return 'DRY / Duplication';
    case 'test-integrity':
      return 'Test Integrity';
    case 'general':
      return 'General';
    default:
      return 'Unknown';
  }
}

/**
 * Returns a semantic icon name for a reviewer type.
 *
 * @param type - Reviewer type
 * @returns Semantic icon name
 */
export function getReviewerIcon(type: ReviewerType): string {
  switch (type) {
    case 'security':
      return 'shield';
    case 'performance':
      return 'gauge';
    case 'dry':
      return 'copy';
    case 'test-integrity':
      return 'test-tube';
    case 'general':
      return 'code';
    default:
      return 'circle';
  }
}

/**
 * Counts findings grouped by severity level.
 *
 * @param findings - Array of findings to count
 * @returns Object with counts per severity
 */
export function countBySeverity(findings: CodeReviewFinding[]): SeverityCounts {
  const counts: SeverityCounts = { critical: 0, warning: 0, info: 0 };

  for (const finding of findings) {
    if (finding.severity in counts) {
      counts[finding.severity]++;
    }
  }

  return counts;
}

/**
 * Sorts findings by severity (critical first, then warning, then info).
 * Within the same severity, maintains original order.
 *
 * Returns a new array; does not mutate the input.
 *
 * @param findings - Array of findings to sort
 * @returns New sorted array
 */
export function sortFindings(findings: CodeReviewFinding[]): CodeReviewFinding[] {
  return [...findings].sort((a, b) => {
    return SEVERITY_PRIORITY[a.severity] - SEVERITY_PRIORITY[b.severity];
  });
}

/**
 * Returns a semantic color name for a finding severity.
 *
 * The View layer maps these to actual CSS colors.
 *
 * @param severity - Finding severity
 * @returns Semantic color name
 */
export function getFindingSeverityColor(severity: FindingSeverity): string {
  switch (severity) {
    case 'critical':
      return 'error';
    case 'warning':
      return 'warning';
    case 'info':
      return 'info';
    default:
      return 'muted';
  }
}
