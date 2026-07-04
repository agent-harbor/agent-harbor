/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PROGRAM outer loop strategy — M5 of Adaptive-Execution-Loops.milestones.org.
 *
 * The PROGRAM strategy works by:
 *   1. Invoking a Manager LLM given the SDK context (smart-loop.ts source),
 *      the transparent-mode workflow, and available commands.
 *   2. The Manager authors a TypeScript loop program.
 *   3. The authored program is persisted to .ah/authored-loop-<timestamp>.ts.
 *   4. The program is executed via `npx tsx`.
 *
 * Pattern: mirrors SmartLoopStrategy — dependency-injected interfaces for
 * testability, production factories that call real CLI/LLM.
 *
 * @see specs/Public/Adaptive-Execution-Loops.milestones.org M5
 */

import * as path from 'node:path';
import * as fs from 'node:fs/promises';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

import type {
  ExecutionStrategy,
  StrategyExecutionContext,
  StrategyResult,
  Strategy,
  LoopConfig,
} from '../types.js';

const execFileAsync = promisify(execFile);

// =============================================================================
// Injectable interfaces
// =============================================================================

export interface ProgramAuthorContext {
  taskDescription: string;
  milestonesFile: string;
  smartLoopSource: string;
  transparentModeWorkflow: string;
  availableCommands: string;
}

export interface ProgramAuthorLlmClient {
  complete(context: ProgramAuthorContext): Promise<string>;
}

export interface ProgramArtifactPersister {
  /** Write authored code to an artifact file; returns the artifact path. */
  persist(code: string, workspace: string): Promise<string>;
}

export interface ProgramExecutor {
  execute(
    artifactPath: string,
    config: { milestonesFile: string; workspace: string; apiBaseUrl: string },
  ): Promise<void>;
}

// =============================================================================
// Context builder
// =============================================================================

const AH_AVAILABLE_COMMANDS = `
### ah session prompt <id> <message>
Send a steering message to a running implementer session.

### ah feedback respond <requestId> <answer>
Answer a parked feedback request, unblocking the session.

### ah milestone complete <id>
Close a milestone through the integrity gate (lint + check + status flip).

### ah implement --loop smart|program|rigid|agentic [--file FILE]
Run a milestone campaign using the specified outer loop mode.

### ah code "prompt"
Run a single-session coding agent for one-off tasks.
`.trim();

async function findFile(relPath: string, baseDir: string): Promise<string> {
  const candidates = [
    path.join(process.cwd(), relPath),
    path.join(baseDir, '../../../../', relPath),
    path.join(baseDir, '../../../', relPath),
  ];
  for (const candidate of candidates) {
    try {
      return await fs.readFile(candidate, 'utf8');
    } catch {
      // Try next candidate
    }
  }
  return '';
}

async function buildAuthorContext(config: LoopConfig): Promise<ProgramAuthorContext> {
  const baseDir = (import.meta as { dirname?: string }).dirname ?? __dirname;

  const [smartLoopSource, transparentModeWorkflow] = await Promise.all([
    fs.readFile(path.join(baseDir, 'smart-loop.ts'), 'utf8').catch(() => ''),
    findFile('ah-lib/workflows/manager-transparent-mode.md', baseDir),
  ]);

  return {
    taskDescription: `Implement milestones from ${config.statusFilePath ?? config.workspace}`,
    milestonesFile: config.statusFilePath ?? '',
    smartLoopSource,
    transparentModeWorkflow,
    availableCommands: AH_AVAILABLE_COMMANDS,
  };
}

// =============================================================================
// ProgramLoopStrategy
// =============================================================================

/**
 * The PROGRAM outer loop: a Manager LLM authors a TypeScript loop program
 * that is then persisted and executed.
 *
 * The `llmClient`, `persister`, and `executor` are injected so tests can
 * supply mocks without spawning real agents or writing to disk. Production
 * code uses `createProgramLoopStrategy()` which wires the defaults.
 */
export class ProgramLoopStrategy implements ExecutionStrategy {
  readonly name: Strategy = 'PROGRAM';

  constructor(
    private readonly llmClient: ProgramAuthorLlmClient,
    private readonly persister: ProgramArtifactPersister,
    private readonly executor: ProgramExecutor,
  ) {}

  async execute(context: StrategyExecutionContext): Promise<StrategyResult> {
    const { config, log } = context;

    const authorContext = await buildAuthorContext(config);
    const authoredCode = await this.llmClient.complete(authorContext);
    const artifactPath = await this.persister.persist(authoredCode, config.workspace);
    log(`[program-loop] Authored loop persisted to: ${artifactPath}`);

    await this.executor.execute(artifactPath, {
      milestonesFile: config.statusFilePath ?? '',
      workspace: config.workspace,
      apiBaseUrl: config.apiBaseUrl,
    });

    return {
      success: true,
      decision: null,
      summary: `Program loop executed authored artifact: ${artifactPath}`,
      completedMilestones: [],
    };
  }
}

// =============================================================================
// Default production implementations
// =============================================================================

export function createDefaultProgramAuthorLlmClient(): ProgramAuthorLlmClient {
  return {
    async complete(context: ProgramAuthorContext): Promise<string> {
      const prompt = [
        'You are the Manager Agent authoring a loop program in Transparent Mode.',
        'Your task is to write a TypeScript loop program that implements the milestones',
        'in the given milestone file.',
        '',
        `## Task\n${context.taskDescription}`,
        '',
        `## Milestones File\n${context.milestonesFile}`,
        '',
        `## Transparent Mode Workflow\n${context.transparentModeWorkflow}`,
        '',
        '## Smart Loop Reference (reproduce and exceed)',
        '```typescript',
        context.smartLoopSource,
        '```',
        '',
        `## Available Commands\n${context.availableCommands}`,
        '',
        'Author a self-contained TypeScript program that implements the milestones.',
        'The program should:',
        '1. Read AH_MILESTONES_FILE from process.env',
        '2. Read AH_WORKSPACE from process.env',
        '3. Implement a loop that drives milestones to completion using the available commands',
        '4. Use `ah milestone complete` to close each milestone',
        '',
        'Output ONLY the TypeScript source code, no explanations.',
      ].join('\n');

      try {
        const { stdout } = await execFileAsync('ah', [
          'claude',
          '--non-interactive',
          '--prompt',
          prompt,
        ]);
        return stdout.trim();
      } catch (err) {
        throw new Error(
          `Program author LLM call failed: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    },
  };
}

export function createDefaultProgramArtifactPersister(): ProgramArtifactPersister {
  return {
    async persist(code: string, workspace: string): Promise<string> {
      const ahDir = path.join(workspace, '.ah');
      await fs.mkdir(ahDir, { recursive: true });
      const artifactPath = path.join(ahDir, `authored-loop-${Date.now()}.ts`);
      await fs.writeFile(artifactPath, code, 'utf8');
      return artifactPath;
    },
  };
}

export function createDefaultProgramExecutor(): ProgramExecutor {
  return {
    async execute(
      artifactPath: string,
      config: { milestonesFile: string; workspace: string; apiBaseUrl: string },
    ): Promise<void> {
      await execFileAsync('npx', ['tsx', artifactPath], {
        env: {
          ...process.env,
          AH_MILESTONES_FILE: config.milestonesFile,
          AH_WORKSPACE: config.workspace,
        },
      });
    },
  };
}

/**
 * Factory for production use: creates a `ProgramLoopStrategy` with the default
 * subprocess-based dependencies (real `ah` CLI, real LLM agent, real filesystem).
 */
export function createProgramLoopStrategy(
  _apiBaseUrl: string,
  _config?: Partial<Record<string, unknown>>,
): ProgramLoopStrategy {
  return new ProgramLoopStrategy(
    createDefaultProgramAuthorLlmClient(),
    createDefaultProgramArtifactPersister(),
    createDefaultProgramExecutor(),
  );
}
