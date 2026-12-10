/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main agent loop for the manager harness.
 *
 * The loop:
 * 1. Build system prompt with task, manager harness API spec, and context
 * 2. Send to cloud LLM (via browser backend proxy or direct API)
 * 3. Extract JavaScript code from the response
 * 4. Execute the code in a sandboxed context with the manager harness
 * 5. If m.done() was called with status != "continue", stop
 * 6. Otherwise, send the execution result back as a follow-up and repeat
 */

import type { Json, DoneResult, AskSpec } from './harness-types.js';
import {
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
} from './harness-impl.js';
import { buildSystemPrompt, buildFollowUpPrompt } from './system-prompt.js';
import { executeCode, type ExecutionResult } from '@agent-harbor/coding-agent-harness';

// =============================================================================
// Types
// =============================================================================

/**
 * Configuration for the manager agent loop.
 */
export interface ManagerAgentLoopConfig {
  /** The orchestration task to solve. */
  task: string;
  /** Absolute path to the workspace root. */
  workspaceRoot: string;
  /** Extra context (CLAUDE.md, project description, etc.). */
  extraContext?: string | undefined;
  /** Maximum number of turns before giving up. */
  maxTurns?: number | undefined;
  /** Hard timeout per code snippet (ms). */
  snippetTimeoutMs?: number | undefined;
  /**
   * When true, the harness global `m` carries the shared file APIs
   * (`m.read()` with AGENTS.md enrichment, `m.write()`, `m.ls()`) and the
   * system prompt declares them. Off by default: the manager works through
   * sessions, status and memory files, and the host opts in to direct
   * workspace access.
   */
  includeFileApis?: boolean | undefined;

  /**
   * Function to send a prompt to the cloud LLM and get a response.
   * This is the integration point — callers provide their own LLM backend.
   */
  sendToLlm: (messages: LlmMessage[]) => Promise<string>;

  // REST API callbacks
  createTask?: CreateTaskFn | undefined;
  createSession?: CreateSessionFn | undefined;
  subscribeToSession?: SubscribeToSessionFn | undefined;
  sendPrompt?: SendPromptFn | undefined;
  listSessions?: ListSessionsFn | undefined;
  getSession?: GetSessionFn | undefined;
  cancelSession?: CancelSessionFn | undefined;
  createSnapshot?: CreateSnapshotFn | undefined;
  searchSpecs?: SearchSpecsFn | undefined;
  readMemoryFiles?: ReadMemoryFilesFn | undefined;
  writeMemoryFile?: WriteMemoryFileFn | undefined;

  /** Callback for user-facing messages (m.say). */
  onSay?: SayCallback | undefined;
  /** Callback for user questions (m.ask). */
  onAsk?: AskCallback | undefined;
  /** Callback for each loop event (for logging/UI). */
  onEvent?: ((event: ManagerLoopEvent) => void) | undefined;
}

/**
 * A message in the LLM conversation.
 */
export interface LlmMessage {
  role: 'system' | 'user' | 'assistant';
  content: string;
}

/**
 * Events emitted during the manager agent loop (for logging and UI).
 */
export type ManagerLoopEvent =
  | { kind: 'turn_start'; turn: number }
  | { kind: 'llm_request'; messages: LlmMessage[] }
  | { kind: 'llm_response'; response: string; durationMs: number }
  | { kind: 'code_executing'; code: string }
  | { kind: 'code_result'; result: ExecutionResult }
  | { kind: 'done'; result: DoneResult; totalTurns: number }
  | { kind: 'error'; message: string; turn: number }
  | { kind: 'max_turns_reached'; turn: number };

/**
 * Result of running the manager agent loop.
 */
export interface ManagerAgentLoopResult {
  /** The final DoneResult, or null if loop ended without m.done(). */
  finalResult: DoneResult | null;
  /** Total number of turns executed. */
  totalTurns: number;
  /** Whether the loop ended due to max turns. */
  maxTurnsReached: boolean;
  /** The persistent state after all turns. */
  finalState: Record<string, Json>;
}

// =============================================================================
// Default Callbacks
// =============================================================================

const defaultSay: SayCallback = async (text: string) => {
  process.stdout.write(`[manager] ${text}\n`);
};

const defaultAsk: AskCallback = async (spec: AskSpec) => {
  // In non-interactive mode, return sensible defaults
  switch (spec.kind) {
    case 'text':
      return spec.placeholder ?? '';
    case 'confirm':
      return spec.default ?? true;
    case 'choice':
      return spec.options[0] ?? '';
  }
};

// =============================================================================
// Agent Loop
// =============================================================================

const DEFAULT_MAX_TURNS = 50;

/**
 * Run the manager agent loop.
 *
 * Sends the task to the cloud LLM with the manager harness API spec,
 * executes the returned code, and loops until the LLM calls m.done() with
 * a terminal status or the turn limit is reached.
 */
export async function runManagerAgentLoop(
  config: ManagerAgentLoopConfig,
): Promise<ManagerAgentLoopResult> {
  const maxTurns = config.maxTurns ?? DEFAULT_MAX_TURNS;
  const emit = config.onEvent ?? (() => {});

  // Persistent state across turns
  let state: Record<string, Json> = {};

  // Build the conversation messages
  const messages: LlmMessage[] = [];

  // System prompt (sent once)
  const systemPrompt = buildSystemPrompt({
    task: config.task,
    workspaceRoot: config.workspaceRoot,
    extraContext: config.extraContext,
    includeFileApis: config.includeFileApis,
  });
  messages.push({ role: 'system', content: systemPrompt });

  for (let turn = 1; turn <= maxTurns; turn++) {
    emit({ kind: 'turn_start', turn });

    // 1. Send to LLM
    const llmStart = Date.now();
    emit({ kind: 'llm_request', messages });

    let llmResponse: string;
    try {
      llmResponse = await config.sendToLlm(messages);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      emit({ kind: 'error', message: `LLM request failed: ${msg}`, turn });
      messages.push({
        role: 'user',
        content: `Error: LLM request failed: ${msg}\nPlease try again. Output only JavaScript. End with m.done(...).`,
      });
      continue;
    }

    emit({ kind: 'llm_response', response: llmResponse, durationMs: Date.now() - llmStart });

    // Record the assistant's response
    messages.push({ role: 'assistant', content: llmResponse });

    // 2. Create manager harness for this turn (state persists, harness is fresh)
    const harness = new ManagerHarnessImpl({
      task: config.task,
      root: config.workspaceRoot,
      state,
      createTask: config.createTask,
      createSession: config.createSession,
      subscribeToSession: config.subscribeToSession,
      sendPrompt: config.sendPrompt,
      listSessions: config.listSessions,
      getSession: config.getSession,
      cancelSession: config.cancelSession,
      createSnapshot: config.createSnapshot,
      searchSpecs: config.searchSpecs,
      readMemoryFiles: config.readMemoryFiles,
      writeMemoryFile: config.writeMemoryFile,
      onSay: config.onSay ?? defaultSay,
      onAsk: config.onAsk ?? defaultAsk,
      includeFileApis: config.includeFileApis,
    });

    // 3. Execute the code with `m` as the global
    emit({ kind: 'code_executing', code: llmResponse });

    // The manager's system prompt programs against `m`; the executor's
    // default global is the coding harness's `h`, under which every manager
    // snippet failed with "m is not defined".
    const execResult = await executeCode(llmResponse, harness as never, {
      hardTimeoutMs: config.snippetTimeoutMs,
      harnessGlobal: 'm',
    });

    emit({ kind: 'code_result', result: execResult });

    // 4. Capture updated state
    state = harness.state;

    // 5. Cleanup active streams
    await harness.cleanup();

    // 6. Check result
    const doneResult = execResult.doneResult;

    if (doneResult && doneResult.status !== 'continue') {
      // Terminal status — we're done
      emit({ kind: 'done', result: doneResult, totalTurns: turn });
      return {
        finalResult: doneResult,
        totalTurns: turn,
        maxTurnsReached: false,
        finalState: state,
      };
    }

    // 7. Build follow-up prompt for the next turn
    const executionSummary = formatExecutionSummary(execResult);
    const followUp = buildFollowUpPrompt({
      executionResult: executionSummary,
      state,
      turnNumber: turn,
      hadError: !execResult.ok,
      errorMessage: execResult.error,
    });

    messages.push({ role: 'user', content: followUp });
  }

  // Max turns reached
  emit({ kind: 'max_turns_reached', turn: maxTurns });
  return {
    finalResult: null,
    totalTurns: maxTurns,
    maxTurnsReached: true,
    finalState: state,
  };
}

/**
 * Format an execution result as a human-readable summary for the follow-up prompt.
 */
function formatExecutionSummary(result: ExecutionResult): string {
  const parts: string[] = [];

  if (result.ok) {
    parts.push('Execution: OK');
  } else if (result.timedOut) {
    parts.push('Execution: TIMED OUT');
  } else {
    parts.push(`Execution: ERROR — ${result.error}`);
  }

  if (result.consoleOutput.length > 0) {
    // Limit console output to prevent context blowup
    const maxLines = 100;
    const lines = result.consoleOutput.slice(0, maxLines);
    parts.push(`Console output:\n${lines.join('\n')}`);
    if (result.consoleOutput.length > maxLines) {
      parts.push(`... (${result.consoleOutput.length - maxLines} more lines truncated)`);
    }
  }

  if (result.doneResult) {
    parts.push(
      `m.done() called: status=${result.doneResult.status}, summary="${result.doneResult.summary}"`,
    );
  } else {
    parts.push(
      'WARNING: m.done() was NOT called. You must call m.done(...) at the end of every snippet.',
    );
  }

  return parts.join('\n');
}
