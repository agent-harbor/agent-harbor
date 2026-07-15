/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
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
export { ApiClient, createApiClient, 
// Browser cookie-session CSRF helpers
CSRF_COOKIE_NAME, CSRF_HEADER, readCookie, 
// Task executor helper functions
isElectronContext, getDefaultTaskExecutor, createNativeExecutor, createAgentHarborExecutor, } from './client.js';
// Re-export error types
export { ApiClientError, TimeoutError, NetworkError } from './errors.js';
// Re-export type guards for session events
export { isStatusEvent, isLogEvent, isProgressEvent, isThinkingEvent, isToolExecutionEvent, isFileEditEvent, isFileReadEvent, isUserInputEvent, isPlanEvent, isTurnCompleteEvent, isDiffEvent, isErrorEvent, isSubAgentEvent, isDelegationEvent, isOrchestrationEvent, isLlmRequestEvent, isContextFilesEvent, isAgentQuestionEvent, isLinkSpansEvent, } from './types.js';
//# sourceMappingURL=index.js.map