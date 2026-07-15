/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Core type definitions for the Agent Harbor REST API.
 *
 * These types represent the data structures used in API requests and responses,
 * providing a type-safe interface for interacting with Agent Harbor.
 *
 * @see https://agent-harbor.com/docs/api
 */
// =============================================================================
// Session Event Type Guards
// =============================================================================
/**
 * Type guard for StatusEvent.
 */
export const isStatusEvent = (e) => e.type === 'status';
/**
 * Type guard for LogEvent.
 */
export const isLogEvent = (e) => e.type === 'log';
/**
 * Type guard for ProgressEvent.
 */
export const isProgressEvent = (e) => e.type === 'progress';
/**
 * Type guard for ThinkingEvent.
 */
export const isThinkingEvent = (e) => e.type === 'thinking';
/**
 * Type guard for ToolExecutionEvent.
 */
export const isToolExecutionEvent = (e) => e.type === 'tool_execution';
/**
 * Type guard for FileEditEvent.
 */
export const isFileEditEvent = (e) => e.type === 'file_edit';
/**
 * Type guard for SessionFileReadEvent.
 */
export const isFileReadEvent = (e) => e.type === 'file_read';
/**
 * Type guard for SessionUserInputEvent.
 */
export const isUserInputEvent = (e) => e.type === 'user_input';
/**
 * Type guard for SessionPlanEvent.
 */
export const isPlanEvent = (e) => e.type === 'plan';
/**
 * Type guard for SessionTurnCompleteEvent.
 */
export const isTurnCompleteEvent = (e) => e.type === 'turn_complete';
/**
 * Type guard for SessionDiffEvent.
 */
export const isDiffEvent = (e) => e.type === 'diff';
/**
 * Type guard for SessionErrorEvent.
 */
export const isErrorEvent = (e) => e.type === 'error';
/**
 * Type guard for SubAgentEvent.
 */
export const isSubAgentEvent = (e) => e.type === 'sub_agent';
/**
 * Type guard for DelegationEvent.
 */
export const isDelegationEvent = (e) => e.type === 'delegation';
/**
 * Type guard for OrchestrationEvent.
 */
export const isOrchestrationEvent = (e) => e.type === 'orchestration';
/**
 * Type guard for LlmRequestEvent.
 */
export const isLlmRequestEvent = (e) => e.type === 'llm_request';
/**
 * Type guard for ContextFilesEvent.
 */
export const isContextFilesEvent = (e) => e.type === 'context_files';
/**
 * Type guard for SessionAgentQuestionEvent — a live blocking question the agent
 * parked on. Distinct from an async feedback request: the agent is STOPPED.
 */
export const isAgentQuestionEvent = (e) => e.type === 'agent_question';
/**
 * Type guard for LinkSpansEvent — a click-to-open source-map batch produced by
 * the executor's eager path resolver.
 */
export const isLinkSpansEvent = (e) => e.type === 'link_spans';
//# sourceMappingURL=types.js.map