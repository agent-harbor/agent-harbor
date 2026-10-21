/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Core type definitions for the Long-Horizon Loop Driver.
 *
 * The loop driver orchestrates the 5-step execution loop:
 * 0. Launch Start-Up Agent - analyzes task and selects execution strategy
 * 1. Launch Implementation Agent - works on current milestone
 * 2. Launch Coordinator Review Agent - decides which reviewers to invoke
 * 3. Launch Review Agents - in parallel (with branching) or sequential
 * 4. Launch Supervisor Agent - merges fixes and decides next action
 *
 * @see specs/Long-Horizon-Task-Execution.md
 * @see specs/Long-Horizon-Loop-Driver.status.org
 */

import { z } from 'zod';

// Re-export types from shared packages for convenience
import type {
  StatusFile,
  Milestone,
  Deliverable,
  VerificationEntry,
  SourceFileEntry,
} from '@agent-harbor/milestones-file';

import type {
  Repository,
  Runtime,
  Agent as AgentConfig,
  Delivery,
  OutputConfig,
  CreateTaskRequest,
  CreateTaskResponse,
} from '@agent-harbor/rest-client';

// Re-export for backwards compatibility
export type {
  StatusFile,
  Milestone,
  Deliverable,
  VerificationEntry,
  SourceFileEntry,
  Repository,
  Delivery,
  OutputConfig,
  CreateTaskRequest,
  CreateTaskResponse,
};

export type { AgentConfig };
export type { Runtime };

// =============================================================================
// Strategy Types
// =============================================================================

/**
 * Execution strategies that determine how the loop driver executes tasks.
 *
 * - ONE_OFF: Single session, direct completion (simple tasks)
 * - PLANNING: Creates status.org, enters main 4-step loop (multi-milestone projects)
 * - RESEARCH: Extended research phase before implementation
 * - CUSTOM: User-defined loop modifications
 * - SPEC_WRITING: Focus on specification and design before implementation
 * - SMART: Fixed PLANNING loop supervised by Manager heartbeats (M4)
 * - PROGRAM: Manager authors a deterministic loop program that then runs (M5)
 */
export const Strategy = z.enum([
  'ONE_OFF',
  'PLANNING',
  'RESEARCH',
  'CUSTOM',
  'SPEC_WRITING',
  /** Fixed PLANNING loop supervised by Manager heartbeats (M4). */
  'SMART',
  /** Manager-authored loop program — Transparent Mode (M5). */
  'PROGRAM',
]);
export type Strategy = z.infer<typeof Strategy>;

// =============================================================================
// Loop Phase Types
// =============================================================================

/**
 * Phases of the loop driver execution.
 *
 * The loop progresses through these phases in sequence, with possible
 * returns to earlier phases based on supervisor decisions.
 */
export const LoopPhase = z.enum([
  /** Initial phase: Start-Up Agent analyzes task and selects strategy */
  'startup',
  /** Implementation Agent works on current milestone deliverables */
  'implementation',
  /** Coordinator Agent reviews implementation and selects reviewers */
  'coordination',
  /** Review Agents execute in parallel or sequential */
  'review',
  /** Supervisor Agent merges fixes and decides next action */
  'supervision',
  /** Planning phase for PLANNING strategy: creates status file */
  'planning',
  /** Loop has completed successfully */
  'completed',
  /** Loop has failed or been cancelled */
  'failed',
  /** Loop is paused awaiting human feedback */
  'paused',
]);
export type LoopPhase = z.infer<typeof LoopPhase>;

// =============================================================================
// Session Role Types
// =============================================================================

/**
 * Role of a session within the loop driver execution.
 *
 * Each session serves a specific purpose in the 5-step loop.
 */
export const SessionRole = z.enum([
  /** Start-Up Agent: analyzes task and selects execution strategy */
  'startup',
  /** Planning Agent: creates status.org for PLANNING strategy */
  'planning',
  /** Implementation Agent: works on milestone deliverables */
  'implementation',
  /** Coordinator Agent: reviews and selects reviewers */
  'coordinator',
  /** Review Agent: performs code review (various types) */
  'reviewer',
  /** Supervisor Agent: merges fixes and decides next action */
  'supervisor',
  /**
   * Synthesizer Agent: between milestones, updates `.ah/learned-context.md`
   * so subsequent milestones inherit conventions, worked-example commit SHAs,
   * and pitfalls from earlier ones.
   */
  'synthesizer',
]);
export type SessionRole = z.infer<typeof SessionRole>;

// =============================================================================
// Supervisor Decision Types
// =============================================================================

/**
 * Decisions that the Supervisor Agent can make after reviewing.
 *
 * These decisions determine the next state of the loop.
 */
export const SupervisorDecision = z.enum([
  /** Continue implementation on current milestone */
  'CONTINUE_DEVELOPMENT',
  /** Request additional review round */
  'NEW_REVIEW_ROUND',
  /** Current milestone is complete, advance to next */
  'MILESTONE_COMPLETE',
  /** All milestones complete, task finished */
  'DEVELOPMENT_COMPLETE',
  /** Cannot proceed, needs human intervention */
  'BLOCKED',
  /** Agent has abandoned the task (research needed) */
  'ABANDONED',
]);
export type SupervisorDecision = z.infer<typeof SupervisorDecision>;

// =============================================================================
// Configuration Types
// =============================================================================

/**
 * Configuration for the loop driver.
 *
 * Specifies how the loop driver should execute tasks, including
 * REST API endpoint, workspace location, and execution options.
 */
export const LoopConfigSchema = z.object({
  /** Base URL for the Agent Harbor REST API */
  apiBaseUrl: z.string().url(),

  /** Absolute path to the workspace directory */
  workspace: z.string(),

  /** Root Agent Harbor task ID this loop is orchestrating, when known. */
  taskId: z.string().optional(),

  /** Human-facing task title propagated to task-bound sub-sessions. */
  taskTitle: z.string().optional(),

  /** Initial task prompt */
  prompt: z.string(),

  /** Optional path to dump directory for data capture */
  dumpDir: z.string().optional(),

  /** Agent type to use (e.g., 'opencode') */
  agentType: z.string().default('opencode'),

  /**
   * Optional explicit model to request from the implementation agent.
   *
   * When absent, spawned sessions omit `settings.model` so each agent runtime
   * can use its native configured default.
   */
  model: z.string().trim().min(1).optional(),

  /** Working copy mode: how workspace isolation is handled */
  workingCopyMode: z.enum(['in_place', 'git_worktree', 'overlay', 'snapshot']).default('in_place'),

  /**
   * Operator's explicit sandbox choice.
   *
   * When `true`, task requests omit the `sandbox` field entirely. Per the REST
   * contract + executor semantics (`crates/ah-core/src/agent_executor.rs`),
   * launcher/ACP agents are launched with `--no-sandbox` by default and only
   * enable the sandbox when an explicit `sandbox` config is present. Omitting
   * `sandbox` is therefore the canonical "no sandbox" representation the
   * contract accepts (there is no `disabled` profile / mode in the schema).
   *
   * Defaults to `false` (leave sandbox handling to the daemon defaults).
   */
  noSandbox: z.boolean().default(false),

  /** Maximum iterations before forced termination */
  maxIterations: z.number().int().positive().default(10),

  /**
   * Optional operator deadline for an individual session, in milliseconds.
   * Absent means the session is allowed to run until a terminal lifecycle
   * event, cancellation, or a transport/process failure ends the wait.
   */
  sessionTimeoutMs: z.number().int().positive().max(2_147_483_647).optional(),

  /** Whether to enable parallel review execution (requires snapshot support) */
  parallelReviews: z.boolean().default(false),

  /** Path to status file (if using existing project with status.org) */
  statusFilePath: z.string().optional(),

  /** Force a specific strategy instead of letting Start-Up Agent decide */
  forceStrategy: Strategy.optional(),

  /** Custom loop modifications from Start-Up Agent */
  customLoop: z.record(z.string(), z.unknown()).optional(),

  /** ACP agent launch command override. When set, all sessions use this
   * command instead of auto-discovered ACP agents. */
  acpAgentCmd: z.string().optional(),

  /** LLM provider configuration forwarded to spawned agent sessions.
   *  When set, all createTask calls include this provider so agents
   *  route through the configured LLM endpoint (e.g. the LLM API Proxy). */
  llmProvider: z
    .object({
      apiStyle: z.enum(['openai', 'anthropic']),
      baseUrl: z.string(),
      apiKey: z.string(),
      model: z.string().optional(),
    })
    .optional(),

  /** Parent session ID for event fan-out. When set, all sub-sessions created
   *  by the loop driver include this ID so the REST server routes child events
   *  to the parent session. */
  parentSessionId: z.string().optional(),

  /**
   * Enables the cross-milestone learned-context supplement
   * (Enhancement 2). When true, a Synthesizer agent runs after each
   * MILESTONE_COMPLETE and rewrites `.ah/learned-context.md`; subsequent
   * milestones' implementation prompts inject that content as a
   * STATIC-for-one-milestone section between the framework base prompt
   * and the dynamic milestone content.
   */
  learnedContext: z.boolean().default(true),

  /** Soft cap for the learned-context file before the Synthesizer is told
   *  to compress older entries. */
  learnedContextMaxTokens: z.number().int().positive().default(10_000),

  /**
   * Enables the per-iteration / per-milestone process meta-reviewer
   * (Enhancement 3). When true, the loop driver computes objective
   * metrics from each session's transcript and appends them to
   * `.ah/process-observations.md`. Reading the file does not block
   * iteration progress; failures are non-fatal.
   */
  processMetaReview: z.boolean().default(true),

  /**
   * Opt-in: at end-of-task, an agent reads accumulated process
   * observations + learned context and drafts framework-prompt
   * improvements into `frameworkRepoPath`. Default off — only
   * useful for Agent Harbor framework maintainers refining the
   * loop driver's own prompts.
   */
  promptDistiller: z.boolean().default(false),

  /** Path to a writable Agent Harbor checkout where the prompt
   *  distiller writes its drafts. Required when `promptDistiller=true`. */
  frameworkRepoPath: z.string().default(''),

  /**
   * Optional override: absolute path to an existing curated-backlog file
   * to use INSTEAD OF `<workspace>/.ah/backlog.md`. Intended for testing
   * the curated-backlog loop against a pre-prepared backlog (e.g. an
   * existing migration handoff document). When set, the strategy reads
   * AND APPENDS to this file directly.
   */
  curatedBacklogPath: z.string().optional(),

  /**
   * Optional override: absolute path to a file whose contents replace
   * the per-iteration dispatch prompt. The same template substitutions
   * (`${pickedItemId}`, `${nextIterationId}`, `${backlogRelPath}`,
   * `${recentIterationNumbers}`) are applied. Intended for testing the
   * curated-backlog loop with a pre-prepared dispatcher prompt.
   */
  curatedBacklogPromptOverridePath: z.string().optional(),

  /**
   * Optional cap on outer-restart loop iterations for the curated-backlog
   * strategy. Defaults to 8 (production); set to 1 or 2 for testing.
   */
  outerMaxRestarts: z.number().int().nonnegative().optional(),

  /**
   * Inner per-milestone strategy (Axis B of `ah implement --milestone-strategy`).
   *
   * By the time LoopConfig is constructed, `auto` has been resolved by the
   * caller to either `single` or `backlog` (see `resolveMilestoneStrategy`
   * in `milestone-strategy.ts`), so this field only accepts the two concrete
   * values. Defaults to `single` (one implementer session, identical to the
   * pre-M3 behavior) so existing callers need no change.
   */
  milestoneStrategy: z.enum(['single', 'backlog']).default('single'),

  /**
   * When `milestoneStrategy='backlog'`, identifies the milestone file and
   * milestone ID that the curated-backlog loop uses as its backlog source.
   *
   * The strategy seeds `.ah/backlog.md` from the milestone's incomplete
   * deliverables and injects `milestone <ID> from <file-path>` into each
   * dispatch prompt so sub-agents know to update the milestone file.
   */
  milestoneBacklogSource: z
    .object({
      /** Absolute path to the .milestones.org file. */
      filePath: z.string(),
      /** Milestone ID to use as the backlog source (e.g. 'M3'). */
      milestoneId: z.string(),
    })
    .optional(),

  /**
   * The tier this campaign's sub-sessions are spawned at (M19).
   *
   * Resolved by `ah implement` from the milestone's `:complexity:` through the
   * OPERATOR's `[milestones] complexity-tiers` mapping, and passed here as a
   * NAME. The driver never learns which agent or model backs it — that is the
   * whole point of the indirection, and the server refuses a tier the task did
   * not declare rather than falling back to its most capable agent.
   *
   * When set, sub-session spawns send `tier` INSTEAD of `agent`: the two are
   * two answers to one question and the server refuses both together.
   *
   * @see specs/Task-Orchestration-SDK.md §"Requirements, not resources"
   */
  milestoneTier: z.string().optional(),

  /**
   * Capabilities the milestone's work NEEDS, from its `:requires:` property.
   *
   * Feature names in the vocabulary the executor fleet already advertises
   * (`os.windows`, `gpu.metal`, …). Matched as a conjunction with the task's
   * own fleet requirements, so they can only narrow the reachable set — a
   * requirement nothing advertises is a placement failure naming the feature,
   * never a session that ran somewhere wrong.
   */
  milestoneRequires: z.array(z.string()).default([]),

  /**
   * Enable Manager heartbeat decisions after each implementation phase
   * (required for the SMART strategy; ignored for PLANNING/CUSTOM/ONE_OFF).
   *
   * When true, a Manager LLM turn fires after each implementation session,
   * reads the implementer's state, and delivers a continue/steer via
   * `ah session prompt` or answers a parked question via `ah feedback respond`.
   *
   * @see milestones/Adaptive-Execution-Loops.milestones.org M4
   * @see ah-lib/agents/manager/Heartbeat-Decision.md
   */
  managerHeartbeatEnabled: z.boolean().default(false),

  /**
   * Effective autonomy bias for the Manager heartbeat (0.0–1.0).
   *
   * Higher values allow more autonomous decisions (product calls, answering
   * parked questions). The system computes a per-request bias that grows with
   * elapsed time; this value serves as the baseline cap.
   */
  managerAutonomyBias: z.number().min(0).max(1).default(0.5),

  /**
   * Absolute path to the project's spec root, injected into Manager heartbeat
   * prompts as `{{SPEC_ROOT}}` so the Manager can read authoritative requirements.
   */
  managerSpecRoot: z.string().optional(),

  /**
   * Manager consent boundary — the `--auto-answer` categories the Manager may
   * answer automatically on the user's behalf instead of escalating to a human.
   * Mirrors the Rust `AutoAnswerCategory` set
   * (`questions | permissions | feedback | product-decisions | all | none`),
   * plus `safety-prompts`, which `all` does not cover and so must be named.
   * An empty array means "unspecified" (legacy permissive behaviour); a non-empty
   * set — including the single-element `['none']` — is enforced against the
   * Manager's chosen action (see `consentBoundaryFromCategories`).
   */
  autoAnswerCategories: z.array(z.string()).default([]),

  /**
   * When true, the loop driver bypasses the agent-harbor daemon entirely
   * and spawns the agent CLI directly as a subprocess. Useful for
   * lightweight end-to-end validation of prompts and the loop algorithm
   * without the daemon's REST/SSE plumbing. The daemon-backed path
   * (default) remains the production mode.
   */
  directSpawn: z.boolean().default(false),

  /**
   * Path or PATH-resolvable name of the agent CLI binary used by
   * `directSpawn`. Defaults to `claude`. Ignored when directSpawn=false.
   *
   * Used when `agentType` selects the claude direct-spawn path.
   */
  claudeBinary: z.string().default('claude'),

  /**
   * Path or PATH-resolvable name of the codex CLI binary used by
   * `directSpawn` when `agentType` selects the codex direct-spawn path.
   * Defaults to `codex`.
   */
  codexBinary: z.string().default('codex'),
});
export type LoopConfig = z.infer<typeof LoopConfigSchema>;

// =============================================================================
// State Types
// =============================================================================

/**
 * Current state of the loop driver execution.
 *
 * Tracks progress through the loop, including current phase,
 * iteration count, and session history.
 */
export interface LoopState {
  /** Unique identifier for this loop execution */
  loopId: string;

  /** Current phase of execution */
  phase: LoopPhase;

  /** Selected execution strategy */
  strategy: Strategy | null;

  /** Current iteration number (0-indexed) */
  iteration: number;

  /** Current milestone being worked on (if using PLANNING strategy) */
  currentMilestone: string | null;

  /** IDs of all sessions created during this loop execution */
  sessionIds: string[];

  /** ID of the currently active session (if any) */
  activeSessionId: string | null;

  /** History of phase transitions with timestamps */
  phaseHistory: PhaseTransition[];

  /** Error message if loop failed */
  error: string | null;

  /** Timestamp when loop started */
  startedAt: Date;

  /** Timestamp when loop ended (if completed or failed) */
  endedAt: Date | null;
}

/**
 * Record of a phase transition in the loop.
 */
export interface PhaseTransition {
  /** Phase transitioned from */
  from: LoopPhase;

  /** Phase transitioned to */
  to: LoopPhase;

  /** Timestamp of transition */
  timestamp: Date;

  /** Reason for transition (e.g., supervisor decision) */
  reason: string;

  /** Associated session ID (if any) */
  sessionId: string | null;
}

// =============================================================================
// Result Types
// =============================================================================

/**
 * Result of loop driver execution.
 *
 * Contains the final state, outcome, and any artifacts produced.
 */
export interface LoopResult {
  /** Final state of the loop */
  state: LoopState;

  /** Whether the loop completed successfully */
  success: boolean;

  /** Final supervisor decision (if reached supervision phase) */
  decision: SupervisorDecision | null;

  /** Summary of what was accomplished */
  summary: string;

  /** Milestones that were completed during this loop run */
  completedMilestones: string[];

  /** Path to dump directory (if data capture was enabled) */
  dumpDir: string | null;

  /** Total duration in milliseconds */
  durationMs: number;
}

// =============================================================================
// Session Types
// =============================================================================

/**
 * Information about a session created by the loop driver.
 */
export interface LoopSession {
  /** Session ID from REST API */
  id: string;

  /** Role of this session in the loop */
  role: SessionRole;

  /** Iteration this session belongs to */
  iteration: number;

  /** Prompt sent to the session */
  prompt: string;

  /** Session status */
  status:
    | 'queued'
    | 'provisioning'
    | 'running'
    | 'pausing'
    | 'paused'
    | 'resuming'
    | 'stopping'
    | 'stopped'
    | 'completed'
    | 'failed'
    | 'cancelled';

  /** Timestamp when session was created */
  createdAt: Date;

  /** Timestamp when session ended (if finished) */
  endedAt: Date | null;

  /** Exit reason or error (if applicable) */
  exitReason: string | null;
}

// =============================================================================
// Start-Up Agent Types
// =============================================================================

/**
 * Planning hints for the PLANNING strategy.
 *
 * Provides the implementation agent with structured guidance
 * on how to approach the task.
 */
export interface PlanningHints {
  /** Suggested milestones for the status file (e.g., ["M1: Core data model", "M2: API endpoints"]) */
  suggestedMilestones: string[];

  /** Estimated complexity of the task */
  estimatedComplexity: 'low' | 'medium' | 'high';

  /** Key technical challenges to address (optional) */
  keyTechnicalChallenges?: string[] | undefined;
}

/**
 * Configuration for CUSTOM loop execution.
 *
 * Describes the specialized iteration pattern for exploratory
 * or systematic tasks like bug hunting or security audits.
 */
export interface CustomLoopConfig {
  /** Type of custom loop */
  loopType:
    | 'bug_hunt'
    | 'security_audit'
    | 'spec_validation'
    | 'performance_tuning'
    | 'custom'
    | 'curated_backlog';

  /** Maximum iterations before forced termination (required for safety) */
  maxIterations: number;

  /** Optional path to focus on within the workspace */
  targetPath?: string | undefined;

  /** Human-readable description of the loop behavior */
  description: string;

  /** Custom stopping conditions (for 'custom' loopType) */
  stoppingConditions?: string[] | undefined;
}

/**
 * Configuration for SPEC_WRITING strategy.
 *
 * Determines the depth and scope of specification generation.
 */
export interface SpecWritingConfig {
  /** Type of specification process */
  specType: 'quick' | 'deep';

  /** Brief description for the spec writing process */
  productBrief?: string | undefined;

  /** Scope of the specification */
  scope?: 'product' | 'subsystem' | 'feature' | undefined;

  /** Document tiers to generate (1-5 per Document Taxonomy) */
  documentTiers?: number[] | undefined;

  /** Research areas to focus on */
  researchAreas?: ('market' | 'technical' | 'compliance')[] | undefined;
}

/**
 * Output from the Start-Up Agent's strategy selection.
 *
 * The Start-Up Agent analyzes the task prompt and repository context
 * to select the optimal execution strategy. This decision includes
 * strategy-specific hints that guide subsequent phases.
 *
 * @see specs/Long-Horizon-Task-Execution.md - Execution strategies section
 */
export interface StartupDecision {
  /** Selected execution strategy */
  strategy: Strategy;

  /** Detailed reasoning for the strategy selection */
  reasoning: string;

  /**
   * Planning hints for PLANNING strategy.
   *
   * Provides suggested milestones and complexity assessment
   * to help structure the status file creation.
   */
  planningHints?: PlanningHints | undefined;

  /**
   * Research questions for RESEARCH strategy.
   *
   * Specific questions that should be answered before
   * proceeding with implementation planning.
   */
  researchQuestions?: string[] | undefined;

  /**
   * Custom loop configuration for CUSTOM strategy.
   *
   * Defines the specialized iteration pattern and
   * stopping conditions for exploratory tasks.
   */
  customLoopConfig?: CustomLoopConfig | undefined;

  /**
   * Spec writing configuration for SPEC_WRITING strategy.
   *
   * Determines the scope and depth of specification
   * generation before implementation begins.
   */
  specWritingConfig?: SpecWritingConfig | undefined;
}

/**
 * Zod schema for validating StartupDecision from agent output.
 *
 * Used to parse and validate the JSON output from the Start-Up Agent.
 */
export const StartupDecisionSchema = z.object({
  strategy: Strategy,
  reasoning: z.string(),
  planningHints: z
    .object({
      suggestedMilestones: z.array(z.string()),
      estimatedComplexity: z.enum(['low', 'medium', 'high']),
      keyTechnicalChallenges: z.array(z.string()).optional(),
    })
    .optional(),
  researchQuestions: z.array(z.string()).optional(),
  customLoopConfig: z
    .object({
      loopType: z.enum([
        'bug_hunt',
        'security_audit',
        'spec_validation',
        'performance_tuning',
        'custom',
        'curated_backlog',
      ]),
      maxIterations: z.number().int().positive(),
      targetPath: z.string().optional(),
      description: z.string(),
      stoppingConditions: z.array(z.string()).optional(),
    })
    .optional(),
  specWritingConfig: z
    .object({
      specType: z.enum(['quick', 'deep']),
      productBrief: z.string().optional(),
      scope: z.enum(['product', 'subsystem', 'feature']).optional(),
      documentTiers: z.array(z.number().int().min(1).max(5)).optional(),
      researchAreas: z.array(z.enum(['market', 'technical', 'compliance'])).optional(),
    })
    .optional(),
});

// =============================================================================
// Status File Types (re-exported from @agent-harbor/milestones-file)
// =============================================================================
// See types imported at top of file

// =============================================================================
// Event Types (for SSE)
// =============================================================================

/**
 * Events emitted by the loop driver during execution.
 */
export type LoopEvent =
  | PhaseChangeEvent
  | SessionStartEvent
  | SessionEndEvent
  | IterationStartEvent
  | DecisionEvent
  | ErrorEvent
  | ProgressEvent;

export interface PhaseChangeEvent {
  type: 'phase_change';
  loopId: string;
  from: LoopPhase;
  to: LoopPhase;
  reason: string;
  timestamp: Date;
}

export interface SessionStartEvent {
  type: 'session_start';
  loopId: string;
  sessionId: string;
  role: SessionRole;
  iteration: number;
  timestamp: Date;
}

export interface SessionEndEvent {
  type: 'session_end';
  loopId: string;
  sessionId: string;
  role: SessionRole;
  status: string;
  timestamp: Date;
}

export interface IterationStartEvent {
  type: 'iteration_start';
  loopId: string;
  iteration: number;
  milestone: string | null;
  timestamp: Date;
}

export interface DecisionEvent {
  type: 'decision';
  loopId: string;
  decision: SupervisorDecision;
  reasoning: string;
  timestamp: Date;
}

export interface ErrorEvent {
  type: 'error';
  loopId: string;
  error: string;
  phase: LoopPhase;
  timestamp: Date;
}

export interface ProgressEvent {
  type: 'progress';
  loopId: string;
  message: string;
  timestamp: Date;
}

// =============================================================================
// Execution Strategy Types
// =============================================================================

/**
 * Interface for execution strategies.
 *
 * Strategies determine how the loop driver executes tasks based on the
 * Start-Up Agent's decision. Each strategy implements a different execution
 * flow optimized for specific task types.
 *
 * Available strategies:
 * - ONE_OFF: Single session, direct completion
 * - PLANNING: Creates status.org, enters main 4-step loop
 * - RESEARCH: Extended research phase before implementation
 * - CUSTOM: User-defined loop modifications
 * - SPEC_WRITING: Specification writing before implementation
 *
 * @see specs/Long-Horizon-Task-Execution.md
 */
export interface ExecutionStrategy {
  /** Strategy name for logging and identification */
  readonly name: Strategy;

  /**
   * Executes the strategy.
   *
   * @param context - Execution context with driver, decision, and config
   * @returns Loop execution result
   */
  execute(context: StrategyExecutionContext): Promise<StrategyResult>;
}

/**
 * Context provided to strategy execution.
 *
 * Contains all the information a strategy needs to execute, including
 * access to the API client, configuration, and state management helpers.
 */
export interface StrategyExecutionContext {
  /** Loop configuration */
  config: LoopConfig;

  /** Start-Up Agent's decision with strategy-specific hints */
  decision: StartupDecision;

  /** Current loop state (read-only, use helpers to modify) */
  state: Readonly<LoopState>;

  /** API client for REST API calls */
  apiClient: StrategyApiClient;

  /** Optional dump recorder for capturing activity */
  recorder: StrategyDumpRecorder | null;

  /** Optional feedback manager for human-in-the-loop interactions */
  feedbackManager?: StrategyFeedbackManager | undefined;

  /** Helper to transition to a new phase */
  transitionTo: (phase: LoopPhase, reason: string, decision?: SupervisorDecision) => Promise<void>;

  /** Helper to emit a loop event */
  emit: (event: LoopEvent) => void;

  /** Helper to log messages */
  log: (message: string) => void;

  /** Helper to increment and durably persist the iteration counter */
  incrementIteration: () => Promise<void>;

  /** Helper to set and durably persist the current milestone */
  setCurrentMilestone: (milestoneId: string | null) => Promise<void>;

  /** Helper to add a session ID to the list */
  addSessionId: (sessionId: string) => Promise<void>;

  /** Helper to set/clear the active session ID */
  setActiveSessionId: (sessionId: string | null) => Promise<void>;

  /** Helper to set and durably persist the error message */
  setError: (error: string | null) => Promise<void>;

  /** Helper to update and durably persist the strategy in state */
  setStrategy: (strategy: Strategy) => Promise<void>;

  /** Check if the loop has been cancelled */
  isCancelled: () => boolean;

  /** Aborted when immediate loop cancellation must stop an active event wait. */
  abortSignal?: AbortSignal;

  /**
   * Pause checkpoint - should be called at safe points in the loop.
   * Returns true if execution should continue, false if cancelled.
   */
  pauseCheckpoint: () => Promise<boolean>;

  /**
   * Check for pending feedback and deliver to current session.
   * Should be called before each phase to ensure feedback is delivered.
   */
  checkAndDeliverFeedback: () => Promise<StrategyFeedbackRecord[]>;
}

/**
 * Feedback record type for strategies.
 */
export interface StrategyFeedbackRecord {
  request: {
    id: string;
    question: string;
    type: string;
    priority: string;
  };
  response?: {
    value: string;
    notes?: string;
  };
}

/**
 * Feedback manager interface for strategies.
 */
export interface StrategyFeedbackManager {
  /**
   * Creates a new feedback request.
   */
  createRequest(request: {
    type: 'question' | 'options' | 'confirmation' | 'information';
    question: string;
    context?: string | undefined;
    priority?: 'low' | 'normal' | 'high' | 'critical' | undefined;
    options?: Array<{ id: string; label: string; description?: string | undefined }> | undefined;
    timeoutMs?: number | undefined;
  }): Promise<{ id: string }>;

  /**
   * Checks if there are pending feedback requests.
   */
  hasPendingRequests(): boolean;

  /**
   * Gets pending request count.
   */
  getPendingRequests(): Array<{ id: string; question: string }>;

  /**
   * Waits for a specific feedback response.
   */
  waitForResponse(
    requestId: string,
    timeoutMs?: number | undefined,
  ): Promise<{ value: string; notes?: string | undefined } | null>;
}

/**
 * API client interface for strategies.
 *
 * Provides a subset of ApiClient methods that strategies need.
 */
export interface StrategyApiClient {
  createTask(request: CreateTaskRequest): Promise<CreateTaskResponse>;
  spawnSubSession(
    taskId: string,
    request: SpawnSubSessionRequest,
  ): Promise<SpawnSubSessionResponse>;
  getSession(id: string): Promise<StrategySession>;
  cancelSession(id: string): Promise<void>;
  sendMessage(id: string, message: string): Promise<{ status: string }>;
  getSessionEventsUrl(id: string): string;
}

export interface SpawnSubSessionRequest {
  role: string;
  prompt: string;
  agent?: AgentConfig;
  parentSessionIds?: string[];
  continuesFrom?: string;
  labels?: Record<string, string>;
  metadata?: unknown;
  timeoutMinutes?: number;
  /**
   * What this work NEEDS — never which machine to use (M19).
   *
   * Short form (`{ feature: 'os.windows' }`) or the explicit
   * `RequiredFeature` shape; the server normalizes both into the one type its
   * existing placement matcher takes.
   */
  requires?: Array<Record<string, unknown>>;
  /**
   * Which class of agent this work deserves, resolved through the task's
   * `agents[]`. Mutually exclusive with `agent`.
   */
  tier?: string;
}

export interface SpawnSubSessionResponse {
  id: string;
  role?: string;
  iteration?: number;
  status: string;
  parentSessionIds?: string[];
  continuesFrom?: string;
  prompt?: string;
  labels?: Record<string, string>;
}

/**
 * Simplified session type for strategy use.
 */
export interface StrategySession {
  id: string;
  status: string;
}

// CreateTaskRequest and CreateTaskResponse are imported from @agent-harbor/rest-client
// and re-exported at the top of this file.

/**
 * Dump recorder interface for strategies.
 *
 * Provides a subset of DumpRecorder methods that strategies need.
 */
export interface StrategyDumpRecorder {
  recordApiRequest(request: { method: string; url: string; body?: unknown }): Promise<void>;
  recordApiResponse(response: {
    method: string;
    url: string;
    status: number;
    body?: unknown;
  }): Promise<void>;
  recordSseEvent(event: unknown): Promise<void>;
  startSession(sessionId: string, role: SessionRole, iteration: number): Promise<string>;
  recordSessionPrompt(sessionDir: string, prompt: string): Promise<void>;
  recordSessionTranscriptEvent(sessionDir: string, event: unknown): Promise<void>;
  endSession(
    sessionDir: string,
    result: {
      sessionId: string;
      role: SessionRole;
      iteration: number;
      status: string;
      startedAt: string;
      endedAt: string;
      exitReason?: string;
      error?: string;
    },
  ): Promise<void>;
  recordStatusFileSnapshot(content: string, label: string): Promise<string>;
  /** Record a feedback request to the dump */
  recordFeedbackRequest(feedbackId: string, request: Record<string, unknown>): Promise<void>;
  /** Record a feedback response to the dump */
  recordFeedbackResponse(feedbackId: string, response: Record<string, unknown>): Promise<void>;
}

/**
 * Result from strategy execution.
 */
export interface StrategyResult {
  /** Whether the strategy completed successfully */
  success: boolean;

  /** Final supervisor decision (if applicable) */
  decision: SupervisorDecision | null;

  /** Summary of what was accomplished */
  summary: string;

  /** Milestones that were completed during execution */
  completedMilestones: string[];
}

// =============================================================================
// API Response Types (re-exported from @agent-harbor/rest-client)
// =============================================================================
// See types imported at top of file
