#!/usr/bin/env node
/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CLI entry point for the manager harness.
 *
 * Usage:
 *   manager-harness --task "Orchestrate feature implementation" --workspace /path/to/repo
 *   manager-harness --task "Fix the bug" --workspace . --api-url http://localhost:8374/api/v1
 *
 * The CLI is the simplest way to run the manager harness. For integration with
 * Agent Harbor's task execution pipeline, use the library API directly.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { runManagerAgentLoop, type LlmMessage, type ManagerLoopEvent } from './agent-loop.js';
import type { SessionConfig, SessionInfo } from './harness-types.js';

// =============================================================================
// Argument parsing (minimal, no external deps)
// =============================================================================

interface CliArgs {
  task?: string | undefined;
  taskFile?: string | undefined;
  workspace: string;
  apiUrl?: string | undefined;
  llmEndpoint?: string | undefined;
  parentSessionId?: string | undefined;
  maxTurns: number;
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
      case '--api-url':
        i++;
        args.apiUrl = argv[i];
        break;
      case '--llm-endpoint':
        i++;
        args.llmEndpoint = argv[i];
        break;
      case '--parent-session-id':
        i++;
        args.parentSessionId = argv[i];
        break;
      case '--max-turns':
        i++;
        args.maxTurns = parseInt(argv[i] ?? '50', 10);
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
manager-harness — LLM-driven orchestration agent for Agent Harbor

Usage:
  manager-harness --task "Orchestrate the implementation" --workspace /path/to/repo
  manager-harness --task-file task.md --workspace . --api-url http://localhost:8374/api/v1

Options:
  --task TEXT           Task description (inline)
  --task-file PATH      Read task from file
  --workspace PATH      Workspace root (default: cwd)
  --api-url URL         Agent Harbor REST API URL (default: http://localhost:8374/api/v1)
  --llm-endpoint URL    LLM API endpoint (default: http://localhost:18081)
  --parent-session-id ID  Parent session ID for event fan-out
  --max-turns N         Maximum turns (default: 50)
  --verbose             Verbose logging
  --help                Show this help`);
}

// =============================================================================
// LLM Backend (sends to the browser backend proxy or cloud LLM)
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
// REST API Callbacks
// =============================================================================

function createRestApiCallbacks(
  apiUrl: string,
  defaultWorkspace: string,
  parentSessionId?: string,
) {
  const createSession = async (config: SessionConfig): Promise<SessionInfo> => {
    const agentType = config.agent?.type ?? 'claude-code';
    const agentVersion = config.agent?.version ?? 'latest';

    const response = await fetch(`${apiUrl}/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: config.prompt,
        repo: { mode: 'none' },
        runtime: { type: 'disabled' },
        agents: [
          {
            type: agentType,
            version: agentVersion,
            settings: config.agent?.settings ?? { model: 'sonnet' },
          },
        ],
        output: { format: 'text', flavor: 'native' },
        workspacePath: defaultWorkspace,
        ...(config.taskId ? { parentTaskId: config.taskId } : {}),
        ...(parentSessionId ? { parentSessionId } : {}),
        ...(config.labels ? { labels: config.labels } : {}),
      }),
    });
    if (!response.ok) {
      const body = await response.text();
      throw new Error(`Failed to create session (${response.status}): ${body}`);
    }
    const data = (await response.json()) as {
      task_id?: string;
      session_ids?: string[];
    };
    const sessionId = data.session_ids?.[0];
    if (!sessionId) {
      throw new Error('No session ID returned');
    }
    return {
      id: sessionId,
      status: 'queued',
      taskId: data.task_id,
      prompt: config.prompt,
      role: config.role,
      agent: { type: agentType, version: agentVersion },
    };
  };

  return { createSession };
}

// =============================================================================
// Event Logger
// =============================================================================

function createEventLogger(verbose: boolean) {
  return (event: ManagerLoopEvent) => {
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

  // Resolve workspace
  const workspace = path.resolve(args.workspace);

  // Create LLM sender
  const llmEndpoint = args.llmEndpoint ?? 'http://localhost:18081';
  const sendToLlm = await createLlmSender(llmEndpoint);

  // Create REST API callbacks
  const apiUrl = args.apiUrl ?? 'http://localhost:8374/api/v1';
  const { createSession } = createRestApiCallbacks(apiUrl, workspace, args.parentSessionId);

  // Run the loop
  const result = await runManagerAgentLoop({
    task,
    workspaceRoot: workspace,
    maxTurns: args.maxTurns,
    sendToLlm,
    createSession,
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
