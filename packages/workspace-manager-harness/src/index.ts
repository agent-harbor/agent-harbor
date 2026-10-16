/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manager Harness — an orchestrating agent for long-horizon task management.
 *
 * The manager harness provides a coordination layer where an LLM can
 * create tasks, spawn and monitor sessions, track milestones, and manage
 * persistent knowledge. Instead of directly manipulating files, the LLM
 * writes JavaScript that orchestrates work via the `m` global.
 *
 * @packageDocumentation
 */

// Core types
export type {
  Json,
  Status,
  DoneResult,
  AskSpec,
  CommonOpts,
  TaskConfig,
  SessionConfig,
  TaskInfo,
  SessionInfo,
  SessionEvent,
  SessionEventStream,
  SearchResult,
  MemoryFile,
  StatusFile,
  ManagerHarness,
} from './harness-types.js';

// Runtime implementation
export {
  ManagerHarnessImpl,
  type CreateTaskFn,
  type CreateSessionFn,
  type SubscribeToSessionFn,
  type SendPromptFn,
  type ListSessionsFn,
  type GetSessionFn,
  type CancelSessionFn,
  type CreateSnapshotFn,
  type SearchSpecsFn,
  type ReadMemoryFilesFn,
  type WriteMemoryFileFn,
  type SayCallback,
  type AskCallback,
  type ManagerHarnessImplConfig,
} from './harness-impl.js';

// System prompt construction
export {
  buildSystemPrompt,
  buildFollowUpPrompt,
  type ManagerPromptOptions,
} from './system-prompt.js';

// Agent loop
export {
  runManagerAgentLoop,
  type ManagerAgentLoopConfig,
  type ManagerAgentLoopResult,
  type LlmMessage,
  type ManagerLoopEvent,
} from './agent-loop.js';

// REST callbacks (TaskOrchestrationSDK sub-sessions with SDK credentials)
export {
  createRestApiCallbacks,
  resolveApiUrl,
  sdkEnvironmentFrom,
  type FetchFn,
  type SdkEnvironment,
} from './rest-callbacks.js';
