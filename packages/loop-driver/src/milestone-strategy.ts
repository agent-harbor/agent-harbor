/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Inner per-milestone strategy resolution for `ah implement --milestone-strategy`.
 *
 * The three input values map to:
 *   single — one implementer session per milestone (PLANNING driver strategy)
 *   backlog — curated-backlog sub-agent loop on the single milestone (CUSTOM)
 *   auto   — pick based on the milestone's :complexity: property:
 *              large → backlog, otherwise → single
 *
 * This module exposes the resolution as a pure function so TypeScript tests can
 * validate the selection logic independently of the driver infrastructure.
 *
 * @see specs/Public/Adaptive-Execution-Loops.milestones.org (Axis B, M3)
 */

/** Raw --milestone-strategy values accepted by the CLI. */
export type MilestoneStrategyInput = 'single' | 'backlog' | 'auto';

/** Resolved strategy after `auto` is expanded. The driver never sees 'auto'. */
export type ResolvedMilestoneStrategy = 'single' | 'backlog';

/**
 * Resolves the inner per-milestone strategy to either 'single' or 'backlog'.
 *
 * @param input      - Raw value from --milestone-strategy
 * @param complexity - The milestone's :complexity: value; undefined/empty = absent
 * @returns 'single' or 'backlog'
 */
export function resolveMilestoneStrategy(
  input: MilestoneStrategyInput,
  complexity: string | undefined,
): ResolvedMilestoneStrategy {
  if (input === 'single') return 'single';
  if (input === 'backlog') return 'backlog';
  // auto: large complexity → curated-backlog sub-agent loop; otherwise single session
  return complexity === 'large' ? 'backlog' : 'single';
}
