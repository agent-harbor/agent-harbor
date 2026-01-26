#!/usr/bin/env tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * CLI Wrapper for Cloud Coding Agents
 *
 * This script provides a command-line interface for interacting with cloud coding agents
 * from Rust code. It wraps the TypeScript adapters and returns JSON responses for easy
 * parsing.
 *
 * Usage:
 *   tsx cli-wrapper.ts submit <agent> <repo> <prompt> [--branch <branch>] [--headless]
 *   tsx cli-wrapper.ts status <agent> <session-id>
 *   tsx cli-wrapper.ts list <agent>
 *   tsx cli-wrapper.ts pull <agent> <session-id>
 *
 * Examples:
 *   tsx cli-wrapper.ts submit jules-cloud zah/dotfiles "Add vim-plug"
 *   tsx cli-wrapper.ts status jules-cloud ses_abc123
 *   tsx cli-wrapper.ts list cursor-cloud
 *   tsx cli-wrapper.ts pull jules-cloud ses_abc123
 *
 * Output: All commands output JSON to stdout
 * Errors: Errors are output as JSON to stdout with error field
 */

import { JulesCloudAdapter } from './jules-cloud-adapter.js';
import { CursorCloudAdapter } from './cursor-cloud-adapter.js';
import type { ICloudCodingAgent, TaskSubmitOptions } from '../cloud-coding-interfaces.js';

/**
 * CLI response format
 */
interface CliResponse {
  success: boolean;
  data?: any;
  error?: {
    message: string;
    code?: string;
    details?: any;
  };
}

/**
 * Parse command-line arguments into key-value pairs
 * Supports: --flag, --key value, --key=value
 */
function parseArgs(args: string[]): { [key: string]: string | boolean } {
  const result: { [key: string]: string | boolean } = {};
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg.startsWith('--')) {
      const key = arg.substring(2);
      // Check for --key=value format
      if (key.includes('=')) {
        const [k, v] = key.split('=', 2);
        result[k] = v;
      }
      // Check for --key value format
      else if (i + 1 < args.length && !args[i + 1].startsWith('--')) {
        result[key] = args[i + 1];
        i++;
      }
      // Flag format (--headless, --show, etc.)
      else {
        result[key] = true;
      }
    }
  }
  return result;
}

/**
 * Get adapter instance for the specified agent
 */
function getAdapter(agentName: string): ICloudCodingAgent {
  const name = agentName.toLowerCase();

  if (name === 'jules-cloud' || name === 'jules') {
    return new JulesCloudAdapter();
  } else if (name === 'cursor-cloud' || name === 'cursor') {
    // Parse additional cursor-specific options from environment or args
    const headless = process.env.CURSOR_HEADLESS !== 'false';
    return new CursorCloudAdapter({ headless });
  } else {
    throw new Error(`Unknown agent: ${agentName}. Supported agents: jules-cloud, cursor-cloud`);
  }
}

/**
 * Submit a new task
 */
async function submitTask(
  agentName: string,
  repo: string,
  prompt: string,
  extraArgs: { [key: string]: string | boolean },
): Promise<CliResponse> {
  const adapter = getAdapter(agentName);

  // Build task options
  const options: TaskSubmitOptions = {
    repo,
    prompt,
  };

  // Add optional branch
  if (extraArgs.branch && typeof extraArgs.branch === 'string') {
    options.branch = extraArgs.branch;
  }

  // Add parallel option for Jules
  if (extraArgs.parallel && typeof extraArgs.parallel === 'string') {
    options.parallel = parseInt(extraArgs.parallel, 10);
  }

  // For Cursor, configure headless mode
  if (agentName.toLowerCase().includes('cursor')) {
    const headless = extraArgs.headless !== false && !extraArgs.show;
    process.env.CURSOR_HEADLESS = String(headless);
  }

  const result = await adapter.submitTask(options);
  return {
    success: true,
    data: result,
  };
}

/**
 * Get task status
 */
async function getStatus(agentName: string, sessionId: string): Promise<CliResponse> {
  const adapter = getAdapter(agentName);
  const result = await adapter.getTaskStatus(sessionId);
  return {
    success: true,
    data: result,
  };
}

/**
 * List all tasks
 */
async function listTasks(agentName: string): Promise<CliResponse> {
  const adapter = getAdapter(agentName);
  const result = await adapter.listTasks();
  return {
    success: true,
    data: result,
  };
}

/**
 * Pull task results
 */
async function pullResults(agentName: string, sessionId: string): Promise<CliResponse> {
  const adapter = getAdapter(agentName);
  const result = await adapter.pullResults(sessionId);
  return {
    success: true,
    data: result,
  };
}

/**
 * Check if adapter is installed
 */
async function checkInstalled(agentName: string): Promise<CliResponse> {
  const adapter = getAdapter(agentName);
  const installed = await adapter.isInstalled();
  return {
    success: true,
    data: { installed },
  };
}

/**
 * Check if adapter is authenticated
 */
async function checkAuthenticated(agentName: string): Promise<CliResponse> {
  const adapter = getAdapter(agentName);
  const authenticated = await adapter.isAuthenticated();
  return {
    success: true,
    data: { authenticated },
  };
}

/**
 * Main entry point
 */
async function main() {
  const args = process.argv.slice(2);

  if (args.length === 0) {
    console.error(
      JSON.stringify({
        success: false,
        error: {
          message:
            'Usage: tsx cli-wrapper.ts <command> <agent> [args...]\n' +
            'Commands: submit, status, list, pull, check-installed, check-authenticated',
        },
      }),
    );
    process.exit(1);
  }

  const command = args[0];
  const agentName = args[1];

  try {
    let response: CliResponse;

    switch (command) {
      case 'submit': {
        const repo = args[2];
        const prompt = args[3];
        if (!repo || !prompt) {
          throw new Error('submit command requires: <agent> <repo> <prompt> [--options]');
        }
        const extraArgs = parseArgs(args.slice(4));
        response = await submitTask(agentName, repo, prompt, extraArgs);
        break;
      }

      case 'status': {
        const sessionId = args[2];
        if (!sessionId) {
          throw new Error('status command requires: <agent> <session-id>');
        }
        response = await getStatus(agentName, sessionId);
        break;
      }

      case 'list': {
        response = await listTasks(agentName);
        break;
      }

      case 'pull': {
        const sessionId = args[2];
        if (!sessionId) {
          throw new Error('pull command requires: <agent> <session-id>');
        }
        response = await pullResults(agentName, sessionId);
        break;
      }

      case 'check-installed': {
        response = await checkInstalled(agentName);
        break;
      }

      case 'check-authenticated': {
        response = await checkAuthenticated(agentName);
        break;
      }

      default:
        throw new Error(
          `Unknown command: ${command}. ` +
            'Valid commands: submit, status, list, pull, check-installed, check-authenticated',
        );
    }

    // Output JSON response
    console.log(JSON.stringify(response, null, 2));
  } catch (error) {
    // Handle errors and output as JSON
    const errorResponse: CliResponse = {
      success: false,
      error: {
        message: error instanceof Error ? error.message : String(error),
        code: (error as any).code,
        details: (error as any).details,
      },
    };
    console.log(JSON.stringify(errorResponse, null, 2));
    process.exit(1);
  }
}

// Run main function
main().catch(err => {
  console.error(
    JSON.stringify({
      success: false,
      error: {
        message: `Unexpected error: ${err.message}`,
      },
    }),
  );
  process.exit(1);
});
