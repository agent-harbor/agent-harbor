/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * @agent-harbor/rest-client - Shared REST API client for Agent Harbor.
 *
 * This package provides a typed client for interacting with the Agent Harbor
 * REST API, including task creation, session management, and metadata operations.
 *
 * @example
 * ```typescript
 * import { createApiClient, ApiClientError } from '@agent-harbor/rest-client';
 *
 * const client = createApiClient('http://localhost:8080/api/v1');
 *
 * try {
 *   const response = await client.createTask({
 *     prompt: 'Fix the bug',
 *     repo: { mode: 'git', url: 'https://github.com/example/repo' },
 *     runtime: { type: 'devcontainer' },
 *     agent: { type: 'claude-code', version: 'latest' },
 *     output: { format: 'stream-json', flavor: 'ah' },
 *   });
 *   console.log('Created sessions:', response.session_ids);
 * } catch (error) {
 *   if (error instanceof ApiClientError) {
 *     console.error('API error:', error.message);
 *   }
 * }
 * ```
 *
 * @packageDocumentation
 */

// Re-export client class and factory function
export {
  ApiClient,
  createApiClient,
  // Task executor helper functions
  isElectronContext,
  getDefaultTaskExecutor,
  createNativeExecutor,
  createAgentHarborExecutor,
} from './client.js';
export type { ApiClientOptions } from './client.js';

// Re-export error types
export { ApiClientError, TimeoutError, NetworkError } from './errors.js';
export type { ApiError } from './errors.js';

// Re-export all types
export type {
  // Task executor types
  TaskExecutorEngine,
  NodejsInterpreter,
  TaskExecutorRequest,
  // Configuration types
  Repository,
  Runtime,
  Agent,
  Delivery,
  OutputConfig,
  // Task types
  CreateTaskRequest,
  CreateTaskResponse,
  // Session types
  SessionStatus,
  Session,
  SessionsListResponse,
  VcsConfig,
  CreateSessionRequest,
  CreateSessionResponse,
  // Event types
  SessionEvent,
  StatusEvent,
  LogEvent,
  ProgressEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
  SessionPlanEvent,
  SessionPlanEntry,
  PlanPriority,
  PlanStatus,
  SessionTurnCompleteEvent,
  SessionDiffEvent,
  SessionErrorEvent,
  SubAgentEvent,
  DelegationEvent,
  OrchestrationEvent,
  OutputMetrics,
  PipelineStage,
  SessionEventHandler,
  // Log types
  LogEntry,
  LogsResponse,
  // Metadata types
  AgentType,
  RuntimeType,
  RepositoryItem,
  RepositoriesListResponse,
  // Draft types
  DraftCreate,
  DraftTask,
  DraftUpdate,
  // Feedback types
  FeedbackPriority,
  FeedbackType,
  FeedbackOption,
  FeedbackRequest,
  FeedbackResponse,
  // Executor types (M12)
  OsExecutorCount,
  ExecutorSummaryResponse,
  // Fleet availability types (M12.3)
  OsAvailability,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  // Milestone progress types (M13)
  DeliverableCounts,
  VerificationCounts,
  MilestoneDetail,
  MilestoneSummary,
  MilestoneFileProgress,
  PendingFeedbackItem,
  MilestoneProgressResponse,
  // Feedback list/respond types (REST API)
  FeedbackStatus,
  FeedbackLinks,
  FeedbackResponseItem,
  FeedbackListResponse,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  // Semantic search types
  SemanticSearchStatusResponse,
  SemanticSearchRequest,
  SemanticSearchResponse,
  DocumentMeta,
  MatchType,
  RankedResult,
  // Task diff types
  TaskDiffResponse,
} from './types.js';

// Re-export type guards for session events
export {
  isStatusEvent,
  isLogEvent,
  isProgressEvent,
  isThinkingEvent,
  isToolExecutionEvent,
  isFileEditEvent,
  isFileReadEvent,
  isUserInputEvent,
  isPlanEvent,
  isTurnCompleteEvent,
  isDiffEvent,
  isErrorEvent,
  isSubAgentEvent,
  isDelegationEvent,
  isOrchestrationEvent,
} from './types.js';
