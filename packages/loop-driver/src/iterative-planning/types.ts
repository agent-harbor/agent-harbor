/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for the iterative-planning execution mode.
 *
 * The iterative-planning mode is a `taskExecutor.mode` discriminator on the
 * `agent-harbor` engine (the TypeScript Loop Driver). When the REST server
 * routes a task with `taskExecutor.mode === "iterative-planning"` to the
 * driver, the bundle below describes which prompt templates to load and how
 * to substitute placeholders.
 *
 * @see specs/Public/Iterative-Planning.md - "Properties surfaced to the backend"
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M6
 */

import { z } from 'zod';

// =============================================================================
// Iteration mode
// =============================================================================

/**
 * Iteration-mode values accepted by the outer agent.
 *
 * - `"1"` — draft only, no review loop
 * - `"auto"` — review until two reviewers report clean, with a safety cap
 * - `"<N>"` — exactly N review-and-fix iterations followed by a final
 *   review-only pass (where N is a positive integer encoded as a string)
 */
export const IterationModeSchema = z.union([
  z.literal('auto'),
  z
    .string()
    .regex(/^[1-9][0-9]*$/, 'iteration must be "auto" or a positive integer string')
    .brand<'IterationMode'>(),
]);
export type IterationMode = z.infer<typeof IterationModeSchema>;

// =============================================================================
// Sub-agent role
// =============================================================================

/**
 * Sub-agent roles the orchestrator can request via
 * `POST /tasks/{id}/sub-sessions`. The driver maps each role to a template
 * path in the `iterativePlanning.subAgentPrompts` bundle.
 */
export const IterativePlanningSubAgentRoleSchema = z.enum([
  'discovery',
  'structural-review',
  'technical-review',
]);
export type IterativePlanningSubAgentRole = z.infer<typeof IterativePlanningSubAgentRoleSchema>;

// =============================================================================
// Phase
// =============================================================================

/**
 * Phases the orchestrator transitions through. The driver emits a
 * `phase-transition` event on the task event stream every time the
 * orchestrator (or the driver itself, on a critical-phase failure) reports
 * entering one of these phases. Frontends render progress from this stream.
 *
 * Phase semantics mirror the outer-agent prompt at
 * `ah-lib/workflows/iterative-planning/outer-agent.md`:
 *
 * - `Discovery` — Phase A: structured inventory production
 * - `Draft` — Phase B: initial milestone-file write
 * - `Review` — Phase C: structural + technical review pass
 * - `Fix` — Phase D: apply review findings as targeted edits
 * - `FinalReview` — Phase E: one review-only pass at the end of the loop
 * - `Report` — Phase F: end-of-session summary
 */
export const IterativePlanningPhase = z.enum([
  'Discovery',
  'Draft',
  'Review',
  'Fix',
  'FinalReview',
  'Report',
]);
export type IterativePlanningPhase = z.infer<typeof IterativePlanningPhase>;

/**
 * Phases considered critical for the failure semantics in IP-M6's "Error
 * path" deliverable: a sub-session failure during one of these phases fails
 * the whole task with exit code 3. Failures during a review iteration are
 * reported but do not fail the task — the orchestrator decides whether to
 * retry (per IP-M8).
 */
export const CRITICAL_PHASES: ReadonlyArray<IterativePlanningPhase> = ['Discovery', 'Draft'];

/**
 * Exit code returned by the driver when a critical-phase sub-session fails.
 *
 * Matches `specs/Public/Iterative-Planning.md` "Exit codes" entry 3:
 *
 *   `3` — sub-agent dispatch failure (LLM provider unreachable, REST
 *         backend rejected a sub-session request)
 */
export const CRITICAL_PHASE_FAILURE_EXIT_CODE = 3;

// =============================================================================
// Bundle (request payload, mirrors REST contract)
// =============================================================================

/**
 * Paths to the three sub-agent prompt templates the orchestrator dispatches.
 *
 * Note: keys mirror the REST contract precisely (camelCase, not
 * kebab-case as in the sub-agent role enum). The driver maps roles to keys
 * via {@link SUB_AGENT_ROLE_TO_BUNDLE_KEY}.
 */
export const IterativePlanningSubAgentPromptsSchema = z.object({
  discovery: z.string(),
  structuralReview: z.string(),
  technicalReview: z.string(),
});
export type IterativePlanningSubAgentPrompts = z.infer<
  typeof IterativePlanningSubAgentPromptsSchema
>;

/**
 * The `taskExecutor.iterativePlanning` property bundle. The REST server
 * forwards this payload verbatim to the driver after IP-M5 validation
 * accepts the request.
 */
export const IterativePlanningBundleSchema = z.object({
  /** Resolved milestone-file output path (relative to repo root or absolute). */
  outputPath: z.string(),

  /** Iteration mode: `"1"`, `"auto"`, or a positive integer string. */
  iteration: IterationModeSchema,

  /** Safety cap for `auto` mode. Optional; default 5 if omitted. */
  maxIterations: z.number().int().positive().optional(),

  /** When true, the final review-only pass is skipped. */
  noFinalReview: z.boolean().optional(),

  /**
   * Path to the outer-agent prompt template (typically
   * `ah-lib/workflows/iterative-planning/outer-agent.md`). May be relative
   * to repo root or absolute. May also be a pre-substituted prompt string
   * — the driver detects substitution via the absence of any `{{...}}`
   * placeholder.
   */
  outerAgentPrompt: z.string(),

  /** Paths to the three sub-agent prompt templates. */
  subAgentPrompts: IterativePlanningSubAgentPromptsSchema,

  /** Pre-identified relevant specs surfaced to discovery and the outer agent. */
  relatedSpecs: z.array(z.string()).optional(),

  /** Path to the milestone-file format spec (cited in templates). */
  milestonesSpecPath: z.string().optional(),
});
export type IterativePlanningBundle = z.infer<typeof IterativePlanningBundleSchema>;

/**
 * Mapping from the orchestrator-facing role name (`discovery`,
 * `structural-review`, `technical-review`) to the camelCase key on
 * {@link IterativePlanningSubAgentPrompts}. This mapping is the single
 * source of truth for role routing.
 */
export const SUB_AGENT_ROLE_TO_BUNDLE_KEY: Record<
  IterativePlanningSubAgentRole,
  keyof IterativePlanningSubAgentPrompts
> = {
  discovery: 'discovery',
  'structural-review': 'structuralReview',
  'technical-review': 'technicalReview',
};

// =============================================================================
// Events surfaced to the task event stream
// =============================================================================

/**
 * Phase-transition event emitted on the task's event stream every time the
 * orchestrator (or the driver) reports entering a new
 * {@link IterativePlanningPhase}.
 */
export interface IterativePlanningPhaseEvent {
  type: 'iterative_planning_phase';
  taskId: string;
  phase: IterativePlanningPhase;
  /** Iteration index. `Discovery`/`Draft`/`Report` are iteration 0;
   *  `Review`/`Fix`/`FinalReview` carry the iteration number they were
   *  performed in (1-based to match human-readable iteration numbers). */
  iteration: number;
  timestamp: Date;
  /** Optional context: which sub-session triggered this phase, if any. */
  sessionId?: string;
  /** Optional human-readable message. */
  message?: string;
}

/**
 * Sub-session failure event. Emitted whenever a sub-session ends with a
 * non-completed status. If the failed phase is critical the driver also
 * fails the task; otherwise the event is informational only (the
 * orchestrator decides on retry).
 */
export interface IterativePlanningSubSessionFailureEvent {
  type: 'iterative_planning_subsession_failure';
  taskId: string;
  phase: IterativePlanningPhase;
  role: IterativePlanningSubAgentRole;
  sessionId: string;
  error: string;
  /** True if the failure transitioned the task to `failed`. */
  failedTask: boolean;
  timestamp: Date;
}

export type IterativePlanningEvent =
  | IterativePlanningPhaseEvent
  | IterativePlanningSubSessionFailureEvent;

// =============================================================================
// Task lifecycle
// =============================================================================

/**
 * Terminal status of an iterative-planning task.
 *
 * - `completed` — the orchestrator finished cleanly (Phase F reached).
 * - `failed` — a critical phase (Discovery or Draft) failed, or the
 *   orchestrator session itself errored out. Carries
 *   {@link CRITICAL_PHASE_FAILURE_EXIT_CODE} on critical failure.
 * - `cancelled` — the user cancelled the task before completion.
 */
export type IterativePlanningTaskStatus = 'completed' | 'failed' | 'cancelled';

/**
 * Result returned by {@link IterativePlanningDispatcher.run} or
 * {@link IterativePlanningDispatcher.report}.
 */
export interface IterativePlanningResult {
  taskId: string;
  status: IterativePlanningTaskStatus;
  /** Exit code matching `specs/Public/Iterative-Planning.md` "Exit codes". */
  exitCode: number;
  /** Optional error message when status is `failed`. */
  error?: string;
  /** All phase events emitted during the run (in order). */
  events: ReadonlyArray<IterativePlanningEvent>;
}
