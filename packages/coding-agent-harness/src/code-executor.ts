/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sandboxed execution of LLM-generated JavaScript code.
 *
 * The code executor takes a JavaScript string produced by the cloud LLM,
 * runs it in a restricted context with the harness `h` global, and returns
 * the result (including any error or timeout).
 *
 * Security model:
 * - Code runs in the same Node.js process but with a controlled global scope
 * - Only `h` and basic JS builtins are available
 * - File access is restricted to allowed roots (enforced by HarnessImpl)
 * - A hard timeout kills the execution if it runs too long
 *
 * Note: This is NOT a security sandbox against malicious code. The LLM is
 * trusted to produce non-malicious code (it's our agent, not untrusted input).
 * The restrictions exist to prevent accidental damage, not to sandbox adversaries.
 */

import * as vm from 'node:vm';
import type { HarnessImpl } from './harness-impl.js';
import type { DoneResult } from './harness-types.js';

// =============================================================================
// Types
// =============================================================================

export interface ExecutionResult {
  /** Whether the code ran without throwing. */
  ok: boolean;
  /** The DoneResult from h.done(), if called. */
  doneResult: DoneResult | null;
  /** Error message if the code threw. */
  error?: string;
  /** Stack trace if available. */
  stack?: string | undefined;
  /** Whether execution was killed due to timeout. */
  timedOut: boolean;
  /** Execution duration in milliseconds. */
  durationMs: number;
  /** Console output captured during execution. */
  consoleOutput: string[];
}

export interface ExecutorOptions {
  /** Hard timeout for the entire snippet (default: 5 minutes). */
  hardTimeoutMs?: number | undefined;
  /**
   * The global the snippet reaches the harness through (default: `h`). It
   * must be the name the harness's system prompt teaches the model: the
   * manager harness's prompt programs against `m`.
   */
  harnessGlobal?: string | undefined;
}

/** Default hard timeout: 5 minutes. */
const DEFAULT_HARD_TIMEOUT_MS = 300_000;

// =============================================================================
// Code Cleaning
// =============================================================================

/**
 * Clean LLM output that may contain markdown code fences or other formatting.
 * The prompt says "no markdown" but LLMs don't always comply.
 */
export function cleanCode(raw: string): string {
  let code = raw.trim();

  // Strip markdown code fences (```js, ```javascript, ```typescript, ```)
  const fencePattern = /^```(?:js|javascript|typescript|ts)?\s*\n([\s\S]*?)\n\s*```\s*$/;
  const fenceMatch = code.match(fencePattern);
  if (fenceMatch?.[1]) {
    code = fenceMatch[1];
  }

  // Also handle fences that don't end with newline-```
  if (code.startsWith('```')) {
    const firstNewline = code.indexOf('\n');
    if (firstNewline !== -1) {
      code = code.slice(firstNewline + 1);
    }
    if (code.endsWith('```')) {
      code = code.slice(0, -3);
    }
  }

  return code.trim();
}

// =============================================================================
// Executor
// =============================================================================

/**
 * Execute a JavaScript snippet with the harness `h` global.
 *
 * The code is wrapped in an async IIFE to support top-level await,
 * then run in a vm.Context with the harness as the only non-builtin global.
 */
export async function executeCode(
  code: string,
  harness: HarnessImpl,
  opts?: ExecutorOptions,
): Promise<ExecutionResult> {
  const hardTimeout = opts?.hardTimeoutMs ?? DEFAULT_HARD_TIMEOUT_MS;
  const consoleOutput: string[] = [];
  const start = Date.now();

  // Clean the code (strip markdown fences etc.)
  const cleaned = cleanCode(code);

  if (!cleaned) {
    return {
      ok: false,
      doneResult: null,
      error: 'Empty code snippet',
      timedOut: false,
      durationMs: 0,
      consoleOutput: [],
    };
  }

  // Create a sandboxed console that captures output
  const sandboxConsole = {
    log: (...args: unknown[]) => {
      consoleOutput.push(args.map(String).join(' '));
    },
    error: (...args: unknown[]) => {
      consoleOutput.push('[error] ' + args.map(String).join(' '));
    },
    warn: (...args: unknown[]) => {
      consoleOutput.push('[warn] ' + args.map(String).join(' '));
    },
    info: (...args: unknown[]) => {
      consoleOutput.push(args.map(String).join(' '));
    },
  };

  // Create the execution context
  const harnessGlobal = opts?.harnessGlobal ?? 'h';
  const context = vm.createContext({
    [harnessGlobal]: harness,
    console: sandboxConsole,
    // Basic JS globals that code might need
    JSON,
    Math,
    Date,
    RegExp,
    Array,
    Object,
    String,
    Number,
    Boolean,
    Map,
    Set,
    Promise,
    Error,
    TypeError,
    RangeError,
    SyntaxError,
    parseInt,
    parseFloat,
    isNaN,
    isFinite,
    encodeURIComponent,
    decodeURIComponent,
    encodeURI,
    decodeURI,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    Buffer,
    URL,
    URLSearchParams,
    TextEncoder,
    TextDecoder,
    undefined,
    null: null,
    Infinity,
    NaN,
  });

  // Wrap in async IIFE for top-level await support
  const wrappedCode = `(async () => {\n${cleaned}\n})()`;

  try {
    const script = new vm.Script(wrappedCode, {
      filename: 'harness-snippet.js',
    });

    // Run with timeout
    const runPromise = script.runInContext(context, {
      timeout: hardTimeout,
      breakOnSigint: true,
    }) as Promise<unknown>;

    // The script returns a Promise (from the async IIFE).
    // We await it with our own timeout as a safety net.
    await Promise.race([
      runPromise,
      new Promise<never>((_resolve, reject) => {
        setTimeout(
          () => reject(new Error(`Hard timeout: snippet exceeded ${hardTimeout}ms`)),
          hardTimeout + 1000, // slightly longer than vm timeout
        );
      }),
    ]);

    return {
      ok: true,
      doneResult: harness.doneResult,
      timedOut: false,
      durationMs: Date.now() - start,
      consoleOutput,
    };
  } catch (err: unknown) {
    const isTimeout =
      err instanceof Error &&
      (err.message.includes('Script execution timed out') || err.message.includes('Hard timeout'));

    return {
      ok: false,
      doneResult: harness.doneResult,
      error: err instanceof Error ? err.message : String(err),
      stack: err instanceof Error ? err.stack : undefined,
      timedOut: isTimeout,
      durationMs: Date.now() - start,
      consoleOutput,
    };
  }
}
