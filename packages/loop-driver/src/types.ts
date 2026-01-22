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
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import { z } from 'zod';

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
 */
export const Strategy = z.enum(['ONE_OFF', 'PLANNING', 'RESEARCH', 'CUSTOM', 'SPEC_WRITING']);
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

  /** Initial task prompt */
  prompt: z.string(),

  /** Optional path to dump directory for data capture */
  dumpDir: z.string().optional(),

  /** Agent type to use (e.g., 'opencode') */
  agentType: z.string().default('opencode'),

  /** Model to use (e.g., 'opencode/grok-code') */
  model: z.string().default('opencode/grok-code'),

  /** Working copy mode: how workspace isolation is handled */
  workingCopyMode: z.enum(['in_place', 'git_worktree', 'overlay', 'snapshot']).default('in_place'),

  /** Maximum iterations before forced termination */
  maxIterations: z.number().int().positive().default(10),

  /** Timeout for individual sessions in milliseconds */
  sessionTimeoutMs: z.number().int().positive().default(600000), // 10 minutes

  /** Whether to enable parallel review execution (requires snapshot support) */
  parallelReviews: z.boolean().default(false),

  /** Path to status file (if using existing project with status.org) */
  statusFilePath: z.string().optional(),

  /** Force a specific strategy instead of letting Start-Up Agent decide */
  forceStrategy: Strategy.optional(),

  /** Custom loop modifications from Start-Up Agent */
  customLoop: z.record(z.string(), z.unknown()).optional(),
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
 * Output from the Start-Up Agent's strategy selection.
 */
export interface StartupDecision {
  /** Selected execution strategy */
  strategy: Strategy;

  /** Reasoning for the strategy selection */
  reasoning: string;

  /** Custom loop modifications (for CUSTOM strategy) */
  customLoop?: Record<string, unknown>;

  /** Planning hints (for PLANNING strategy) */
  planningHints?: string[];

  /** Research questions (for RESEARCH strategy) */
  researchQuestions?: string[];

  /** Spec writing guidance (for SPEC_WRITING strategy) */
  specWriting?: {
    focusAreas: string[];
    deliverables: string[];
  };
}

// =============================================================================
// Status File Types
// =============================================================================

/**
 * Structured representation of a status.org file.
 *
 * @see specs/Public/Status-Files.md
 */
export interface StatusFile {
  /** Title from #+TITLE header */
  title: string;

  /** Document-level properties */
  document: {
    nextSteps: string;
    lastUpdated: string;
    currentMilestone: string;
  };

  /** Introduction section */
  introduction: {
    initiativeGoals: string;
    relatedSpecs: string[];
    content: string;
  };

  /** Milestones array */
  milestones: Milestone[];

  /** Optional references section */
  references?: string[];
}

/**
 * A milestone in the status file.
 */
export interface Milestone {
  /** Milestone ID (e.g., 'M0', 'M1') */
  id: string;

  /** Milestone name */
  name: string;

  /** Milestone status */
  status: 'planned' | 'in_progress' | 'completed' | 'blocked';

  /** Deliverables with completion status */
  deliverables: Deliverable[];

  /** Verification entries */
  verification: VerificationEntry[];

  /** Implementation details (may be empty for planned milestones) */
  implementationDetails: string;

  /** Key source files */
  keySourceFiles: SourceFileEntry[];

  /** Outstanding tasks */
  outstandingTasks: string[];
}

/**
 * A deliverable item in a milestone.
 */
export interface Deliverable {
  /** Deliverable description */
  description: string;

  /** Whether the deliverable is completed */
  completed: boolean;
}

/**
 * A verification entry in a milestone.
 */
export interface VerificationEntry {
  /** Test name (must be greppable) */
  testName: string;

  /** Human-readable description */
  description: string;

  /** Test status */
  status: 'pending' | 'passing' | 'failing';

  /** Path to file containing the test (required when not pending) */
  file?: string;
}

/**
 * A key source file entry.
 */
export interface SourceFileEntry {
  /** Path to the source file */
  path: string;

  /** Description of what the file does */
  description: string;
}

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
// API Response Types (reused from webui/app/src/lib/api.ts)
// =============================================================================

/**
 * Repository configuration for task creation.
 */
export interface Repository {
  mode: 'git' | 'upload' | 'none';
  url?: string;
  branch?: string;
  commit?: string;
}

/**
 * Runtime configuration for task creation.
 */
export interface Runtime {
  type: 'devcontainer' | 'local' | 'disabled';
  devcontainerPath?: string;
  resources?: {
    cpu?: number;
    memoryMiB?: number;
  };
}

/**
 * Agent configuration for task creation.
 */
export interface AgentConfig {
  type: string;
  version: string;
  settings?: Record<string, unknown>;
}

/**
 * Delivery configuration for task creation.
 */
export interface Delivery {
  mode: 'pr' | 'branch' | 'patch';
  targetBranch?: string;
}

/**
 * Output configuration for task creation.
 */
export interface OutputConfig {
  format: 'text' | 'basic-text' | 'json' | 'stream-json';
  flavor: 'native' | 'ah';
  nonInteractive?: boolean;
}

/**
 * API error response.
 */
export interface ApiError {
  type: string;
  title: string;
  status: number;
  detail: string;
  errors?: Record<string, string[]>;
}
