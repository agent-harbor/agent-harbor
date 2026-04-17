/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Delegating Harness — an orchestrating agent that coordinates sub-agents.
 *
 * The delegating harness provides a coordination layer where an LLM can
 * spawn, monitor, and collect results from multiple coding sub-agents.
 * Instead of directly manipulating files, the LLM writes JavaScript that
 * delegates work to independent sub-agents via the `d` global.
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
  SubAgentConfig,
  ReportFunctionDef,
  SubAgentStatus,
  SubAgentHandle,
  SubAgentResult,
  SubAgentProgress,
  DelegatingHarness,
} from './harness-types.js';

// Runtime implementation
export {
  DelegatingHarnessImpl,
  type CreateSessionFn,
  type SubscribeToSessionFn,
  type CancelSessionFn,
  type SayCallback,
  type AskCallback,
  type DelegatingHarnessImplConfig,
} from './harness-impl.js';

// System prompt construction
export {
  buildSystemPrompt,
  buildFollowUpPrompt,
  type DelegatingPromptOptions,
} from './system-prompt.js';

// Agent loop
export {
  runDelegatingAgentLoop,
  type DelegatingAgentLoopConfig,
  type DelegatingAgentLoopResult,
  type LlmMessage,
  type DelegatingLoopEvent,
} from './agent-loop.js';
