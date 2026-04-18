/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main agent loop for the cloud harness.
 *
 * The loop:
 * 1. Build system prompt with task, harness API spec, and context
 * 2. Send to cloud LLM (via browser backend proxy or direct API)
 * 3. Extract JavaScript code from the response
 * 4. Execute the code in a sandboxed context with the harness
 * 5. If h.done() was called with status != "continue", stop
 * 6. Otherwise, send the execution result back as a follow-up and repeat
 */

import type { Json, DoneResult, AskSpec } from './harness-types.js';
import {
  HarnessImpl,
  type SayCallback,
  type AskCallback,
  type ContextChangeCallback,
} from './harness-impl.js';
import { buildSystemPrompt, buildFollowUpPrompt } from './system-prompt.js';
import { executeCode, type ExecutionResult } from './code-executor.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Configuration for the agent loop.
 */
export interface AgentLoopConfig {
  /** The programming task to solve. */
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
   * Function to send a prompt to the cloud LLM and get a response.
   * This is the integration point — callers provide their own LLM backend
   * (browser backend proxy, direct API, etc.).
   */
  sendToLlm: (messages: LlmMessage[]) => Promise<string>;

  /** Callback for user-facing messages (h.say). */
  onSay?: SayCallback | undefined;
  /** Callback for user questions (h.ask). */
  onAsk?: AskCallback | undefined;
  /** Callback for context changes (file reads that add to the agent's context). */
  onContextChange?: ContextChangeCallback | undefined;
  /** Callback for each loop event (for logging/UI). */
  onEvent?: ((event: LoopEvent) => void) | undefined;
}

/**
 * A message in the LLM conversation.
 */
export interface LlmMessage {
  role: 'system' | 'user' | 'assistant';
  content: string;
}

/**
 * Events emitted during the agent loop (for logging and UI).
 */
export type LoopEvent =
  | { kind: 'turn_start'; turn: number }
  | { kind: 'llm_request'; messages: LlmMessage[] }
  | { kind: 'llm_response'; response: string; durationMs: number }
  | { kind: 'code_executing'; code: string }
  | { kind: 'code_result'; result: ExecutionResult }
  | { kind: 'done'; result: DoneResult; totalTurns: number }
  | { kind: 'error'; message: string; turn: number }
  | { kind: 'max_turns_reached'; turn: number };

/**
 * Result of running the agent loop.
 */
export interface AgentLoopResult {
  /** The final DoneResult, or null if loop ended without h.done(). */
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
  process.stdout.write(`[agent] ${text}\n`);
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
 * Run the agent loop.
 *
 * Sends the task to the cloud LLM with the harness API spec, executes the
 * returned code, and loops until the LLM calls h.done() with a terminal
 * status or the turn limit is reached.
 */
export async function runAgentLoop(config: AgentLoopConfig): Promise<AgentLoopResult> {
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
      // Try to continue — add error context and ask the LLM to try again
      messages.push({
        role: 'user',
        content: `Error: LLM request failed: ${msg}\nPlease try again. Output only JavaScript. End with h.done(...).`,
      });
      continue;
    }

    emit({ kind: 'llm_response', response: llmResponse, durationMs: Date.now() - llmStart });

    // Record the assistant's response
    messages.push({ role: 'assistant', content: llmResponse });

    // 2. Create harness for this turn (state persists, harness is fresh)
    const harness = new HarnessImpl({
      task: config.task,
      root: config.workspaceRoot,
      state,
      onSay: config.onSay ?? defaultSay,
      onAsk: config.onAsk ?? defaultAsk,
      onContextChange: config.onContextChange,
    });

    // 3. Execute the code
    emit({ kind: 'code_executing', code: llmResponse });

    const execResult = await executeCode(llmResponse, harness, {
      hardTimeoutMs: config.snippetTimeoutMs,
    });

    emit({ kind: 'code_result', result: execResult });

    // 4. Capture updated state
    state = harness.state;

    // 5. Cleanup any lingering processes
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
      `h.done() called: status=${result.doneResult.status}, summary="${result.doneResult.summary}"`,
    );
  } else {
    parts.push(
      'WARNING: h.done() was NOT called. You must call h.done(...) at the end of every snippet.',
    );
  }

  return parts.join('\n');
}
