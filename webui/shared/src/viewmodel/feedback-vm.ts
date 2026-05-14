/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Human Feedback ViewModel
 *
 * Pure helper functions for feedback request display logic in the WebUI.
 * These functions transform API-level FeedbackRequest data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getFeedbackStatus, hasPendingFeedback } from './feedback-vm.js';
 *
 * const status = getFeedbackStatus(request);
 * const color = getFeedbackStatusColor(status);
 * const age = formatFeedbackAge(request.createdAt);
 * ```
 */

import type { FeedbackRequest } from '@agent-harbor/rest-client';

// =============================================================================
// Types
// =============================================================================

/**
 * Semantic feedback status derived from request state.
 *
 * - pending: Awaiting user response
 * - responded: User has submitted a response
 * - expired: Request timed out without a response
 */
export type FeedbackStatus = 'pending' | 'responded' | 'expired';

// =============================================================================
// Status Functions
// =============================================================================

/**
 * Derives the feedback status from a FeedbackRequest.
 *
 * A request is "responded" if it has a respondedAt timestamp,
 * "expired" if it has a timeoutMs and the timeout has elapsed without response,
 * and "pending" otherwise.
 *
 * @param request - The feedback request to evaluate
 * @returns The derived feedback status
 */
export function getFeedbackStatus(request: FeedbackRequest): FeedbackStatus {
  if (request.respondedAt) {
    return 'responded';
  }

  if (request.timeoutMs) {
    const createdTime = new Date(request.createdAt).getTime();
    const expiryTime = createdTime + request.timeoutMs;
    if (Date.now() >= expiryTime) {
      return 'expired';
    }
  }

  return 'pending';
}

/**
 * Returns the semantic color token for a feedback status.
 *
 * - pending: brand-primary (accent color to draw attention)
 * - responded: status-success (green, completed action)
 * - expired: muted (dimmed, no longer actionable)
 *
 * @param status - The feedback status
 * @returns A semantic color token name
 */
export function getFeedbackStatusColor(status: FeedbackStatus): string {
  switch (status) {
    case 'pending':
      return 'brand-primary';
    case 'responded':
      return 'status-success';
    case 'expired':
      return 'muted';
  }
}

// =============================================================================
// Time Formatting
// =============================================================================

/**
 * Formats the age of a feedback request as a human-readable relative time.
 *
 * Examples: "just now", "2 minutes ago", "1 hour ago", "3 days ago"
 *
 * @param createdAt - ISO 8601 timestamp string
 * @returns Human-readable relative time string
 */
export function formatFeedbackAge(createdAt: string): string {
  const createdTime = new Date(createdAt).getTime();
  const now = Date.now();
  const diffMs = now - createdTime;

  if (diffMs < 0) {
    return 'just now';
  }

  const diffSeconds = Math.floor(diffMs / 1000);
  const diffMinutes = Math.floor(diffSeconds / 60);
  const diffHours = Math.floor(diffMinutes / 60);
  const diffDays = Math.floor(diffHours / 24);

  if (diffSeconds < 60) {
    return 'just now';
  }

  if (diffMinutes === 1) {
    return '1 minute ago';
  }

  if (diffMinutes < 60) {
    return `${diffMinutes} minutes ago`;
  }

  if (diffHours === 1) {
    return '1 hour ago';
  }

  if (diffHours < 24) {
    return `${diffHours} hours ago`;
  }

  if (diffDays === 1) {
    return '1 day ago';
  }

  return `${diffDays} days ago`;
}

// =============================================================================
// Filtering Functions
// =============================================================================

/**
 * Checks whether any feedback request in the list is still pending.
 *
 * @param requests - Array of feedback requests
 * @returns True if at least one request is pending
 */
export function hasPendingFeedback(requests: FeedbackRequest[]): boolean {
  return requests.some(r => getFeedbackStatus(r) === 'pending');
}

/**
 * Returns only the pending feedback requests from a list.
 *
 * @param requests - Array of feedback requests
 * @returns Filtered array containing only pending requests
 */
export function getPendingRequests(requests: FeedbackRequest[]): FeedbackRequest[] {
  return requests.filter(r => getFeedbackStatus(r) === 'pending');
}

// =============================================================================
// Text Utilities
// =============================================================================

/**
 * Truncates a question string to a maximum length, appending an ellipsis
 * if the string was shortened.
 *
 * @param question - The question text to truncate
 * @param maxLen - Maximum character length (default: 120)
 * @returns The original string if short enough, or a truncated version with ellipsis
 */
export function truncateQuestion(question: string, maxLen: number = 120): string {
  if (question.length <= maxLen) {
    return question;
  }
  return question.slice(0, maxLen).trimEnd() + '...';
}
