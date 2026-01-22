/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feedback Manager for handling human-in-the-loop feedback during loop execution.
 *
 * The FeedbackManager is responsible for:
 * - Creating and tracking feedback requests
 * - Polling for pending feedback responses
 * - Delivering feedback to sessions via system messages
 * - Handling feedback timeouts
 * - Recording feedback to status file
 *
 * Feedback Flow:
 * 1. Agent creates feedback request via loop driver
 * 2. Request is stored in REST API database
 * 3. User responds via WebUI or CLI
 * 4. FeedbackManager polls for responses before each phase
 * 5. Response is delivered to session as system message
 * 6. Feedback is recorded in status file for audit trail
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M11, M16 milestones
 */

import * as crypto from 'node:crypto';
import type { ApiClient } from '@agent-harbor/rest-client';
import type {
  FeedbackRequest,
  FeedbackResponse,
  FeedbackRecord,
  FeedbackEvent,
  CreateFeedbackRequest,
} from './types.js';
import { formatFeedbackSystemMessage, formatFeedbackAsText } from './types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Configuration for the FeedbackManager.
 */
export interface FeedbackManagerConfig {
  /** Task ID for this loop execution */
  taskId: string;
  /** Polling interval for checking pending feedback (ms) */
  pollIntervalMs?: number;
  /** Default timeout for feedback requests (ms) */
  defaultTimeoutMs?: number;
  /** Whether to enable automatic polling */
  enableAutoPolling?: boolean;
}

/**
 * Event handler for feedback events.
 */
export type FeedbackEventHandler = (event: FeedbackEvent) => void;

// =============================================================================
// FeedbackManager Implementation
// =============================================================================

/**
 * Manages feedback requests and responses for loop execution.
 *
 * Provides methods to create feedback requests, check for pending responses,
 * and deliver feedback to sessions.
 *
 * @example
 * ```typescript
 * const manager = new FeedbackManager(apiClient, {
 *   taskId: 'task-123',
 *   pollIntervalMs: 5000,
 * });
 *
 * // Check for pending feedback before each phase
 * const pending = await manager.checkPendingFeedback();
 * if (pending.length > 0) {
 *   // Deliver to session
 *   for (const feedback of pending) {
 *     await manager.deliverFeedback(sessionId, feedback);
 *   }
 * }
 *
 * // Create a new feedback request
 * const request = await manager.createRequest({
 *   type: 'options',
 *   question: 'Which approach should I use?',
 *   options: [
 *     { id: 'a', label: 'Approach A' },
 *     { id: 'b', label: 'Approach B' },
 *   ],
 * });
 * ```
 */
export class FeedbackManager {
  private readonly apiClient: ApiClient;
  private readonly config: Required<FeedbackManagerConfig>;
  private readonly pendingRequests: Map<string, FeedbackRequest> = new Map();
  private readonly completedRecords: FeedbackRecord[] = [];
  private eventHandlers: FeedbackEventHandler[] = [];
  private pollingInterval: NodeJS.Timeout | null = null;
  private currentSessionId: string | null = null;

  /**
   * Creates a new FeedbackManager.
   *
   * @param apiClient - REST API client for feedback operations
   * @param config - Manager configuration
   */
  constructor(apiClient: ApiClient, config: FeedbackManagerConfig) {
    this.apiClient = apiClient;
    this.config = {
      taskId: config.taskId,
      pollIntervalMs: config.pollIntervalMs ?? 5000,
      defaultTimeoutMs: config.defaultTimeoutMs ?? 3600000, // 1 hour default
      enableAutoPolling: config.enableAutoPolling ?? false,
    };

    if (this.config.enableAutoPolling) {
      this.startPolling();
    }
  }

  /**
   * Sets the current session ID for feedback delivery.
   *
   * @param sessionId - Current session ID
   */
  setCurrentSession(sessionId: string | null): void {
    this.currentSessionId = sessionId;
  }

  /**
   * Creates a new feedback request.
   *
   * @param request - Feedback request data
   * @param sessionId - Session ID creating the request (uses current if not specified)
   * @returns Created feedback request
   */
  async createRequest(
    request: CreateFeedbackRequest,
    sessionId?: string,
  ): Promise<FeedbackRequest> {
    const effectiveSessionId = sessionId ?? this.currentSessionId;
    if (!effectiveSessionId) {
      throw new Error('No session ID available for feedback request');
    }

    const now = new Date();
    const timeoutMs = request.timeoutMs ?? this.config.defaultTimeoutMs;

    const feedbackRequest: FeedbackRequest = {
      id: this.generateRequestId(),
      taskId: this.config.taskId,
      sessionId: effectiveSessionId,
      type: request.type,
      question: request.question,
      context: request.context,
      options: request.options,
      contentDir: request.contentDir,
      priority: request.priority,
      status: 'pending',
      createdAt: now,
      expiresAt: new Date(now.getTime() + timeoutMs),
      timeoutMs,
      tags: request.tags,
    };

    // Store locally
    this.pendingRequests.set(feedbackRequest.id, feedbackRequest);

    // Submit to REST API
    try {
      await this.submitRequestToApi(feedbackRequest);
    } catch (error) {
      // Remove from local store if API submission fails
      this.pendingRequests.delete(feedbackRequest.id);
      throw error;
    }

    // Emit event
    this.emit({
      type: 'feedback_requested',
      request: feedbackRequest,
      timestamp: now,
    });

    return feedbackRequest;
  }

  /**
   * Checks for pending feedback responses.
   *
   * Queries the REST API for feedback that has been answered but not yet
   * delivered to the session.
   *
   * @returns Array of feedback records with responses
   */
  async checkPendingFeedback(): Promise<FeedbackRecord[]> {
    const answered: FeedbackRecord[] = [];

    for (const [id, request] of this.pendingRequests) {
      // Check for expiration
      if (request.expiresAt && new Date() > request.expiresAt) {
        request.status = 'expired';
        this.pendingRequests.delete(id);
        this.emit({
          type: 'feedback_expired',
          request,
          timestamp: new Date(),
        });
        continue;
      }

      // Check API for response
      try {
        const response = await this.fetchResponseFromApi(id);
        if (response) {
          request.status = 'answered';
          this.pendingRequests.delete(id);

          const record: FeedbackRecord = { request, response };
          this.completedRecords.push(record);
          answered.push(record);

          this.emit({
            type: 'feedback_responded',
            request,
            response,
            timestamp: new Date(),
          });
        }
      } catch {
        // Ignore API errors, will retry on next poll
      }
    }

    return answered;
  }

  /**
   * Delivers feedback to a session.
   *
   * Sends the feedback response as a system message to the specified session.
   *
   * @param sessionId - Session ID to deliver to
   * @param record - Feedback record with response
   */
  async deliverFeedback(sessionId: string, record: FeedbackRecord): Promise<void> {
    if (!record.response) {
      throw new Error('Cannot deliver feedback without response');
    }

    const message = formatFeedbackSystemMessage(record.request, record.response);
    const text = formatFeedbackAsText(message);

    // Send as follow-up message to session
    await this.apiClient.sendMessage(sessionId, text);
  }

  /**
   * Delivers all pending answered feedback to the current session.
   *
   * @returns Number of feedback items delivered
   */
  async deliverAllPendingFeedback(): Promise<number> {
    if (!this.currentSessionId) {
      return 0;
    }

    const answered = await this.checkPendingFeedback();
    for (const record of answered) {
      await this.deliverFeedback(this.currentSessionId, record);
    }

    return answered.length;
  }

  /**
   * Waits for a specific feedback request to be answered.
   *
   * @param requestId - Feedback request ID
   * @param timeoutMs - Maximum time to wait (uses request timeout if not specified)
   * @returns Feedback response or null if timed out
   */
  async waitForResponse(requestId: string, timeoutMs?: number): Promise<FeedbackResponse | null> {
    const request = this.pendingRequests.get(requestId);
    if (!request) {
      // Check if already completed
      const completed = this.completedRecords.find(r => r.request.id === requestId);
      return completed?.response ?? null;
    }

    const timeout = timeoutMs ?? request.timeoutMs ?? this.config.defaultTimeoutMs;
    const deadline = Date.now() + timeout;

    while (Date.now() < deadline) {
      const records = await this.checkPendingFeedback();
      const record = records.find(r => r.request.id === requestId);
      if (record?.response) {
        return record.response;
      }

      // Wait before next poll
      await this.sleep(this.config.pollIntervalMs);
    }

    // Timeout reached
    return null;
  }

  /**
   * Withdraws a pending feedback request.
   *
   * @param requestId - Request ID to withdraw
   * @param reason - Reason for withdrawal
   */
  async withdrawRequest(requestId: string, reason: string): Promise<void> {
    const request = this.pendingRequests.get(requestId);
    if (!request) {
      return; // Already processed
    }

    request.status = 'withdrawn';
    this.pendingRequests.delete(requestId);

    // Notify API
    try {
      await this.withdrawRequestFromApi(requestId);
    } catch {
      // Ignore API errors
    }

    this.emit({
      type: 'feedback_withdrawn',
      request,
      reason,
      timestamp: new Date(),
    });
  }

  /**
   * Gets all completed feedback records.
   *
   * @returns Array of completed feedback records
   */
  getCompletedRecords(): FeedbackRecord[] {
    return [...this.completedRecords];
  }

  /**
   * Gets all pending requests.
   *
   * @returns Array of pending feedback requests
   */
  getPendingRequests(): FeedbackRequest[] {
    return Array.from(this.pendingRequests.values());
  }

  /**
   * Checks if there are any pending feedback requests.
   *
   * @returns true if there are pending requests
   */
  hasPendingRequests(): boolean {
    return this.pendingRequests.size > 0;
  }

  /**
   * Registers an event handler.
   *
   * @param handler - Event handler function
   * @returns Function to unregister the handler
   */
  onEvent(handler: FeedbackEventHandler): () => void {
    this.eventHandlers.push(handler);
    return () => {
      const index = this.eventHandlers.indexOf(handler);
      if (index >= 0) {
        this.eventHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Starts automatic polling for feedback responses.
   */
  startPolling(): void {
    if (this.pollingInterval) {
      return; // Already polling
    }

    this.pollingInterval = setInterval(() => {
      void this.checkPendingFeedback();
    }, this.config.pollIntervalMs);
  }

  /**
   * Stops automatic polling.
   */
  stopPolling(): void {
    if (this.pollingInterval) {
      clearInterval(this.pollingInterval);
      this.pollingInterval = null;
    }
  }

  /**
   * Cleans up resources.
   */
  dispose(): void {
    this.stopPolling();
    this.eventHandlers = [];
  }

  // ===========================================================================
  // Private Methods
  // ===========================================================================

  /**
   * Generates a unique request ID.
   */
  private generateRequestId(): string {
    return `fb-${Date.now()}-${crypto.randomBytes(4).toString('hex')}`;
  }

  /**
   * Emits an event to all handlers.
   */
  private emit(event: FeedbackEvent): void {
    for (const handler of this.eventHandlers) {
      try {
        handler(event);
      } catch (error) {
        console.error('[FeedbackManager] Error in event handler:', error);
      }
    }
  }

  /**
   * Submits a feedback request to the REST API.
   */
  private async submitRequestToApi(_request: FeedbackRequest): Promise<void> {
    // TODO: Implement when M11 feedback API is available
    // For now, this is a no-op - feedback will be stored locally only
    //
    // When implemented:
    // await this.apiClient.createFeedback(this.config.taskId, {
    //   type: request.type,
    //   question: request.question,
    //   ...
    // });
  }

  /**
   * Fetches a feedback response from the REST API.
   */
  private async fetchResponseFromApi(_requestId: string): Promise<FeedbackResponse | null> {
    // TODO: Implement when M11 feedback API is available
    // For now, return null - no external responses
    //
    // When implemented:
    // const response = await this.apiClient.getFeedbackResponse(this.config.taskId, requestId);
    // return response;
    return null;
  }

  /**
   * Withdraws a feedback request from the REST API.
   */
  private async withdrawRequestFromApi(_requestId: string): Promise<void> {
    // TODO: Implement when M11 feedback API is available
    //
    // When implemented:
    // await this.apiClient.withdrawFeedback(this.config.taskId, requestId);
  }

  /**
   * Sleep helper for polling.
   */
  private sleep(ms: number): Promise<void> {
    return new Promise(resolve => setTimeout(resolve, ms));
  }
}

// =============================================================================
// Factory Functions
// =============================================================================

/**
 * Creates a new FeedbackManager.
 *
 * @param apiClient - REST API client
 * @param config - Manager configuration
 * @returns Configured FeedbackManager
 */
export function createFeedbackManager(
  apiClient: ApiClient,
  config: FeedbackManagerConfig,
): FeedbackManager {
  return new FeedbackManager(apiClient, config);
}

/**
 * Formats feedback records for status file inclusion.
 *
 * Creates org-mode formatted text for the Feedback Log section.
 *
 * @param records - Feedback records to format
 * @returns Org-mode formatted string
 */
export function formatFeedbackForStatusFile(records: FeedbackRecord[]): string {
  if (records.length === 0) {
    return '';
  }

  const lines: string[] = [];
  lines.push('* Feedback Log');
  lines.push('');

  for (const record of records) {
    const { request, response } = record;
    const status = response ? 'answered' : request.status;

    lines.push(`** ${request.question}`);
    lines.push('   :PROPERTIES:');
    lines.push(`   :feedback_id: ${request.id}`);
    lines.push(`   :type: ${request.type}`);
    lines.push(`   :priority: ${request.priority}`);
    lines.push(`   :status: ${status}`);
    lines.push(`   :created_at: ${request.createdAt.toISOString()}`);
    if (response) {
      lines.push(`   :responded_at: ${response.respondedAt.toISOString()}`);
      lines.push(`   :responded_by: ${response.respondedBy}`);
    }
    lines.push('   :END:');
    lines.push('');

    if (request.context) {
      lines.push('*** Context');
      lines.push(`    ${request.context}`);
      lines.push('');
    }

    if (request.options && request.options.length > 0) {
      lines.push('*** Options');
      for (const option of request.options) {
        const marker = response?.selectedOptionId === option.id ? '[X]' : '[ ]';
        const rec = option.recommended ? ' (recommended)' : '';
        lines.push(`    - ${marker} ${option.label}${rec}`);
        if (option.description) {
          lines.push(`          ${option.description}`);
        }
      }
      lines.push('');
    }

    if (response) {
      lines.push('*** Response');
      lines.push(`    ${response.value}`);
      if (response.notes) {
        lines.push('');
        lines.push('*** Notes');
        lines.push(`    ${response.notes}`);
      }
      lines.push('');
    }
  }

  return lines.join('\n');
}
