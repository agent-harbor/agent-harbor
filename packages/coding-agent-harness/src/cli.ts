#!/usr/bin/env node
/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CLI entry point for the coding agent harness.
 *
 * Usage:
 *   coding-agent-harness --task "Fix the bug in auth.ts" --workspace /path/to/repo
 *   coding-agent-harness --task-file task.md --workspace .
 *
 * The CLI is the simplest way to run the harness. For integration with
 * Agent Harbor's task execution pipeline, use the library API directly.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { runAgentLoop, type LlmMessage, type LoopEvent } from './agent-loop.js';

// =============================================================================
// Argument parsing (minimal, no external deps)
// =============================================================================

interface CliArgs {
  task?: string | undefined;
  taskFile?: string | undefined;
  workspace: string;
  contextFile?: string | undefined;
  maxTurns: number;
  llmEndpoint?: string | undefined;
  verbose: boolean;
}

function parseArgs(argv: string[]): CliArgs {
  const args: CliArgs = {
    workspace: process.cwd(),
    maxTurns: 50,
    verbose: false,
  };

  for (let i = 2; i < argv.length; i++) {
    const arg = argv[i];
    switch (arg) {
      case '--task':
        i++;
        args.task = argv[i];
        break;
      case '--task-file':
        i++;
        args.taskFile = argv[i];
        break;
      case '--workspace':
        i++;
        args.workspace = argv[i] ?? process.cwd();
        break;
      case '--context-file':
        i++;
        args.contextFile = argv[i];
        break;
      case '--max-turns':
        i++;
        args.maxTurns = parseInt(argv[i] ?? '50', 10);
        break;
      case '--llm-endpoint':
        i++;
        args.llmEndpoint = argv[i];
        break;
      case '--verbose':
        args.verbose = true;
        break;
      case '--help':
        printHelp();
        process.exit(0);
        break;
      default:
        if (!arg?.startsWith('--')) {
          // Positional argument = task
          args.task = arg;
        } else {
          console.error(`Unknown option: ${arg}`);
          process.exit(1);
        }
    }
  }

  return args;
}

function printHelp(): void {
  console.log(`\
coding-agent-harness — Minimal coding agent powered by cloud LLM web UIs

Usage:
  coding-agent-harness --task "Fix the bug" --workspace /path/to/repo
  coding-agent-harness --task-file task.md --workspace .

Options:
  --task TEXT           Task description (inline)
  --task-file PATH      Read task from file
  --workspace PATH      Workspace root (default: cwd)
  --context-file PATH   Extra context file (e.g., CLAUDE.md)
  --max-turns N         Maximum turns (default: 50)
  --llm-endpoint URL    LLM API endpoint (default: http://localhost:18081)
  --verbose             Verbose logging
  --help                Show this help`);
}

// =============================================================================
// LLM Backend (sends to the browser backend proxy)
// =============================================================================

async function createLlmSender(endpoint: string) {
  return async (messages: LlmMessage[]): Promise<string> => {
    const response = await fetch(`${endpoint}/v1/chat/completions`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        model: 'default',
        messages: messages.map(m => ({ role: m.role, content: m.content })),
        stream: false,
      }),
    });

    if (!response.ok) {
      const body = await response.text();
      throw new Error(`LLM request failed (${response.status}): ${body}`);
    }

    const json = (await response.json()) as {
      choices?: Array<{ message?: { content?: string } }>;
    };
    const content = json.choices?.[0]?.message?.content;
    if (!content) {
      throw new Error('LLM response missing content');
    }
    return content;
  };
}

// =============================================================================
// Event Logger
// =============================================================================

function createEventLogger(verbose: boolean) {
  return (event: LoopEvent) => {
    switch (event.kind) {
      case 'turn_start':
        console.log(`\n=== Turn ${event.turn} ===`);
        break;
      case 'llm_response':
        if (verbose) {
          console.log(`[LLM response in ${event.durationMs}ms]`);
          console.log(event.response.slice(0, 200) + (event.response.length > 200 ? '...' : ''));
        }
        break;
      case 'code_result':
        if (event.result.ok) {
          console.log('[Code executed OK]');
        } else if (event.result.timedOut) {
          console.log('[Code TIMED OUT]');
        } else {
          console.log(`[Code ERROR: ${event.result.error}]`);
        }
        if (event.result.consoleOutput.length > 0 && verbose) {
          for (const line of event.result.consoleOutput.slice(0, 20)) {
            console.log(`  > ${line}`);
          }
        }
        break;
      case 'done':
        console.log(
          `\n=== Done (${event.totalTurns} turns) ===\nStatus: ${event.result.status}\nSummary: ${event.result.summary}`,
        );
        break;
      case 'error':
        console.error(`[Turn ${event.turn} error: ${event.message}]`);
        break;
      case 'max_turns_reached':
        console.log(`\n=== Max turns (${event.turn}) reached ===`);
        break;
    }
  };
}

// =============================================================================
// Main
// =============================================================================

async function main(): Promise<void> {
  const args = parseArgs(process.argv);

  // Resolve task
  let task = args.task;
  if (!task && args.taskFile) {
    task = await fs.readFile(args.taskFile, 'utf-8');
  }
  if (!task) {
    console.error('Error: --task or --task-file is required');
    process.exit(1);
  }

  // Resolve extra context
  let extraContext: string | undefined;
  if (args.contextFile) {
    extraContext = await fs.readFile(args.contextFile, 'utf-8');
  }

  // Resolve workspace
  const workspace = path.resolve(args.workspace);

  // Create LLM sender
  const endpoint = args.llmEndpoint ?? 'http://localhost:18081';
  const sendToLlm = await createLlmSender(endpoint);

  // Run the loop
  const result = await runAgentLoop({
    task,
    workspaceRoot: workspace,
    extraContext,
    maxTurns: args.maxTurns,
    sendToLlm,
    onEvent: createEventLogger(args.verbose),
  });

  // Exit code based on result
  if (result.finalResult?.status === 'solved') {
    process.exit(0);
  } else {
    process.exit(1);
  }
}

main().catch((err: unknown) => {
  console.error('Fatal error:', err);
  process.exit(1);
});
