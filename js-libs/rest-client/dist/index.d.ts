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
export { ApiClient, createApiClient, isElectronContext, getDefaultTaskExecutor, createNativeExecutor, createAgentHarborExecutor, } from './client.js';
export type { ApiClientOptions } from './client.js';
export { ApiClientError, TimeoutError, NetworkError } from './errors.js';
export type { ApiError } from './errors.js';
export type { TaskExecutorEngine, NodejsInterpreter, TaskExecutorRequest, Repository, Runtime, Agent, Delivery, OutputConfig, CreateTaskRequest, CreateTaskResponse, SessionStatus, Session, SessionsListResponse, VcsConfig, CreateSessionRequest, CreateSessionResponse, SessionEvent, StatusEvent, LogEvent, ProgressEvent, ThinkingEvent, ToolExecutionEvent, FileEditEvent, SessionFileReadEvent, SessionUserInputEvent, SessionPlanEvent, SessionPlanEntry, PlanPriority, PlanStatus, SessionTurnCompleteEvent, SessionDiffEvent, SessionErrorEvent, OutputMetrics, PipelineStage, SessionEventHandler, LogEntry, LogsResponse, AgentType, RuntimeType, RepositoryItem, RepositoriesListResponse, DraftCreate, DraftTask, DraftUpdate, FeedbackPriority, FeedbackType, FeedbackOption, FeedbackRequest, FeedbackResponse, } from './types.js';
export { isStatusEvent, isLogEvent, isProgressEvent, isThinkingEvent, isToolExecutionEvent, isFileEditEvent, isFileReadEvent, isUserInputEvent, isPlanEvent, isTurnCompleteEvent, isDiffEvent, isErrorEvent, } from './types.js';
//# sourceMappingURL=index.d.ts.map