/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main exports for the Loop Driver package.
 *
 * This package provides the TypeScript implementation of the Long-Horizon
 * Loop Driver for executing multi-milestone tasks through an iterative
 * agent orchestration loop.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 *
 * @example
 * ```typescript
 * import { createLoopDriver, type LoopConfig } from '@agent-harbor/loop-driver';
 *
 * const config: LoopConfig = {
 *   apiBaseUrl: 'http://localhost:8080/api/v1',
 *   workspace: '/path/to/workspace',
 *   prompt: 'Implement feature X',
 *   dumpDir: '/path/to/dump',
 * };
 *
 * const driver = createLoopDriver(config);
 *
 * driver.onEvent((event) => {
 *   console.log('Event:', event);
 * });
 *
 * const result = await driver.run();
 * console.log('Result:', result);
 * ```
 */

// =============================================================================
// Core Types
// =============================================================================

export {
  // Strategy and phase enums
  Strategy,
  LoopPhase,
  SessionRole,
  SupervisorDecision,

  // Configuration
  LoopConfigSchema,
  type LoopConfig,

  // State and result
  type LoopState,
  type LoopResult,
  type PhaseTransition,

  // Session types
  type LoopSession,
  type StartupDecision,

  // Status file types
  type StatusFile,
  type Milestone,
  type Deliverable,
  type VerificationEntry,
  type SourceFileEntry,

  // Event types
  type LoopEvent,
  type PhaseChangeEvent,
  type SessionStartEvent,
  type SessionEndEvent,
  type IterationStartEvent,
  type DecisionEvent,
  type ErrorEvent,
  type ProgressEvent,

  // API types
  type Repository,
  type Runtime,
  type AgentConfig,
  type Delivery,
  type OutputConfig,
  type ApiError,
} from './types.js';

// =============================================================================
// Loop Driver
// =============================================================================

export { LoopDriver, createLoopDriver, type LoopEventHandler } from './driver.js';

// =============================================================================
// REST API Client
// =============================================================================

export {
  ApiClient,
  createApiClient,
  ApiClientError,
  type CreateTaskRequest,
  type CreateTaskResponse,
  type Session,
  type SessionStatus,
  type SessionsListResponse,
  type SessionEvent,
  type StatusEvent,
  type LogEvent,
  type ThinkingEvent,
  type ToolExecutionEvent,
  type FileEditEvent,
  type LogEntry,
  type LogsResponse,
  type AgentType,
  type RuntimeType,
} from './api/client.js';

// =============================================================================
// SSE Client
// =============================================================================

export {
  SSEClient,
  createSSEClient,
  waitForSessionCompletion,
  collectSessionEvents,
  type SSEEventType,
  type SessionEventHandler,
  type ConnectionEventHandler,
  type SSEClientOptions,
} from './api/sse.js';

// =============================================================================
// Status File Parser/Writer
// =============================================================================

export {
  // Parser
  parseStatusFile,
  parseStatusFileFromPath,
  StatusFileParseError,

  // Parser utilities
  getCurrentMilestone,
  getNextMilestone,
  areAllDeliverablesCompleted,
  areAllTestsPassing,
  isMilestoneReady,
} from './status-file/parser.js';

export {
  // Writer
  writeStatusFile,
  writeStatusFileToPath,

  // Writer utilities
  updateDocumentProperties,
  updateLastUpdated,
  updateMilestone,
  markDeliverableCompleted,
  updateVerificationStatus,
  advanceToNextMilestone,
  addOutstandingTask,
  removeOutstandingTask,
  addKeySourceFile,
  updateImplementationDetails,
  appendImplementationDetails,
} from './status-file/writer.js';

// =============================================================================
// Dump Recording
// =============================================================================

export {
  DumpRecorder,
  createDumpRecorder,
  createDumpPath,
  type ApiRequestRecord,
  type ApiResponseRecord,
  type SessionResult,
} from './dump/recorder.js';

export { generateSummary, readSummary } from './dump/summary.js';
