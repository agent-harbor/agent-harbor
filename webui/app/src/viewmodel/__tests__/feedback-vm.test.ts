/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Human Feedback ViewModel Tests
 *
 * Pure unit tests for feedback-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type { FeedbackRequest } from '@agent-harbor/rest-client';
import {
  getFeedbackStatus,
  getFeedbackStatusColor,
  formatFeedbackAge,
  hasPendingFeedback,
  getPendingRequests,
  truncateQuestion,
} from '../feedback-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createRequest(overrides: Partial<FeedbackRequest> = {}): FeedbackRequest {
  return {
    id: 'fb-1',
    sessionId: 'session-1',
    type: 'question',
    question: 'Should I fix the tests?',
    priority: 'normal',
    createdAt: '2026-04-16T10:00:00Z',
    ...overrides,
  };
}

// =============================================================================
// getFeedbackStatus
// =============================================================================

describe('getFeedbackStatus', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('returns "pending" for a request with no response and no timeout', () => {
    const request = createRequest();
    expect(getFeedbackStatus(request)).toBe('pending');
  });

  it('returns "responded" when respondedAt is set', () => {
    const request = createRequest({
      respondedAt: '2026-04-16T10:05:00Z',
      response: 'Yes, fix them.',
    });
    expect(getFeedbackStatus(request)).toBe('responded');
  });

  it('returns "expired" when timeout has elapsed', () => {
    const createdAt = '2026-04-16T10:00:00Z';
    const request = createRequest({
      createdAt,
      timeoutMs: 60_000, // 1 minute timeout
    });

    // Set time to 2 minutes after creation
    vi.setSystemTime(new Date('2026-04-16T10:02:00Z'));
    expect(getFeedbackStatus(request)).toBe('expired');
  });

  it('returns "pending" when timeout has not yet elapsed', () => {
    const createdAt = '2026-04-16T10:00:00Z';
    const request = createRequest({
      createdAt,
      timeoutMs: 300_000, // 5 minute timeout
    });

    // Set time to 2 minutes after creation
    vi.setSystemTime(new Date('2026-04-16T10:02:00Z'));
    expect(getFeedbackStatus(request)).toBe('pending');
  });

  it('returns "responded" even if timeout elapsed (response takes precedence)', () => {
    const request = createRequest({
      createdAt: '2026-04-16T10:00:00Z',
      timeoutMs: 60_000,
      respondedAt: '2026-04-16T10:00:30Z',
      response: 'Done.',
    });

    vi.setSystemTime(new Date('2026-04-16T10:05:00Z'));
    expect(getFeedbackStatus(request)).toBe('responded');
  });
});

// =============================================================================
// getFeedbackStatusColor
// =============================================================================

describe('getFeedbackStatusColor', () => {
  it('returns "brand-primary" for pending', () => {
    expect(getFeedbackStatusColor('pending')).toBe('brand-primary');
  });

  it('returns "status-success" for responded', () => {
    expect(getFeedbackStatusColor('responded')).toBe('status-success');
  });

  it('returns "muted" for expired', () => {
    expect(getFeedbackStatusColor('expired')).toBe('muted');
  });
});

// =============================================================================
// formatFeedbackAge
// =============================================================================

describe('formatFeedbackAge', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('returns "just now" for very recent timestamps', () => {
    vi.setSystemTime(new Date('2026-04-16T10:00:30Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('just now');
  });

  it('returns "1 minute ago" for 60-119 seconds', () => {
    vi.setSystemTime(new Date('2026-04-16T10:01:30Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('1 minute ago');
  });

  it('returns "N minutes ago" for multiple minutes', () => {
    vi.setSystemTime(new Date('2026-04-16T10:05:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('5 minutes ago');
  });

  it('returns "1 hour ago" for 60-119 minutes', () => {
    vi.setSystemTime(new Date('2026-04-16T11:30:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('1 hour ago');
  });

  it('returns "N hours ago" for multiple hours', () => {
    vi.setSystemTime(new Date('2026-04-16T13:00:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('3 hours ago');
  });

  it('returns "1 day ago" for 24-47 hours', () => {
    vi.setSystemTime(new Date('2026-04-17T12:00:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('1 day ago');
  });

  it('returns "N days ago" for multiple days', () => {
    vi.setSystemTime(new Date('2026-04-19T10:00:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('3 days ago');
  });

  it('returns "just now" for future timestamps', () => {
    vi.setSystemTime(new Date('2026-04-16T09:59:00Z'));
    expect(formatFeedbackAge('2026-04-16T10:00:00Z')).toBe('just now');
  });
});

// =============================================================================
// hasPendingFeedback
// =============================================================================

describe('hasPendingFeedback', () => {
  it('returns false for empty array', () => {
    expect(hasPendingFeedback([])).toBe(false);
  });

  it('returns true when at least one request is pending', () => {
    const requests = [
      createRequest({ id: 'fb-1', respondedAt: '2026-04-16T10:05:00Z', response: 'done' }),
      createRequest({ id: 'fb-2' }), // pending
    ];
    expect(hasPendingFeedback(requests)).toBe(true);
  });

  it('returns false when all requests are responded', () => {
    const requests = [
      createRequest({ id: 'fb-1', respondedAt: '2026-04-16T10:05:00Z', response: 'a' }),
      createRequest({ id: 'fb-2', respondedAt: '2026-04-16T10:06:00Z', response: 'b' }),
    ];
    expect(hasPendingFeedback(requests)).toBe(false);
  });
});

// =============================================================================
// getPendingRequests
// =============================================================================

describe('getPendingRequests', () => {
  it('returns empty array when no requests are pending', () => {
    const requests = [
      createRequest({ id: 'fb-1', respondedAt: '2026-04-16T10:05:00Z', response: 'done' }),
    ];
    expect(getPendingRequests(requests)).toEqual([]);
  });

  it('filters to only pending requests', () => {
    const pending = createRequest({ id: 'fb-2' });
    const responded = createRequest({
      id: 'fb-1',
      respondedAt: '2026-04-16T10:05:00Z',
      response: 'done',
    });
    const result = getPendingRequests([responded, pending]);
    expect(result).toHaveLength(1);
    expect(result[0]!.id).toBe('fb-2');
  });

  it('returns all requests when all are pending', () => {
    const requests = [createRequest({ id: 'fb-1' }), createRequest({ id: 'fb-2' })];
    expect(getPendingRequests(requests)).toHaveLength(2);
  });
});

// =============================================================================
// truncateQuestion
// =============================================================================

describe('truncateQuestion', () => {
  it('returns the original string when shorter than maxLen', () => {
    expect(truncateQuestion('Hello', 120)).toBe('Hello');
  });

  it('returns the original string when exactly maxLen', () => {
    const str = 'a'.repeat(120);
    expect(truncateQuestion(str, 120)).toBe(str);
  });

  it('truncates and adds ellipsis when longer than maxLen', () => {
    const str = 'a'.repeat(150);
    const result = truncateQuestion(str, 120);
    expect(result).toHaveLength(123); // 120 + '...'
    expect(result.endsWith('...')).toBe(true);
  });

  it('uses default maxLen of 120', () => {
    const shortStr = 'a'.repeat(100);
    expect(truncateQuestion(shortStr)).toBe(shortStr);

    const longStr = 'a'.repeat(200);
    const result = truncateQuestion(longStr);
    expect(result).toHaveLength(123);
  });

  it('trims trailing whitespace before adding ellipsis', () => {
    // 118 'a' chars + 2 spaces = 120, then one more char makes it 121 > 120
    const str = 'a'.repeat(118) + '  extra';
    const result = truncateQuestion(str, 120);
    expect(result.endsWith(' ...')).toBe(false);
    expect(result.endsWith('...')).toBe(true);
  });
});
