/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Code Review ViewModel Tests
 *
 * Comprehensive test suite for code review ViewModel functions:
 * - getReviewStatusIcon: icon mapping for review statuses
 * - getReviewStatusColor: color mapping for review statuses
 * - getReviewerLabel: human-readable labels for reviewer types
 * - getReviewerIcon: icon mapping for reviewer types
 * - countBySeverity: finding counts grouped by severity
 * - sortFindings: severity-based sorting
 * - getFindingSeverityColor: color mapping for finding severities
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getReviewStatusIcon,
  getReviewStatusColor,
  getReviewerLabel,
  getReviewerIcon,
  countBySeverity,
  sortFindings,
  getFindingSeverityColor,
  type CodeReviewFinding,
  ALL_REVIEWER_TYPES,
  ALL_REVIEW_STATUSES,
  ALL_SEVERITIES,
} from '../code-review-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createFinding(overrides?: Partial<CodeReviewFinding>): CodeReviewFinding {
  return {
    severity: 'warning',
    file: 'src/main.ts',
    line: 42,
    message: 'Test finding',
    ...overrides,
  };
}

// =============================================================================
// getReviewStatusIcon
// =============================================================================

describe('getReviewStatusIcon', () => {
  it('returns clock for pending', () => {
    expect(getReviewStatusIcon('pending')).toBe('clock');
  });

  it('returns check-circle for passed', () => {
    expect(getReviewStatusIcon('passed')).toBe('check-circle');
  });

  it('returns x-circle for failed', () => {
    expect(getReviewStatusIcon('failed')).toBe('x-circle');
  });

  it('returns alert-triangle for warning', () => {
    expect(getReviewStatusIcon('warning')).toBe('alert-triangle');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_REVIEW_STATUSES) {
      expect(getReviewStatusIcon(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// getReviewStatusColor
// =============================================================================

describe('getReviewStatusColor', () => {
  it('returns muted for pending', () => {
    expect(getReviewStatusColor('pending')).toBe('muted');
  });

  it('returns success for passed', () => {
    expect(getReviewStatusColor('passed')).toBe('success');
  });

  it('returns error for failed', () => {
    expect(getReviewStatusColor('failed')).toBe('error');
  });

  it('returns warning for warning', () => {
    expect(getReviewStatusColor('warning')).toBe('warning');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_REVIEW_STATUSES) {
      expect(getReviewStatusColor(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// getReviewerLabel
// =============================================================================

describe('getReviewerLabel', () => {
  it('returns Security for security', () => {
    expect(getReviewerLabel('security')).toBe('Security');
  });

  it('returns Performance for performance', () => {
    expect(getReviewerLabel('performance')).toBe('Performance');
  });

  it('returns DRY / Duplication for dry', () => {
    expect(getReviewerLabel('dry')).toBe('DRY / Duplication');
  });

  it('returns Test Integrity for test-integrity', () => {
    expect(getReviewerLabel('test-integrity')).toBe('Test Integrity');
  });

  it('returns General for general', () => {
    expect(getReviewerLabel('general')).toBe('General');
  });

  it('returns a non-empty value for all reviewer types', () => {
    for (const type of ALL_REVIEWER_TYPES) {
      expect(getReviewerLabel(type).length).toBeGreaterThan(0);
    }
  });
});

// =============================================================================
// getReviewerIcon
// =============================================================================

describe('getReviewerIcon', () => {
  it('returns shield for security', () => {
    expect(getReviewerIcon('security')).toBe('shield');
  });

  it('returns gauge for performance', () => {
    expect(getReviewerIcon('performance')).toBe('gauge');
  });

  it('returns copy for dry', () => {
    expect(getReviewerIcon('dry')).toBe('copy');
  });

  it('returns test-tube for test-integrity', () => {
    expect(getReviewerIcon('test-integrity')).toBe('test-tube');
  });

  it('returns code for general', () => {
    expect(getReviewerIcon('general')).toBe('code');
  });

  it('returns a value for all reviewer types', () => {
    for (const type of ALL_REVIEWER_TYPES) {
      expect(getReviewerIcon(type)).toBeTruthy();
    }
  });
});

// =============================================================================
// countBySeverity
// =============================================================================

describe('countBySeverity', () => {
  it('returns all zeros for empty findings', () => {
    expect(countBySeverity([])).toEqual({ critical: 0, warning: 0, info: 0 });
  });

  it('counts single finding correctly', () => {
    const findings = [createFinding({ severity: 'critical' })];
    expect(countBySeverity(findings)).toEqual({ critical: 1, warning: 0, info: 0 });
  });

  it('counts multiple findings by severity', () => {
    const findings = [
      createFinding({ severity: 'critical' }),
      createFinding({ severity: 'warning' }),
      createFinding({ severity: 'warning' }),
      createFinding({ severity: 'info' }),
      createFinding({ severity: 'info' }),
      createFinding({ severity: 'info' }),
    ];
    expect(countBySeverity(findings)).toEqual({ critical: 1, warning: 2, info: 3 });
  });

  it('handles all same severity', () => {
    const findings = [
      createFinding({ severity: 'warning' }),
      createFinding({ severity: 'warning' }),
    ];
    expect(countBySeverity(findings)).toEqual({ critical: 0, warning: 2, info: 0 });
  });
});

// =============================================================================
// sortFindings
// =============================================================================

describe('sortFindings', () => {
  it('returns empty array for empty input', () => {
    expect(sortFindings([])).toEqual([]);
  });

  it('sorts critical before warning before info', () => {
    const findings = [
      createFinding({ severity: 'info', message: 'Info finding' }),
      createFinding({ severity: 'critical', message: 'Critical finding' }),
      createFinding({ severity: 'warning', message: 'Warning finding' }),
    ];
    const sorted = sortFindings(findings);
    expect(sorted[0]!.severity).toBe('critical');
    expect(sorted[1]!.severity).toBe('warning');
    expect(sorted[2]!.severity).toBe('info');
  });

  it('does not mutate the original array', () => {
    const findings = [createFinding({ severity: 'info' }), createFinding({ severity: 'critical' })];
    const original = [...findings];
    sortFindings(findings);
    expect(findings[0]!.severity).toBe(original[0]!.severity);
    expect(findings[1]!.severity).toBe(original[1]!.severity);
  });

  it('maintains relative order within same severity', () => {
    const findings = [
      createFinding({ severity: 'warning', message: 'First warning' }),
      createFinding({ severity: 'warning', message: 'Second warning' }),
      createFinding({ severity: 'critical', message: 'Critical' }),
    ];
    const sorted = sortFindings(findings);
    expect(sorted[0]!.message).toBe('Critical');
    expect(sorted[1]!.message).toBe('First warning');
    expect(sorted[2]!.message).toBe('Second warning');
  });

  it('handles single finding', () => {
    const findings = [createFinding({ severity: 'info' })];
    const sorted = sortFindings(findings);
    expect(sorted).toHaveLength(1);
    expect(sorted[0]!.severity).toBe('info');
  });
});

// =============================================================================
// getFindingSeverityColor
// =============================================================================

describe('getFindingSeverityColor', () => {
  it('returns error for critical', () => {
    expect(getFindingSeverityColor('critical')).toBe('error');
  });

  it('returns warning for warning', () => {
    expect(getFindingSeverityColor('warning')).toBe('warning');
  });

  it('returns info for info', () => {
    expect(getFindingSeverityColor('info')).toBe('info');
  });

  it('returns a value for all severities', () => {
    for (const severity of ALL_SEVERITIES) {
      expect(getFindingSeverityColor(severity)).toBeTruthy();
    }
  });
});
