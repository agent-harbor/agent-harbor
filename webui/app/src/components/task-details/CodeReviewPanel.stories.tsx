/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for CodeReviewPanel.
 *
 * Demonstrates code review results with various statuses,
 * findings by severity, and reviewer types.
 *
 * Stories: AllPassed, WithFindings, PendingReview, MixedResults
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { CodeReviewPanel } from './CodeReviewPanel';
import type { CodeReviewResult } from '~/viewmodel/code-review-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/CodeReviewPanel',
  component: CodeReviewPanel,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof CodeReviewPanel>;

type Story = StoryObj<typeof CodeReviewPanel>;

// =============================================================================
// Fixtures
// =============================================================================

const allPassedReviews: CodeReviewResult[] = [
  {
    id: 'r-1',
    sessionId: 's-1',
    reviewerType: 'security',
    status: 'passed',
    summary: 'No security vulnerabilities detected.',
    findings: [],
    reviewedAt: '2025-01-15T10:30:00Z',
  },
  {
    id: 'r-2',
    sessionId: 's-1',
    reviewerType: 'performance',
    status: 'passed',
    summary: 'No performance issues found.',
    findings: [],
    reviewedAt: '2025-01-15T10:31:00Z',
  },
  {
    id: 'r-3',
    sessionId: 's-1',
    reviewerType: 'test-integrity',
    status: 'passed',
    summary: 'All tests verify expected behavior.',
    findings: [],
    reviewedAt: '2025-01-15T10:32:00Z',
  },
  {
    id: 'r-4',
    sessionId: 's-1',
    reviewerType: 'general',
    status: 'passed',
    summary: 'Code follows project conventions.',
    findings: [],
    reviewedAt: '2025-01-15T10:33:00Z',
  },
];

const withFindingsReviews: CodeReviewResult[] = [
  {
    id: 'r-1',
    sessionId: 's-2',
    reviewerType: 'security',
    status: 'failed',
    summary: '1 critical vulnerability found.',
    findings: [
      {
        severity: 'critical',
        file: 'src/auth_handlers.rs',
        line: 47,
        message: 'SQL injection risk -- user input not sanitized in query',
        suggestion:
          'Use parameterized queries via sqlx::query! macro instead of string interpolation.',
      },
    ],
    reviewedAt: '2025-01-15T10:30:00Z',
  },
  {
    id: 'r-2',
    sessionId: 's-2',
    reviewerType: 'performance',
    status: 'warning',
    summary: '1 performance issue found.',
    findings: [
      {
        severity: 'warning',
        file: 'src/team_handlers.rs',
        line: 82,
        message: 'N+1 query detected -- use JOIN instead of loop',
        suggestion:
          'Replace the for loop with a single SQL query using JOIN to fetch all team members at once.',
      },
    ],
    reviewedAt: '2025-01-15T10:31:00Z',
  },
  {
    id: 'r-3',
    sessionId: 's-2',
    reviewerType: 'test-integrity',
    status: 'warning',
    summary: '1 test integrity issue found.',
    findings: [
      {
        severity: 'warning',
        file: 'tests/auth_tests.rs',
        line: 23,
        message: 'Test test_signup_email_password does not verify database state after signup',
        suggestion:
          'Add assertion to check that user record exists in the database after signup completes.',
      },
    ],
    reviewedAt: '2025-01-15T10:32:00Z',
  },
];

const pendingReviews: CodeReviewResult[] = [
  {
    id: 'r-1',
    sessionId: 's-3',
    reviewerType: 'security',
    status: 'pending',
    summary: 'Review in progress...',
    findings: [],
    reviewedAt: '2025-01-15T10:30:00Z',
  },
  {
    id: 'r-2',
    sessionId: 's-3',
    reviewerType: 'performance',
    status: 'pending',
    summary: 'Review in progress...',
    findings: [],
    reviewedAt: '2025-01-15T10:30:00Z',
  },
];

const mixedReviews: CodeReviewResult[] = [
  {
    id: 'r-1',
    sessionId: 's-4',
    reviewerType: 'security',
    status: 'passed',
    summary: 'No security vulnerabilities detected.',
    findings: [],
    reviewedAt: '2025-01-15T10:30:00Z',
  },
  {
    id: 'r-2',
    sessionId: 's-4',
    reviewerType: 'performance',
    status: 'warning',
    summary: '2 performance issues found.',
    findings: [
      {
        severity: 'warning',
        file: 'src/team_handlers.rs',
        line: 82,
        message: 'N+1 query detected -- use JOIN instead of loop',
      },
      {
        severity: 'info',
        file: 'src/utils.rs',
        line: 15,
        message: 'Consider caching this computation result',
      },
    ],
    reviewedAt: '2025-01-15T10:31:00Z',
  },
  {
    id: 'r-3',
    sessionId: 's-4',
    reviewerType: 'dry',
    status: 'failed',
    summary: '2 duplication issues found.',
    findings: [
      {
        severity: 'critical',
        file: 'src/auth_handlers.rs',
        line: 30,
        message: 'Authentication logic duplicated across 3 handlers',
        suggestion: 'Extract shared authentication into a middleware function.',
      },
      {
        severity: 'warning',
        file: 'src/api_handlers.rs',
        line: 100,
        message: 'Error response formatting duplicated in 5 locations',
        suggestion: 'Create a shared error response builder.',
      },
    ],
    reviewedAt: '2025-01-15T10:32:00Z',
  },
  {
    id: 'r-4',
    sessionId: 's-4',
    reviewerType: 'test-integrity',
    status: 'passed',
    summary: 'All tests verify expected behavior.',
    findings: [],
    reviewedAt: '2025-01-15T10:33:00Z',
  },
  {
    id: 'r-5',
    sessionId: 's-4',
    reviewerType: 'general',
    status: 'pending',
    summary: 'Review in progress...',
    findings: [],
    reviewedAt: '2025-01-15T10:34:00Z',
  },
];

// =============================================================================
// Stories
// =============================================================================

/**
 * All reviews have passed with no findings.
 */
export const AllPassed: Story = {
  render: () => (
    <CodeReviewPanel
      reviews={allPassedReviews}
      onRequestReview={type => console.log('Request review:', type)}
    />
  ),
};

/**
 * Reviews with realistic findings from security, performance, and test integrity reviewers.
 */
export const WithFindings: Story = {
  render: () => (
    <CodeReviewPanel
      reviews={withFindingsReviews}
      onRequestReview={type => console.log('Request review:', type)}
    />
  ),
};

/**
 * Reviews that are still pending.
 */
export const PendingReview: Story = {
  render: () => (
    <CodeReviewPanel
      reviews={pendingReviews}
      onRequestReview={type => console.log('Request review:', type)}
      loading
    />
  ),
};

/**
 * Mixed results: some passed, some with findings, some pending.
 */
export const MixedResults: Story = {
  render: () => (
    <CodeReviewPanel
      reviews={mixedReviews}
      onRequestReview={type => alert(`Requested ${type} review`)}
    />
  ),
};
