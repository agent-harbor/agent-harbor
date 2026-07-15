/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SMART outer loop strategy — M4 of Adaptive-Execution-Loops.milestones.org.
 *
 * The SMART strategy is the fixed PLANNING loop (implementation → coordination →
 * review → supervision) supervised by Manager heartbeats. After each
 * implementation phase the Manager reviews the implementer's state and:
 *
 *   - If the session ended its turn normally, delivers a continue/steer via
 *     `ah session prompt`.
 *   - If the session parked on a question (SessionAwaitingInput), decides
 *     whether/what to answer within the autonomy boundary and delivers via
 *     `ah feedback respond`, or defers to the human.
 *
 * All decision-making is delegated to `ManagerHeartbeatRunner` (which is
 * dependency-injected so tests can supply mocks).
 *
 * @see specs/Public/Adaptive-Execution-Loops.milestones.org M4
 * @see specs/Public/Manager-Agent-Invocations.md §Heartbeat decision
 */

import * as path from 'node:path';
import * as fs from 'node:fs/promises';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

import { PlanningStrategy, type PhaseResult } from './planning.js';
import type { StrategyExecutionContext, Milestone, Strategy } from '../types.js';
import {
  ManagerHeartbeatRunner,
  type HeartbeatRestClient,
  type HeartbeatCliExecutor,
  type HeartbeatLlmClient,
  type HeartbeatTemplateLoader,
  type HeartbeatOptions,
  type SessionSummary,
} from '../manager-heartbeat.js';

const execFileAsync = promisify(execFile);

// =============================================================================
// Default production implementations of the injectable dependencies
// =============================================================================

/**
 * Build a REST client that talks to the campaign REST server via `ah session`
 * / `ah feedback` CLI commands (or direct HTTP in a future iteration).
 *
 * For M4 the REST surface is accessed via CLI subprocess calls so that the
 * production path uses the same binary that operators interact with, and no
 * separate HTTP client library is needed.
 */
function createDefaultRestClient(apiBaseUrl: string): HeartbeatRestClient {
  return {
    async getActiveSessions(remoteServer?: string) {
      try {
        const { stdout } = await execFileAsync('ah', [
          'session',
          'list',
          '--remote-server',
          remoteServer ?? apiBaseUrl,
          '--json',
        ]);
        const parsed = JSON.parse(stdout) as unknown[];
        return parsed
          .filter(
            (s): s is { id: string; state: string; recentMessages?: string } =>
              typeof s === 'object' && s !== null && 'id' in s,
          )
          .map(s => {
            const summary: SessionSummary = {
              id: s.id,
              state: (['active', 'parked', 'completed', 'failed'].includes(s.state)
                ? s.state
                : 'active') as 'active' | 'parked' | 'completed' | 'failed',
            };
            // `recentMessages` is an optional property; under
            // `exactOptionalPropertyTypes` we must omit it rather than assign
            // `undefined`.
            if (typeof s.recentMessages === 'string') {
              summary.recentMessages = s.recentMessages;
            }
            return summary;
          });
      } catch {
        return [];
      }
    },

    async getFeedbackRequests() {
      try {
        const { stdout } = await execFileAsync('ah', [
          'feedback',
          'list',
          '--remote-server',
          apiBaseUrl,
          '--json',
        ]);
        const parsed = JSON.parse(stdout) as unknown[];
        return parsed
          .filter(
            (r): r is { id: string; sessionId: string; question: string; createdAt: string } =>
              typeof r === 'object' && r !== null && 'id' in r && 'question' in r,
          )
          .map(r => ({
            id: r.id,
            sessionId: r.sessionId,
            question: r.question,
            createdAt: new Date(r.createdAt),
          }));
      } catch {
        return [];
      }
    },
  };
}

/** CLI executor that calls `ah session prompt` and `ah feedback respond`. */
function createDefaultCliExecutor(): HeartbeatCliExecutor {
  return {
    async sessionPrompt(sessionId: string, message: string, remoteServer?: string) {
      const args = ['session', 'prompt', sessionId, message];
      if (remoteServer) args.push('--remote-server', remoteServer);
      await execFileAsync('ah', args);
    },

    async feedbackRespond(requestId: string, answer: string, remoteServer?: string) {
      const args = ['feedback', 'respond', requestId, answer];
      if (remoteServer) args.push('--remote-server', remoteServer);
      await execFileAsync('ah', args);
    },
  };
}

/**
 * LLM client that spawns a one-shot Manager agent session and reads its output.
 *
 * For M4 we spawn `ah claude --non-interactive --prompt <text>` and capture
 * stdout. In a future milestone this can be replaced with a direct API call
 * using the loop driver's `llmProvider` config.
 */
function createDefaultLlmClient(): HeartbeatLlmClient {
  return {
    async complete(prompt: string): Promise<string> {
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
          `Manager LLM call failed: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    },
  };
}

/**
 * Template loader that reads the Manager prompt templates from ah-lib.
 *
 * Searches for the templates relative to the current working directory and the
 * loop driver's own directory (so both repo and installed forms work).
 */
function createDefaultTemplateLoader(): HeartbeatTemplateLoader {
  async function findTemplate(relPath: string): Promise<string> {
    const candidates = [
      path.join(process.cwd(), relPath),
      path.join(import.meta.dirname ?? __dirname, '../../../../', relPath),
      path.join(import.meta.dirname ?? __dirname, '../../../', relPath),
    ];
    for (const candidate of candidates) {
      try {
        return await fs.readFile(candidate, 'utf8');
      } catch {
        // Try next candidate
      }
    }
    throw new Error(`Manager template not found: ${relPath} (searched: ${candidates.join(', ')})`);
  }

  return {
    loadHeartbeatDecisionTemplate: () =>
      findTemplate('ah-lib/agents/manager/Heartbeat-Decision.md'),
    loadAnswerQuestionTemplate: () =>
      findTemplate('ah-lib/agents/manager/Answer-Implementer-Question.md'),
  };
}

// =============================================================================
// SmartLoopStrategy
// =============================================================================

/**
 * The SMART outer loop: PLANNING strategy + Manager heartbeats after each
 * implementation phase.
 *
 * The `heartbeatRunner` is injected so that tests can supply mocks without
 * spawning real agents.  Production code uses `createSmartLoopStrategy()` which
 * wires the default subprocess-based implementations.
 */
export class SmartLoopStrategy extends PlanningStrategy {
  override readonly name: Strategy = 'SMART';

  constructor(
    private readonly heartbeatRunner: ManagerHeartbeatRunner,
    private readonly heartbeatOptions: HeartbeatOptions,
  ) {
    super();
  }

  /** Override: run Manager heartbeat after each implementation phase. */
  protected override async onAfterImplementationPhase(
    context: StrategyExecutionContext,
    _implResult: PhaseResult,
    milestone: Milestone,
  ): Promise<void> {
    const { log } = context;
    log(`[smart-loop] Manager heartbeat: reviewing implementation of ${milestone.id}`);

    const opts: HeartbeatOptions = {
      ...this.heartbeatOptions,
      currentPlan: `Milestone ${milestone.id}: ${milestone.name}`,
      workspacePath: context.config.workspace,
      // Manager consent boundary from `ah implement --auto-answer` (empty =
      // legacy permissive). Governs whether the heartbeat may answer blocking
      // questions / open async-feedback requests vs. defer to the human.
      autoAnswerCategories: context.config.autoAnswerCategories,
    };

    const results = await this.heartbeatRunner.run(opts);
    for (const result of results) {
      log(
        `[smart-loop] Heartbeat decision for session ${result.sessionId}: ` +
          `action=${result.action} via=${result.deliveredVia}`,
      );
    }
  }
}

/**
 * Factory for production use: creates a `SmartLoopStrategy` with the default
 * subprocess-based dependencies (real `ah` CLI, real LLM agent).
 */
export function createSmartLoopStrategy(
  apiBaseUrl: string,
  options?: Partial<HeartbeatOptions>,
): SmartLoopStrategy {
  const runner = new ManagerHeartbeatRunner(
    createDefaultRestClient(apiBaseUrl),
    createDefaultCliExecutor(),
    createDefaultLlmClient(),
    createDefaultTemplateLoader(),
  );

  // Build the options object incrementally so optional properties are omitted
  // (not set to `undefined`) under `exactOptionalPropertyTypes`.
  const heartbeatOptions: HeartbeatOptions = {
    autonomyBias: options?.autonomyBias ?? 0.5,
    remoteServer: options?.remoteServer ?? apiBaseUrl,
  };
  if (typeof options?.specRoot === 'string') {
    heartbeatOptions.specRoot = options.specRoot;
  }

  return new SmartLoopStrategy(runner, heartbeatOptions);
}
