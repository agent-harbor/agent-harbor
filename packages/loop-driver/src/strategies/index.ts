/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Strategy exports for the Loop Driver.
 *
 * Provides execution strategies that determine how tasks are executed
 * based on the Start-Up Agent's decision.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 */

export { OneOffStrategy, createOneOffStrategy } from './one-off.js';
export { PlanningStrategy, createPlanningStrategy } from './planning.js';
export { CuratedBacklogStrategy, createCuratedBacklogStrategy } from './curated-backlog.js';
export { SmartLoopStrategy, createSmartLoopStrategy } from './smart-loop.js';
export { ProgramLoopStrategy, createProgramLoopStrategy } from './program-loop.js';

// Re-export types
export type { ExecutionStrategy, StrategyExecutionContext, StrategyResult } from '../types.js';
export type { BacklogItem, ParsedBacklog } from './curated-backlog.js';
export type { PhaseResult } from './planning.js';
export type {
  ProgramAuthorContext,
  ProgramAuthorLlmClient,
  ProgramArtifactPersister,
  ProgramExecutor,
} from './program-loop.js';

import type { Strategy, ExecutionStrategy } from '../types.js';
import { OneOffStrategy } from './one-off.js';
import { PlanningStrategy } from './planning.js';
import { CuratedBacklogStrategy } from './curated-backlog.js';
import { createSmartLoopStrategy } from './smart-loop.js';
import { createProgramLoopStrategy } from './program-loop.js';

/**
 * Gets the appropriate strategy class for a given strategy type.
 *
 * @param strategy - Strategy type from Start-Up Agent decision
 * @returns Execution strategy instance
 * @throws Error if strategy is not implemented
 */
export function getStrategy(strategy: Strategy, apiBaseUrl?: string): ExecutionStrategy {
  switch (strategy) {
    case 'ONE_OFF':
      return new OneOffStrategy();

    case 'PLANNING':
      return new PlanningStrategy();

    case 'SMART':
      // Fixed PLANNING loop supervised by Manager heartbeats (M4).
      return createSmartLoopStrategy(apiBaseUrl ?? 'http://127.0.0.1:3001/api/v1');

    case 'PROGRAM':
      // Manager-authored loop program — Transparent Mode (M5).
      return createProgramLoopStrategy(apiBaseUrl ?? 'http://127.0.0.1:3001/api/v1');

    case 'RESEARCH':
      // RESEARCH will be implemented in a future milestone
      // For now, fall back to PLANNING with research hints
      throw new Error('RESEARCH strategy not yet implemented - use PLANNING with research hints');

    case 'CUSTOM':
      // The default implementation of CUSTOM is the Curated Backlog Loop —
      // a persistent backlog file accumulates open items, completed iterations,
      // and worked-example commit SHAs. See specs/Public/Long-Horizon-Task-Execution.md
      // (CUSTOM LOOP Strategy) for design rationale.
      return new CuratedBacklogStrategy();

    case 'SPEC_WRITING':
      // SPEC_WRITING will be implemented in a future milestone
      throw new Error('SPEC_WRITING strategy not yet implemented');

    default: {
      // Type guard to ensure exhaustive check
      const _exhaustive: never = strategy;
      throw new Error(`Unknown strategy: ${_exhaustive}`);
    }
  }
}

/**
 * Checks if a strategy is currently implemented.
 *
 * @param strategy - Strategy type to check
 * @returns true if the strategy is implemented
 */
export function isStrategyImplemented(strategy: Strategy): boolean {
  switch (strategy) {
    case 'ONE_OFF':
    case 'PLANNING':
    case 'SMART':
    case 'CUSTOM':
    case 'PROGRAM':
      return true;

    case 'RESEARCH':
    case 'SPEC_WRITING':
      return false;

    default:
      return false;
  }
}
