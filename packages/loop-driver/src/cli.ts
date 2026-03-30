#!/usr/bin/env node
/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CLI entry point for the Loop Driver.
 *
 * Usage:
 *   npx loop-driver run --workspace <path> --prompt <text> [--dump <dir>]
 *   npx loop-driver status <dump-dir>   - Show current loop state
 *   npx loop-driver pause <dump-dir>    - Pause a running loop
 *   npx loop-driver resume <dump-dir>   - Resume a paused loop
 *   npx loop-driver recover <dump-dir>  - Recover and resume from crash
 *   npx loop-driver --help
 *
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import { Command } from 'commander';
import * as path from 'node:path';
import * as fs from 'node:fs/promises';
import { parseStatusFileFromPath } from '@agent-harbor/status-file';
import { createLoopDriver, LoopDriver, type LoopEventHandler } from './driver.js';
import { generateSummary } from './dump/summary.js';
import { readTransitionLog, getPhaseDescription } from './state-machine.js';
import type { LoopConfig, Strategy, LoopState } from './types.js';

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
  .option('--ah-ask-browser-profile <name>', 'Authenticated browser profile for `ah ask`')
  .option('--ah-ask-service <service>', 'Browser-backed service for `ah ask`', 'chatgpt')
  .option('--ah-ask-binary <path>', 'Path to the `ah` binary', 'ah')
  .option(
    '--ah-ask-chromium-path <path>',
    'Chromium or Chrome executable exported as AH_CHROMIUM_PATH for headful `ah ask`',
  )
  .option('--ah-ask-timeout <seconds>', 'Timeout in seconds for `ah ask`', '120')
  .option('--disable-ah-ask-research', 'Disable `ah ask` research augmentation')
  .option('--disable-ah-ask-planning', 'Disable `ah ask` planning augmentation')
  .option('--disable-ah-ask-review', 'Disable `ah ask` review augmentation')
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

// Status command - show current loop state
program
  .command('status')
  .description('Show the current state of a loop from its dump directory')
  .argument('<dumpDir>', 'Path to the dump directory')
  .option('--json', 'Output as JSON')
  .option('--history', 'Show full transition history')
  .action(async (dumpDir, options) => {
    try {
      await statusCommand(dumpDir, options);
    } catch (error) {
      console.error('Error:', error instanceof Error ? error.message : error);
      process.exit(1);
    }
  });

// Recover command - recover and resume from crash
program
  .command('recover')
  .description('Recover a loop from persisted state and optionally resume execution')
  .argument('<dumpDir>', 'Path to the dump directory')
  .option('--resume', 'Resume execution after recovery')
  .option('-v, --verbose', 'Enable verbose output')
  .action(async (dumpDir, options) => {
    try {
      await recoverCommand(dumpDir, options);
    } catch (error) {
      console.error('Error:', error instanceof Error ? error.message : error);
      process.exit(1);
    }
  });

// List command - list dump directories
program
  .command('list')
  .description('List loop dump directories and their states')
  .argument('[dumpBaseDir]', 'Base directory containing dump directories', './dumps')
  .option('--active', 'Show only non-terminal loops')
  .action(async (dumpBaseDir, options) => {
    try {
      await listCommand(dumpBaseDir, options);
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
  ahAskBrowserProfile?: string;
  ahAskService: string;
  ahAskBinary: string;
  ahAskChromiumPath?: string;
  ahAskTimeout: string;
  disableAhAskResearch?: boolean;
  disableAhAskPlanning?: boolean;
  disableAhAskReview?: boolean;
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
  const ahAskBrowserProfile =
    options.ahAskBrowserProfile ?? process.env['AH_LOOP_DRIVER_AH_ASK_BROWSER_PROFILE'];
  const ahAskService =
    options.ahAskService ?? process.env['AH_LOOP_DRIVER_AH_ASK_SERVICE'] ?? 'chatgpt';
  const ahAskBinary =
    options.ahAskBinary ?? process.env['AH_LOOP_DRIVER_AH_ASK_BINARY'] ?? 'ah';
  const ahAskChromiumPath =
    options.ahAskChromiumPath ??
    process.env['AH_LOOP_DRIVER_AH_ASK_CHROMIUM_PATH'] ??
    process.env['AH_CHROMIUM_PATH'];
  const ahAskTimeout =
    options.ahAskTimeout ?? process.env['AH_LOOP_DRIVER_AH_ASK_TIMEOUT'] ?? '120';
  const resolvedAhAskBinary =
    ahAskBinary.includes(path.sep) || ahAskBinary.startsWith('.')
      ? path.resolve(ahAskBinary)
      : ahAskBinary;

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
    ahAsk: ahAskBrowserProfile
      ? {
          ahBinary: resolvedAhAskBinary,
          browserProfile: ahAskBrowserProfile,
          service: ahAskService,
          timeoutSeconds: parseInt(ahAskTimeout, 10),
          chromiumPath: ahAskChromiumPath,
          enableResearch: !(options.disableAhAskResearch ?? false),
          enablePlanning: !(options.disableAhAskPlanning ?? false),
          enableReview: !(options.disableAhAskReview ?? false),
        }
      : undefined,
  };

  console.log('Loop Driver Configuration:');
  console.log(`  Workspace: ${config.workspace}`);
  console.log(`  Prompt: ${config.prompt.slice(0, 80)}${config.prompt.length > 80 ? '...' : ''}`);
  console.log(`  API URL: ${config.apiBaseUrl}`);
  console.log(`  Agent: ${config.agentType}`);
  console.log(`  Model: ${config.model}`);
  if (config.ahAsk) {
    console.log(`  ah ask Service: ${config.ahAsk.service}`);
    console.log(`  ah ask Browser Profile: ${config.ahAsk.browserProfile}`);
    console.log(`  ah ask Binary: ${config.ahAsk.ahBinary}`);
    console.log(`  ah ask Research: ${config.ahAsk.enableResearch ? 'enabled' : 'disabled'}`);
    console.log(`  ah ask Planning: ${config.ahAsk.enablePlanning ? 'enabled' : 'disabled'}`);
    console.log(`  ah ask Review: ${config.ahAsk.enableReview ? 'enabled' : 'disabled'}`);
  }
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

interface StatusOptions {
  json?: boolean;
  history?: boolean;
}

async function statusCommand(dumpDir: string, options: StatusOptions): Promise<void> {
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

  // Load state
  const statePath = path.join(dir, 'loop-state.json');
  let state: LoopState;
  try {
    const content = await fs.readFile(statePath, 'utf-8');
    const parsed = JSON.parse(content);
    // Deserialize dates
    state = {
      ...parsed,
      startedAt: new Date(parsed.startedAt),
      endedAt: parsed.endedAt ? new Date(parsed.endedAt) : null,
      phaseHistory: parsed.phaseHistory.map((t: { timestamp: string }) => ({
        ...t,
        timestamp: new Date(t.timestamp),
      })),
    };
  } catch {
    throw new Error(`Cannot read loop state from: ${statePath}`);
  }

  // Load config for additional info
  let config: LoopConfig | null = null;
  try {
    const configPath = path.join(dir, 'task-config.json');
    const content = await fs.readFile(configPath, 'utf-8');
    config = JSON.parse(content);
  } catch {
    // Config not required
  }

  // Load transition history if requested
  let transitions: Awaited<ReturnType<typeof readTransitionLog>> = [];
  if (options.history) {
    const logPath = path.join(dir, 'loop-state-log.jsonl');
    transitions = await readTransitionLog(logPath);
  }

  if (options.json) {
    console.log(
      JSON.stringify(
        {
          state,
          config,
          transitions: options.history ? transitions : undefined,
        },
        null,
        2,
      ),
    );
    return;
  }

  // Human-readable output
  console.log('Loop Status');
  console.log('='.repeat(60));
  console.log(`Loop ID: ${state.loopId}`);
  console.log(`Phase: ${state.phase} - ${getPhaseDescription(state.phase)}`);
  console.log(`Strategy: ${state.strategy ?? 'Not yet determined'}`);
  console.log(`Iteration: ${state.iteration + 1}`);

  if (state.currentMilestone) {
    console.log(`Current Milestone: ${state.currentMilestone}`);
  }

  console.log('');
  console.log('Timing:');
  console.log(`  Started: ${state.startedAt.toISOString()}`);
  if (state.endedAt) {
    console.log(`  Ended: ${state.endedAt.toISOString()}`);
    const durationMs = state.endedAt.getTime() - state.startedAt.getTime();
    console.log(`  Duration: ${(durationMs / 1000).toFixed(1)}s`);
  } else {
    const elapsedMs = Date.now() - state.startedAt.getTime();
    console.log(`  Elapsed: ${(elapsedMs / 1000).toFixed(1)}s (still running)`);
  }

  console.log('');
  console.log(`Sessions: ${state.sessionIds.length}`);
  if (state.activeSessionId) {
    console.log(`Active Session: ${state.activeSessionId}`);
  }

  if (state.error) {
    console.log('');
    console.log(`Error: ${state.error}`);
  }

  if (config) {
    console.log('');
    console.log('Configuration:');
    console.log(`  Workspace: ${config.workspace}`);
    console.log(`  Prompt: ${config.prompt.slice(0, 60)}${config.prompt.length > 60 ? '...' : ''}`);
  }

  if (options.history && transitions.length > 0) {
    console.log('');
    console.log('Transition History:');
    for (const t of transitions) {
      const decision = t.decision ? ` [${t.decision}]` : '';
      console.log(`  ${t.timestamp} | ${t.from} -> ${t.to}${decision}`);
      console.log(`    Reason: ${t.reason}`);
    }
  } else {
    console.log('');
    console.log(`Phase History: ${state.phaseHistory.length} transitions`);
    console.log('(Use --history to see full transition log)');
  }
}

interface RecoverOptions {
  resume?: boolean;
  verbose?: boolean;
}

async function recoverCommand(dumpDir: string, options: RecoverOptions): Promise<void> {
  const dir = path.resolve(dumpDir);

  console.log(`Attempting to recover loop from: ${dir}`);
  console.log('');

  // Try to recover
  const driver = await LoopDriver.recover(dir);

  if (!driver) {
    throw new Error('Cannot recover loop: no valid state found or loop already completed');
  }

  const state = driver.getState();
  console.log('Recovery successful!');
  console.log(`  Loop ID: ${state.loopId}`);
  console.log(`  Phase: ${state.phase} - ${getPhaseDescription(state.phase)}`);
  console.log(`  Iteration: ${state.iteration + 1}`);

  if (!options.resume) {
    console.log('');
    console.log('Loop recovered but not resumed. Use --resume to continue execution.');
    return;
  }

  console.log('');
  console.log('Resuming execution...');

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
        case 'progress':
          console.log(`[PROGRESS] ${event.message}`);
          break;
        case 'error':
          console.error(`[ERROR] ${event.error}`);
          break;
      }
    }
  };

  driver.onEvent(eventHandler);

  // Handle interrupts
  process.on('SIGINT', async () => {
    console.log('\nReceived SIGINT, stopping...');
    await driver.stop('SIGINT received');
  });

  const result = await driver.run();

  console.log('');
  console.log('='.repeat(60));
  console.log('Loop Driver Result');
  console.log('='.repeat(60));
  console.log(`  Success: ${result.success}`);
  console.log(`  Final Phase: ${result.state.phase}`);
  console.log(`  Iterations: ${result.state.iteration + 1}`);

  process.exit(result.success ? 0 : 1);
}

interface ListOptions {
  active?: boolean;
}

async function listCommand(dumpBaseDir: string, options: ListOptions): Promise<void> {
  const baseDir = path.resolve(dumpBaseDir);

  // Validate directory exists
  try {
    const stat = await fs.stat(baseDir);
    if (!stat.isDirectory()) {
      throw new Error(`Not a directory: ${baseDir}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      throw new Error(`Directory does not exist: ${baseDir}`);
    }
    throw error;
  }

  // List subdirectories
  const entries = await fs.readdir(baseDir, { withFileTypes: true });
  const dumpDirs = entries.filter(e => e.isDirectory());

  if (dumpDirs.length === 0) {
    console.log('No dump directories found.');
    return;
  }

  console.log('Loop Dump Directories');
  console.log('='.repeat(80));
  console.log('');

  for (const entry of dumpDirs) {
    const dir = path.join(baseDir, entry.name);
    const statePath = path.join(dir, 'loop-state.json');

    try {
      const content = await fs.readFile(statePath, 'utf-8');
      const state = JSON.parse(content);

      const isTerminal = state.phase === 'completed' || state.phase === 'failed';

      // Skip terminal loops if --active flag is set
      if (options.active && isTerminal) {
        continue;
      }

      const statusIndicator =
        state.phase === 'completed' ? '[OK]' : state.phase === 'failed' ? '[FAIL]' : '[...]';

      console.log(`${statusIndicator} ${entry.name}`);
      console.log(`     Loop ID: ${state.loopId}`);
      console.log(`     Phase: ${state.phase}`);
      console.log(`     Strategy: ${state.strategy ?? 'N/A'}`);
      console.log(`     Started: ${state.startedAt}`);
      console.log('');
    } catch {
      // Not a valid dump directory
      console.log(`[ ? ] ${entry.name} (no valid state)`);
      console.log('');
    }
  }
}

// =============================================================================
// Main
// =============================================================================

program.parse();
