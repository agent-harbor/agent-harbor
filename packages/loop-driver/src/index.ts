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

  // Start-Up Agent types
  type StartupDecision,
  type PlanningHints,
  type CustomLoopConfig,
  type SpecWritingConfig,
  StartupDecisionSchema,

  // Event types
  type LoopEvent,
  type PhaseChangeEvent,
  type SessionStartEvent,
  type SessionEndEvent,
  type IterationStartEvent,
  type DecisionEvent,
  type ErrorEvent,
  type ProgressEvent,

  // Strategy types (re-exported from types.ts for convenience)
  type StrategyApiClient,
  type StrategySession,
  type StrategyDumpRecorder,
  type CreateTaskRequest as StrategyCreateTaskRequest,
  type CreateTaskResponse as StrategyCreateTaskResponse,
} from './types.js';

// =============================================================================
// Loop Driver
// =============================================================================

export {
  LoopDriver,
  createLoopDriver,
  type LoopEventHandler,
  type DriverStatus,
  type PersistedLoopState,
} from './driver.js';

// =============================================================================
// REST API Client (re-exported from @agent-harbor/rest-client)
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
  type Repository,
  type Runtime,
  type Agent as AgentConfig,
  type Delivery,
  type OutputConfig,
  type ApiError,
} from '@agent-harbor/rest-client';

// =============================================================================
// SSE Client (re-exported from @agent-harbor/sse-client)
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
} from '@agent-harbor/sse-client';

// =============================================================================
// Status File Parser/Writer (re-exported from @agent-harbor/status-file)
// =============================================================================

export {
  // Types
  type StatusFile,
  type Milestone,
  type Deliverable,
  type VerificationEntry,
  type SourceFileEntry,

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
} from '@agent-harbor/status-file';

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

// =============================================================================
// Prompt Templates
// =============================================================================

export {
  // Prompt builders
  buildStartupPrompt,
  buildStaticSection,
  buildRepositorySection,
  buildTaskSection,
  buildMinimalRepositoryContext,

  // Strategy suggestion helpers
  suggestStrategy,

  // Types
  type RepositoryContext,
  type StartupPromptOptions,
} from './prompts/startup-prompt.js';

export {
  // Planning prompt builders
  buildPlanningPrompt,
  buildMinimalPlanningPrompt,
  extractMilestoneSuggestions,
  isValidStatusFilePath,

  // Types
  type PlanningPromptOptions,
} from './prompts/planning-prompt.js';

// =============================================================================
// State Machine
// =============================================================================

export {
  LoopStateMachine,
  createStateMachine,
  createStateMachineForDump,
  readTransitionLog,
  getPhaseDescription,
  getDecisionDescription,
  type SerializableLoopState,
  type StateTransitionEvent,
  type StateMachineConfig,
} from './state-machine.js';

// =============================================================================
// Feedback System
// =============================================================================

export {
  // Types
  type FeedbackType,
  type FeedbackStatus,
  type FeedbackPriority,
  type FeedbackOption,
  type FeedbackRequest,
  type FeedbackResponse,
  type FeedbackRecord,
  type FeedbackEvent,
  type CreateFeedbackRequest,
  type SubmitFeedbackResponse,
  type FeedbackSystemMessage,

  // Manager
  FeedbackManager,
  createFeedbackManager,
  formatFeedbackForStatusFile,
  formatFeedbackSystemMessage,
  formatFeedbackAsText,
  type FeedbackManagerConfig,
  type FeedbackEventHandler,
} from './feedback/index.js';

// =============================================================================
// Agent Prompts
// =============================================================================

export {
  // Implementation prompt
  buildImplementationPrompt,
  buildMinimalImplementationPrompt,
  type ImplementationPromptOptions,

  // Coordinator prompt
  buildCoordinatorPrompt,
  buildMinimalCoordinatorPrompt,
  AVAILABLE_REVIEWERS,
  type CoordinatorPromptOptions,

  // Review prompt
  buildReviewPrompt,
  buildMinimalReviewPrompt,
  getReviewerDisplayName,
  getReviewerDescription,
  type ReviewPromptOptions,
  type ReviewerType,

  // Supervisor prompt
  buildSupervisorPrompt,
  buildMinimalSupervisorPrompt,
  getNextPhaseForDecision,
  type SupervisorPromptOptions,
  type ReviewerOutput,
} from './prompts/index.js';

// =============================================================================
// Execution Strategies
// =============================================================================

export {
  // Strategy implementations
  OneOffStrategy,
  createOneOffStrategy,
  PlanningStrategy,
  createPlanningStrategy,

  // Strategy factory
  getStrategy,
  isStrategyImplemented,
} from './strategies/index.js';

// =============================================================================
// Iterative-Planning Execution Mode (IP-M6)
// =============================================================================

export {
  CRITICAL_PHASES,
  CRITICAL_PHASE_FAILURE_EXIT_CODE,
  IterationModeSchema,
  IterativePlanningBundleSchema,
  IterativePlanningPhase,
  IterativePlanningSubAgentPromptsSchema,
  IterativePlanningSubAgentRoleSchema,
  SUB_AGENT_ROLE_TO_BUNDLE_KEY,
  type IterationMode,
  type IterativePlanningBundle,
  type IterativePlanningEvent,
  type IterativePlanningPhaseEvent,
  type IterativePlanningResult,
  type IterativePlanningSubAgentPrompts,
  type IterativePlanningSubAgentRole,
  type IterativePlanningSubSessionFailureEvent,
  type IterativePlanningTaskStatus,
  hasPlaceholders,
  loadAllSubAgentPrompts,
  loadOuterAgentPrompt,
  loadSubAgentPrompt,
  looksLikePromptBody,
  placeholdersFromBundle,
  resolveTemplatePath,
  substitutePlaceholders,
  IterativePlanningDispatcher,
  createIterativePlanningDispatcher,
  type IterativePlanningDispatcherOptions,
  type IterativePlanningEventSink,
  type IterativePlanningSubSessionSpawner,
  type IterativePlanningTaskSpawner,
  type LoadTemplateOptions,
  type PlaceholderValues,
  type RouteSubSessionRequest,
  type SpawnOrchestratorRequest,
  type SpawnOrchestratorResult,
  type SpawnSubSessionRequest,
  type SpawnSubSessionResult,
} from './iterative-planning/index.js';
