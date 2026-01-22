/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for the feedback system.
 *
 * The feedback system enables asynchronous human-in-the-loop interaction during
 * loop execution. Agents can request feedback via the REST API, and users can
 * respond through the WebUI or CLI.
 *
 * Feedback is delivered to agents as system messages, enabling them to incorporate
 * human decisions into their work.
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M11 milestone
 */

import { z } from 'zod';

// =============================================================================
// Feedback Request Types
// =============================================================================

/**
 * Types of feedback requests that agents can make.
 */
export const FeedbackType = z.enum([
  /** Question requiring a text answer */
  'question',
  /** Multiple choice options */
  'options',
  /** Yes/no confirmation */
  'confirmation',
  /** Informational message (no response required, just acknowledgment) */
  'information',
]);
export type FeedbackType = z.infer<typeof FeedbackType>;

/**
 * Status of a feedback request.
 */
export const FeedbackStatus = z.enum([
  /** Waiting for user response */
  'pending',
  /** User has responded */
  'answered',
  /** Request has expired (no response within timeout) */
  'expired',
  /** Request was withdrawn by the system */
  'withdrawn',
]);
export type FeedbackStatus = z.infer<typeof FeedbackStatus>;

/**
 * Priority level for feedback requests.
 */
export const FeedbackPriority = z.enum([
  /** Low priority - can wait */
  'low',
  /** Normal priority */
  'normal',
  /** High priority - blocking progress */
  'high',
  /** Critical - requires immediate attention */
  'critical',
]);
export type FeedbackPriority = z.infer<typeof FeedbackPriority>;

/**
 * A single choice option for 'options' type feedback.
 */
export interface FeedbackOption {
  /** Unique identifier for this option */
  id: string;
  /** Display label */
  label: string;
  /** Optional description */
  description?: string | undefined;
  /** Whether this is the recommended option */
  recommended?: boolean | undefined;
}

/**
 * A feedback request created by an agent.
 */
export interface FeedbackRequest {
  /** Unique identifier */
  id: string;
  /** Task ID this feedback belongs to */
  taskId: string;
  /** Session ID that created the request */
  sessionId: string;
  /** Type of feedback requested */
  type: FeedbackType;
  /** Question or message to display */
  question: string;
  /** Additional context for the user */
  context?: string | undefined;
  /** Options for 'options' type feedback */
  options?: FeedbackOption[] | undefined;
  /** Path to HTML content directory for rich feedback */
  contentDir?: string | undefined;
  /** Priority level */
  priority: FeedbackPriority;
  /** Current status */
  status: FeedbackStatus;
  /** When the request was created */
  createdAt: Date;
  /** When the request expires (null for no expiration) */
  expiresAt: Date | null;
  /** Optional timeout in milliseconds */
  timeoutMs?: number | undefined;
  /** Tags for categorization */
  tags?: string[] | undefined;
}

/**
 * A response to a feedback request.
 */
export interface FeedbackResponse {
  /** ID of the feedback request being responded to */
  requestId: string;
  /** The response value */
  value: string;
  /** Selected option ID (for 'options' type) */
  selectedOptionId?: string;
  /** Additional notes from the user */
  notes?: string;
  /** When the response was submitted */
  respondedAt: Date;
  /** Who submitted the response (user ID or 'system') */
  respondedBy: string;
}

/**
 * Complete feedback record with request and response.
 */
export interface FeedbackRecord {
  request: FeedbackRequest;
  response?: FeedbackResponse;
}

// =============================================================================
// Feedback Event Types
// =============================================================================

/**
 * Events emitted by the feedback system.
 */
export type FeedbackEvent =
  | FeedbackRequestedEvent
  | FeedbackRespondedEvent
  | FeedbackExpiredEvent
  | FeedbackWithdrawnEvent;

export interface FeedbackRequestedEvent {
  type: 'feedback_requested';
  request: FeedbackRequest;
  timestamp: Date;
}

export interface FeedbackRespondedEvent {
  type: 'feedback_responded';
  request: FeedbackRequest;
  response: FeedbackResponse;
  timestamp: Date;
}

export interface FeedbackExpiredEvent {
  type: 'feedback_expired';
  request: FeedbackRequest;
  timestamp: Date;
}

export interface FeedbackWithdrawnEvent {
  type: 'feedback_withdrawn';
  request: FeedbackRequest;
  reason: string;
  timestamp: Date;
}

// =============================================================================
// Zod Schemas for Validation
// =============================================================================

/**
 * Schema for creating a feedback request.
 */
export const CreateFeedbackRequestSchema = z.object({
  type: FeedbackType,
  question: z.string().min(1),
  context: z.string().optional(),
  options: z
    .array(
      z.object({
        id: z.string().min(1),
        label: z.string().min(1),
        description: z.string().optional(),
        recommended: z.boolean().optional(),
      }),
    )
    .optional(),
  contentDir: z.string().optional(),
  priority: FeedbackPriority.default('normal'),
  timeoutMs: z.number().int().positive().optional(),
  tags: z.array(z.string()).optional(),
});
export type CreateFeedbackRequest = z.infer<typeof CreateFeedbackRequestSchema>;

/**
 * Schema for submitting a feedback response.
 */
export const SubmitFeedbackResponseSchema = z.object({
  value: z.string(),
  selectedOptionId: z.string().optional(),
  notes: z.string().optional(),
});
export type SubmitFeedbackResponse = z.infer<typeof SubmitFeedbackResponseSchema>;

// =============================================================================
// System Message Types
// =============================================================================

/**
 * System message format for delivering feedback to sessions.
 */
export interface FeedbackSystemMessage {
  type: 'feedback_response';
  feedbackId: string;
  question: string;
  response: string;
  selectedOption?: string | undefined;
  notes?: string | undefined;
  respondedBy: string;
  respondedAt: string;
}

/**
 * Formats a feedback response as a system message for delivery to a session.
 */
export function formatFeedbackSystemMessage(
  request: FeedbackRequest,
  response: FeedbackResponse,
): FeedbackSystemMessage {
  return {
    type: 'feedback_response',
    feedbackId: request.id,
    question: request.question,
    response: response.value,
    selectedOption: response.selectedOptionId
      ? request.options?.find(o => o.id === response.selectedOptionId)?.label
      : undefined,
    notes: response.notes,
    respondedBy: response.respondedBy,
    respondedAt: response.respondedAt.toISOString(),
  };
}

/**
 * Formats a feedback system message as a human-readable string for injection
 * into agent context.
 */
export function formatFeedbackAsText(message: FeedbackSystemMessage): string {
  const lines: string[] = [];

  lines.push('--- FEEDBACK RESPONSE ---');
  lines.push(`Question: ${message.question}`);
  lines.push(`Response: ${message.response}`);

  if (message.selectedOption) {
    lines.push(`Selected Option: ${message.selectedOption}`);
  }

  if (message.notes) {
    lines.push(`Notes: ${message.notes}`);
  }

  lines.push(`Responded by: ${message.respondedBy}`);
  lines.push(`Responded at: ${message.respondedAt}`);
  lines.push('--- END FEEDBACK RESPONSE ---');

  return lines.join('\n');
}
