#!/usr/bin/env node
/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CLI entry point for the Loop Driver.
 *
 * Usage:
 *   npx loop-driver run --workspace <path> --prompt <text> [--dump <dir>]
 *   npx loop-driver --help
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import { Command } from 'commander';
import * as path from 'node:path';
import * as fs from 'node:fs/promises';
import { createLoopDriver, type LoopEventHandler } from './driver.js';
import { generateSummary } from './dump/summary.js';
import { parseStatusFileFromPath } from './status-file/parser.js';
import type { LoopConfig, Strategy } from './types.js';

// =============================================================================
// CLI Definition
// =============================================================================

const program = new Command();

program
  .name('loop-driver')
  .description('Long-horizon task execution loop driver for Agent Harbor')
  .version('0.1.0');

// Run command
program
  .command('run')
  .description('Execute a task using the loop driver')
  .requiredOption('-w, --workspace <path>', 'Path to the workspace directory')
  .requiredOption('-p, --prompt <text>', 'Task prompt to execute')
  .option('-d, --dump <dir>', 'Directory to store dump data')
  .option('-a, --api-url <url>', 'REST API base URL', 'http://localhost:8080/api/v1')
  .option('-s, --status-file <path>', 'Path to status.org file')
  .option(
    '--strategy <strategy>',
    'Force a specific strategy (ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING)',
  )
  .option('--agent <type>', 'Agent type to use', 'opencode')
  .option('--model <model>', 'Model to use', 'opencode/grok-code')
  .option('--max-iterations <n>', 'Maximum iterations', '10')
  .option('--timeout <ms>', 'Session timeout in milliseconds', '600000')
  .option(
    '--working-copy-mode <mode>',
    'Working copy mode (in_place, git_worktree, overlay, snapshot)',
    'in_place',
  )
  .option('--parallel-reviews', 'Enable parallel review execution')
  .option('-v, --verbose', 'Enable verbose output')
  .action(async options => {
    try {
      await runCommand(options);
    } catch (error) {
      console.error('Error:', error instanceof Error ? error.message : error);
      process.exit(1);
    }
  });

// Parse command (just parse status file and show info)
program
  .command('parse')
  .description('Parse a status.org file and display its structure')
  .argument('<file>', 'Path to the status.org file')
  .option('--json', 'Output as JSON')
  .action(async (file, options) => {
    try {
      await parseCommand(file, options);
    } catch (error) {
      console.error('Error:', error instanceof Error ? error.message : error);
      process.exit(1);
    }
  });

// Summary command (generate or regenerate SUMMARY.md)
program
  .command('summary')
  .description('Generate SUMMARY.md from an existing dump directory')
  .argument('<dumpDir>', 'Path to the dump directory')
  .action(async dumpDir => {
    try {
      await summaryCommand(dumpDir);
    } catch (error) {
      console.error('Error:', error instanceof Error ? error.message : error);
      process.exit(1);
    }
  });

// =============================================================================
// Command Implementations
// =============================================================================

interface RunOptions {
  workspace: string;
  prompt: string;
  dump?: string;
  apiUrl: string;
  statusFile?: string;
  strategy?: string;
  agent: string;
  model: string;
  maxIterations: string;
  timeout: string;
  workingCopyMode: string;
  parallelReviews?: boolean;
  verbose?: boolean;
}

async function runCommand(options: RunOptions): Promise<void> {
  // Resolve paths
  const workspace = path.resolve(options.workspace);
  const dumpDir = options.dump ? path.resolve(options.dump) : undefined;
  const statusFilePath = options.statusFile ? path.resolve(options.statusFile) : undefined;

  // Validate workspace exists
  try {
    const stat = await fs.stat(workspace);
    if (!stat.isDirectory()) {
      throw new Error(`Workspace is not a directory: ${workspace}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      throw new Error(`Workspace does not exist: ${workspace}`);
    }
    throw error;
  }

  // Validate strategy if provided
  let forceStrategy: Strategy | undefined;
  if (options.strategy) {
    const validStrategies = ['ONE_OFF', 'PLANNING', 'RESEARCH', 'CUSTOM', 'SPEC_WRITING'];
    if (!validStrategies.includes(options.strategy)) {
      throw new Error(
        `Invalid strategy: ${options.strategy}. Valid strategies: ${validStrategies.join(', ')}`,
      );
    }
    forceStrategy = options.strategy as Strategy;
  }

  // Build configuration
  const config: LoopConfig = {
    apiBaseUrl: options.apiUrl,
    workspace,
    prompt: options.prompt,
    dumpDir,
    statusFilePath,
    forceStrategy,
    agentType: options.agent,
    model: options.model,
    maxIterations: parseInt(options.maxIterations, 10),
    sessionTimeoutMs: parseInt(options.timeout, 10),
    workingCopyMode: options.workingCopyMode as LoopConfig['workingCopyMode'],
    parallelReviews: options.parallelReviews ?? false,
  };

  console.log('Loop Driver Configuration:');
  console.log(`  Workspace: ${config.workspace}`);
  console.log(`  Prompt: ${config.prompt.slice(0, 80)}${config.prompt.length > 80 ? '...' : ''}`);
  console.log(`  API URL: ${config.apiBaseUrl}`);
  console.log(`  Agent: ${config.agentType}`);
  console.log(`  Model: ${config.model}`);
  if (config.dumpDir) {
    console.log(`  Dump Directory: ${config.dumpDir}`);
  }
  if (config.statusFilePath) {
    console.log(`  Status File: ${config.statusFilePath}`);
  }
  if (config.forceStrategy) {
    console.log(`  Forced Strategy: ${config.forceStrategy}`);
  }
  console.log('');

  // Create and configure driver
  const driver = createLoopDriver(config);

  // Set up event handler
  const eventHandler: LoopEventHandler = event => {
    if (options.verbose) {
      console.log(
        `[${event.timestamp.toISOString()}] ${event.type}:`,
        JSON.stringify(event, null, 2),
      );
    } else {
      switch (event.type) {
        case 'phase_change':
          console.log(`[PHASE] ${event.from} -> ${event.to}: ${event.reason}`);
          break;
        case 'session_start':
          console.log(`[SESSION] Started ${event.role} session: ${event.sessionId}`);
          break;
        case 'session_end':
          console.log(
            `[SESSION] Ended ${event.role} session (${event.status}): ${event.sessionId}`,
          );
          break;
        case 'progress':
          console.log(`[PROGRESS] ${event.message}`);
          break;
        case 'error':
          console.error(`[ERROR] ${event.error}`);
          break;
        case 'decision':
          console.log(`[DECISION] ${event.decision}: ${event.reasoning}`);
          break;
        case 'iteration_start':
          console.log(
            `[ITERATION] Starting iteration ${event.iteration}${event.milestone ? ` (${event.milestone})` : ''}`,
          );
          break;
      }
    }
  };

  driver.onEvent(eventHandler);

  // Handle interrupts
  process.on('SIGINT', async () => {
    console.log('\nReceived SIGINT, cancelling...');
    await driver.cancel();
  });

  process.on('SIGTERM', async () => {
    console.log('\nReceived SIGTERM, cancelling...');
    await driver.cancel();
  });

  // Run the driver
  console.log('Starting loop driver...');
  console.log('');

  const startTime = Date.now();
  const result = await driver.run();
  const duration = Date.now() - startTime;

  console.log('');
  console.log('='.repeat(60));
  console.log('Loop Driver Result');
  console.log('='.repeat(60));
  console.log(`  Success: ${result.success}`);
  console.log(`  Final Phase: ${result.state.phase}`);
  console.log(`  Iterations: ${result.state.iteration + 1}`);
  console.log(`  Duration: ${(duration / 1000).toFixed(1)}s`);
  console.log(`  Sessions: ${result.state.sessionIds.length}`);

  if (result.state.error) {
    console.log(`  Error: ${result.state.error}`);
  }

  if (result.dumpDir) {
    console.log(`  Dump Directory: ${result.dumpDir}`);
    console.log(`  Summary: ${result.dumpDir}/SUMMARY.md`);
  }

  console.log('');
  console.log('Summary:');
  console.log(`  ${result.summary}`);

  // Exit with appropriate code
  process.exit(result.success ? 0 : 1);
}

interface ParseOptions {
  json?: boolean;
}

async function parseCommand(file: string, options: ParseOptions): Promise<void> {
  const filePath = path.resolve(file);

  // Validate file exists
  try {
    await fs.access(filePath);
  } catch {
    throw new Error(`File does not exist: ${filePath}`);
  }

  // Parse the status file
  const statusFile = await parseStatusFileFromPath(filePath);

  if (options.json) {
    console.log(JSON.stringify(statusFile, null, 2));
    return;
  }

  // Display human-readable summary
  console.log('Status File Summary');
  console.log('='.repeat(60));
  console.log(`Title: ${statusFile.title}`);
  console.log('');
  console.log('Document Properties:');
  console.log(`  Current Milestone: ${statusFile.document.currentMilestone}`);
  console.log(`  Last Updated: ${statusFile.document.lastUpdated}`);
  console.log(`  Next Steps: ${statusFile.document.nextSteps}`);
  console.log('');
  console.log('Introduction:');
  console.log(`  Goals: ${statusFile.introduction.initiativeGoals}`);
  console.log(`  Related Specs: ${statusFile.introduction.relatedSpecs.join(', ')}`);
  console.log('');
  console.log('Milestones:');

  for (const milestone of statusFile.milestones) {
    const completedDeliverables = milestone.deliverables.filter(d => d.completed).length;
    const totalDeliverables = milestone.deliverables.length;
    const passingTests = milestone.verification.filter(v => v.status === 'passing').length;
    const totalTests = milestone.verification.length;

    console.log(`  ${milestone.id}: ${milestone.name}`);
    console.log(`    Status: ${milestone.status}`);
    console.log(`    Deliverables: ${completedDeliverables}/${totalDeliverables} completed`);
    console.log(`    Verification: ${passingTests}/${totalTests} passing`);
    console.log(`    Outstanding Tasks: ${milestone.outstandingTasks.length}`);
  }

  if (statusFile.references && statusFile.references.length > 0) {
    console.log('');
    console.log('References:');
    for (const ref of statusFile.references) {
      console.log(`  - ${ref}`);
    }
  }
}

async function summaryCommand(dumpDir: string): Promise<void> {
  const dir = path.resolve(dumpDir);

  // Validate directory exists
  try {
    const stat = await fs.stat(dir);
    if (!stat.isDirectory()) {
      throw new Error(`Not a directory: ${dir}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      throw new Error(`Directory does not exist: ${dir}`);
    }
    throw error;
  }

  // Generate summary
  console.log(`Generating summary for: ${dir}`);
  const summaryPath = await generateSummary(dir);
  console.log(`Summary written to: ${summaryPath}`);
}

// =============================================================================
// Main
// =============================================================================

program.parse();
