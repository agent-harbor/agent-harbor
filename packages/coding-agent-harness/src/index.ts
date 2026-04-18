/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Cloud Harness — a minimal coding agent powered by cloud LLM web UIs.
 *
 * The cloud harness provides a tight integration between Agent Harbor's
 * execution infrastructure and cloud LLM services (Claude, ChatGPT, Gemini, etc.).
 * Instead of traditional tool-use protocols, it asks the LLM to produce
 * JavaScript code that controls a sandboxed harness API.
 *
 * @packageDocumentation
 */

// Core types
export type {
  Json,
  Status,
  RunResult,
  ProcStatus,
  AskSpec,
  CommonOpts,
  RunOpts,
  StartOpts,
  WriteOpts,
  LsOpts,
  DoneResult,
  ProcessHandle,
  Harness,
} from './harness-types.js';

// Runtime implementation
export { HarnessImpl, type SayCallback, type AskCallback } from './harness-impl.js';

// System prompt construction
export { buildSystemPrompt, buildFollowUpPrompt, type PromptOptions } from './system-prompt.js';

// Code execution
export {
  executeCode,
  cleanCode,
  type ExecutionResult,
  type ExecutorOptions,
} from './code-executor.js';

// Agent loop
export {
  runAgentLoop,
  type AgentLoopConfig,
  type AgentLoopResult,
  type LlmMessage,
  type LoopEvent,
} from './agent-loop.js';

// ACP integration
export { AcpLlmAdapter, type AcpLlmAdapterConfig } from './acp-llm-adapter.js';
export { AcpServerEmitter, type AcpServerConfig } from './acp-server.js';

// File APIs and context tracking
export { ContextTracker, type ContextFileEntry } from './context-tracker.js';
export { findAgentsMdFiles, extractGuideReferences, type FileReferences } from './agents-md.js';
export { enrichedRead, type FileApisConfig } from './file-apis.js';
