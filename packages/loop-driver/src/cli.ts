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
 * @see specs/Long-Horizon-Loop-Driver.status.org
 */

import { Command } from 'commander';
import * as path from 'node:path';
import * as fs from 'node:fs/promises';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import { createLoopDriver, LoopDriver, type LoopEventHandler } from './driver.js';
import { generateSummary } from './dump/summary.js';
import { defaultAcpAgentCmd, defaultApiBaseUrl } from './api-url.js';
import { readTransitionLog, getPhaseDescription } from './state-machine.js';
import type { LoopConfig, Strategy, LoopState } from './types.js';
import { resolveMilestoneStrategy, type MilestoneStrategyInput } from './milestone-strategy.js';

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
  .option('-w, --workspace <path>', 'Path to the workspace directory', process.cwd())
  .requiredOption('-p, --prompt <text>', 'Task prompt to execute')
  .option('-d, --dump <dir>', 'Directory to store dump data')
  .option('-a, --api-url <url>', 'REST API base URL', defaultApiBaseUrl())
  .option('-s, --status-file <path>', 'Path to .status.org or .milestones.org file')
  .option('--milestones-file <path>', 'Alias for --status-file')
  .option(
    '--strategy <strategy>',
    'Execution strategy (auto, ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING, SMART)',
    'auto',
  )
  .option('--agent <type>', 'Agent type to use', 'opencode')
  .option('--model <model>', 'Model to use')
  .option('--max-iterations <n>', 'Maximum iterations', '10')
  .option('--timeout <ms>', 'Optional per-session deadline in milliseconds (default: no deadline)')
  .option(
    '--working-copy-mode <mode>',
    'Working copy mode (in_place, git_worktree, overlay, snapshot)',
    'in_place',
  )
  .option(
    '--no-sandbox',
    'Run the agent without a sandbox (task requests name the disabled sandbox ' +
      'profile; without it agents run under the default local profile).',
  )
  .option('--parallel-reviews', 'Enable parallel review execution')
  .option(
    '--acp-agent-cmd <cmd>',
    'ACP agent launch command (e.g., "mock-agent --scenario foo.yaml")',
  )
  .option('--llm-api-style <style>', 'LLM provider API style (openai or anthropic)')
  .option('--llm-base-url <url>', 'LLM provider base URL')
  .option('--llm-api-key <key>', 'LLM provider API key')
  .option('--llm-model <model>', 'LLM provider model override')
  .option('--task-id <id>', 'Root Agent Harbor task ID for task-bound sub-sessions')
  .option('--task-title <title>', 'Human-facing title for task-bound sub-sessions')
  .option('--parent-session-id <id>', 'Parent session ID for event fan-out')
  .option(
    '--auto-answer <set>',
    'Manager consent boundary: comma-separated categories the Manager may answer ' +
      'automatically instead of escalating to a human ' +
      '(questions,permissions,feedback,product-decisions | all | none, plus ' +
      'safety-prompts, which all does not cover and so must be named). ' +
      'Omitted = legacy permissive behaviour.',
  )
  // Curated-backlog overrides (test harnesses + advanced users)
  .option(
    '--curated-backlog-path <path>',
    'Absolute path to a pre-existing curated-backlog file (overrides .ah/backlog.md)',
  )
  .option(
    '--curated-backlog-prompt <path>',
    'Path to a dispatch-prompt template that replaces the default per-iteration prompt',
  )
  .option(
    '--outer-max-restarts <n>',
    'Cap on outer-restart loop iterations (curated-backlog only). Defaults to 8.',
  )
  // Direct-spawn mode (bypass agent-harbor daemon)
  .option(
    '--direct-spawn',
    'Bypass the agent-harbor daemon and spawn the agent CLI as a subprocess (curated-backlog only).',
  )
  .option(
    '--claude-binary <path>',
    'Path or PATH-resolvable name of the claude CLI (used by --direct-spawn when --agent claude-code). Defaults to claude.',
  )
  .option(
    '--codex-binary <path>',
    'Path or PATH-resolvable name of the codex CLI (used by --direct-spawn when --agent codex). Defaults to codex.',
  )
  // Milestone inner strategy (Axis B — --milestone-strategy from ah implement)
  .option(
    '--milestone-strategy <strategy>',
    'Inner per-milestone strategy (single|backlog|auto). ' +
      'backlog runs the curated-backlog sub-agent loop on the milestone file; ' +
      'auto picks based on :complexity: (large→backlog, otherwise single). ' +
      'Default: auto (resolves to single when complexity is absent or non-large).',
    'auto',
  )
  .option(
    '--milestone-id <id>',
    'Milestone ID to use as the backlog source when --milestone-strategy backlog (or auto→backlog). ' +
      'When omitted the first incomplete milestone in the status file is used.',
  )
  // M19 — requirements, not resources.
  .option(
    '--milestone-tier <tier>',
    'Tier name for sub-sessions of this campaign, resolved through the agents[] of the task. ' +
      'Emitted by `ah implement` from the :complexity: of the milestone through the ' +
      '[milestones] complexity-tiers mapping the operator wrote. Sub-session spawns send this ' +
      'INSTEAD of an agent; a tier the task did not declare is refused by the server rather ' +
      'than resolved to its most capable agent.',
  )
  .option(
    '--milestone-requires <features>',
    'Comma-separated capabilities the work of the milestone needs (e.g. os.windows,gpu.metal), ' +
      'from its :requires: property. Matched as a conjunction with the fleet requirements of the ' +
      'task, so they can only narrow the reachable set; a requirement nothing advertises is a ' +
      'placement failure naming the feature.',
  )
  // Disable on/off knobs
  .option('--no-learned-context', 'Disable the learned-context supplement (Synthesizer phase)')
  .option('--no-process-meta-review', 'Disable per-iteration meta-review metrics')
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
  milestonesFile?: string;
  strategy: string;
  agent: string;
  model: string;
  maxIterations: string;
  timeout?: string;
  workingCopyMode: string;
  /**
   * Set to `false` by `--no-sandbox`. Commander stores `--no-<name>` flags
   * under the positive name and defaults them to `true`, so `sandbox === false`
   * means the operator explicitly requested no sandbox.
   */
  sandbox?: boolean;
  parallelReviews?: boolean;
  acpAgentCmd?: string;
  llmApiStyle?: string;
  llmBaseUrl?: string;
  llmApiKey?: string;
  llmModel?: string;
  taskId?: string;
  taskTitle?: string;
  parentSessionId?: string;
  autoAnswer?: string;
  curatedBacklogPath?: string;
  curatedBacklogPrompt?: string;
  outerMaxRestarts?: string;
  directSpawn?: boolean;
  claudeBinary?: string;
  codexBinary?: string;
  /** Set false by `--no-learned-context`. */
  learnedContext?: boolean;
  /** Set false by `--no-process-meta-review`. */
  processMetaReview?: boolean;
  /** Inner per-milestone strategy (single|backlog|auto). */
  milestoneStrategy?: string;
  /** Milestone ID for milestone-backlog strategy. */
  milestoneId?: string;
  /** Tier name for sub-session spawns (M19); replaces the agent when set. */
  milestoneTier?: string;
  /** Comma-separated capabilities the milestone needs (M19). */
  milestoneRequires?: string;
  verbose?: boolean;
}

async function runCommand(options: RunOptions): Promise<void> {
  // Resolve paths
  const workspace = path.resolve(options.workspace);
  const dumpDir = options.dump ? path.resolve(options.dump) : undefined;
  const statusFileInput = options.statusFile ?? options.milestonesFile;
  const statusFilePath = statusFileInput ? path.resolve(statusFileInput) : undefined;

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

  // Validate strategy. `auto` leaves strategy selection to the loop driver's
  // Start-Up decision path, which can classify loop-like prompts as CUSTOM.
  const validStrategies = ['ONE_OFF', 'PLANNING', 'RESEARCH', 'CUSTOM', 'SPEC_WRITING', 'SMART'];
  const strategyOption = options.strategy.toUpperCase();
  if (strategyOption !== 'AUTO' && !validStrategies.includes(strategyOption)) {
    throw new Error(
      `Invalid strategy: ${options.strategy}. Valid strategies: auto, ${validStrategies.join(', ')}`,
    );
  }
  let forceStrategy: Strategy | undefined =
    strategyOption === 'AUTO' ? undefined : (strategyOption as Strategy);

  // Resolve inner per-milestone strategy (Axis B).
  // When the operator requested 'backlog' or 'auto', we may switch the outer
  // TypeScript strategy from PLANNING to CUSTOM (curated-backlog loop) and
  // configure a milestoneBacklogSource so the loop reads from the milestone file.
  let milestoneStrategy: 'single' | 'backlog' = 'single';
  let milestoneBacklogSource: { filePath: string; milestoneId: string } | undefined;

  const rawMilestoneStrategy = (options.milestoneStrategy ?? 'auto') as MilestoneStrategyInput;
  if (rawMilestoneStrategy !== 'single') {
    let complexity: string | undefined;
    let resolvedMilestoneId: string | undefined = options.milestoneId;

    if (statusFilePath) {
      try {
        const statusFile = await parseStatusFileFromPath(statusFilePath);
        // Prefer the explicitly named milestone; fall back to first incomplete.
        const targetMilestone = resolvedMilestoneId
          ? statusFile.milestones.find(m => m.id === resolvedMilestoneId)
          : statusFile.milestones.find(
              m =>
                m.status === 'planned' ||
                m.status === 'in_progress' ||
                m.status === 'partially_completed',
            );
        if (targetMilestone) {
          complexity = targetMilestone.complexity;
          resolvedMilestoneId ??= targetMilestone.id;
        }
      } catch {
        // non-fatal: resolution falls back to 'single'
      }
    }

    milestoneStrategy = resolveMilestoneStrategy(rawMilestoneStrategy, complexity);

    if (milestoneStrategy === 'backlog' && statusFilePath && resolvedMilestoneId) {
      milestoneBacklogSource = { filePath: statusFilePath, milestoneId: resolvedMilestoneId };
      // Switch the outer TypeScript strategy from PLANNING to CUSTOM so the
      // curated-backlog loop runs instead of the normal PLANNING loop.
      forceStrategy = 'CUSTOM';
    } else if (rawMilestoneStrategy === 'backlog' && !milestoneBacklogSource) {
      console.warn(
        '[loop-driver] Warning: --milestone-strategy backlog requires --status-file with a ' +
          'resolvable milestone; falling back to PLANNING strategy.',
      );
    }
  }

  // Build llmProvider config if CLI flags are provided
  const llmProvider =
    options.llmBaseUrl && options.llmApiKey
      ? {
          apiStyle: (options.llmApiStyle ?? 'openai') as 'openai' | 'anthropic',
          baseUrl: options.llmBaseUrl,
          apiKey: options.llmApiKey,
          model: options.llmModel,
        }
      : undefined;

  // Build configuration
  const config: LoopConfig = {
    apiBaseUrl: options.apiUrl,
    workspace,
    taskId: options.taskId,
    taskTitle: options.taskTitle,
    prompt: options.prompt,
    dumpDir,
    statusFilePath,
    forceStrategy,
    agentType: options.agent,
    model: options.model,
    maxIterations: parseInt(options.maxIterations, 10),
    ...(options.timeout !== undefined ? { sessionTimeoutMs: Number(options.timeout) } : {}),
    workingCopyMode: options.workingCopyMode as LoopConfig['workingCopyMode'],
    // `--no-sandbox` sets options.sandbox to false (default true). Record the
    // operator's explicit choice so it is threaded through to task creation.
    noSandbox: options.sandbox === false,
    parallelReviews: options.parallelReviews ?? false,
    acpAgentCmd: options.acpAgentCmd ?? defaultAcpAgentCmd(),
    llmProvider,
    parentSessionId: options.parentSessionId,
    // Enhancement-2/3/4 — `--no-*` flags below let the caller disable.
    learnedContext: options.learnedContext !== false,
    learnedContextMaxTokens: 10_000,
    processMetaReview: options.processMetaReview !== false,
    promptDistiller: false,
    frameworkRepoPath: '',
    curatedBacklogPath: options.curatedBacklogPath,
    curatedBacklogPromptOverridePath: options.curatedBacklogPrompt,
    outerMaxRestarts: options.outerMaxRestarts ? parseInt(options.outerMaxRestarts, 10) : undefined,
    directSpawn: options.directSpawn ?? false,
    claudeBinary: options.claudeBinary ?? 'claude',
    codexBinary: options.codexBinary ?? 'codex',
    milestoneStrategy,
    milestoneBacklogSource,
    // M19. Absent stays absent: an unmapped `:complexity:` emits no tier at
    // all, so an existing plan's spend does not move because someone upgraded.
    milestoneTier: options.milestoneTier,
    milestoneRequires: options.milestoneRequires
      ? String(options.milestoneRequires)
          .split(',')
          .map((s: string) => s.trim())
          .filter((s: string) => s.length > 0)
      : [],
    // SMART strategy: enable Manager heartbeats
    managerHeartbeatEnabled: forceStrategy === 'SMART',
    managerAutonomyBias: 0.5,
    // Manager consent boundary (see AutoAnswerCategory on the Rust side). Empty =
    // unspecified → legacy permissive behaviour; a non-empty set (incl. `none`)
    // is enforced against the Manager's chosen action.
    autoAnswerCategories: options.autoAnswer
      ? options.autoAnswer
          .split(',')
          .map(s => s.trim())
          .filter(s => s.length > 0)
      : [],
  };

  console.log('Loop Driver Configuration:');
  console.log(`  Workspace: ${config.workspace}`);
  console.log(`  Prompt: ${config.prompt.slice(0, 80)}${config.prompt.length > 80 ? '...' : ''}`);
  console.log(`  API URL: ${config.apiBaseUrl}`);
  if (config.taskId) {
    console.log(`  Task ID: ${config.taskId}`);
  }
  if (config.taskTitle) {
    console.log(`  Task Title: ${config.taskTitle}`);
  }
  console.log(`  Agent: ${config.agentType}`);
  console.log(`  Model: ${config.model ?? '(agent default)'}`);
  console.log(`  Working Copy Mode: ${config.workingCopyMode}`);
  console.log(`  Sandbox: ${config.noSandbox ? 'disabled (--no-sandbox)' : 'default'}`);
  if (config.dumpDir) {
    console.log(`  Dump Directory: ${config.dumpDir}`);
  }
  if (config.statusFilePath) {
    console.log(`  Status File: ${config.statusFilePath}`);
  }
  if (config.forceStrategy) {
    console.log(`  Forced Strategy: ${config.forceStrategy}`);
  }
  if (config.acpAgentCmd) {
    console.log(`  ACP Agent Cmd: ${config.acpAgentCmd}`);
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
