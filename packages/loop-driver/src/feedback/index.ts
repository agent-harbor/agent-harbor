/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feedback module exports.
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M11, M16 milestones
 */

// Types
export type {
  FeedbackType,
  FeedbackStatus,
  FeedbackPriority,
  FeedbackOption,
  FeedbackRequest,
  FeedbackResponse,
  FeedbackRecord,
  FeedbackEvent,
  FeedbackRequestedEvent,
  FeedbackRespondedEvent,
  FeedbackExpiredEvent,
  FeedbackWithdrawnEvent,
  CreateFeedbackRequest,
  SubmitFeedbackResponse,
  FeedbackSystemMessage,
} from './types.js';

export {
  FeedbackType as FeedbackTypeEnum,
  FeedbackStatus as FeedbackStatusEnum,
  FeedbackPriority as FeedbackPriorityEnum,
  CreateFeedbackRequestSchema,
  SubmitFeedbackResponseSchema,
  formatFeedbackSystemMessage,
  formatFeedbackAsText,
} from './types.js';

// Manager
export type { FeedbackManagerConfig, FeedbackEventHandler } from './manager.js';

export { FeedbackManager, createFeedbackManager, formatFeedbackForStatusFile } from './manager.js';
