/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Formal state machine for the Long-Horizon Loop Driver.
 *
 * Provides explicit state transitions with validation, persistence for crash
 * recovery, and logging for debugging. The state machine ensures the loop
 * driver always follows valid execution paths.
 *
 * State Diagram:
 * ```
 *                              +----------+
 *                              |  init    |
 *                              +----+-----+
 *                                   |
 *                                   v
 *                              +----------+
 *                              | startup  |
 *                              +----+-----+
 *                                   |
 *                    +--------------+-------------+
 *                    |              |             |
 *                    v              v             v
 *               +----------+  +----------+  +----------+
 *               | planning |  | impl     |  | failed   |
 *               +----+-----+  +----+-----+  +----------+
 *                    |             |
 *                    v             |
 *               +----------+       |
 *               | impl     |<------+
 *               +----+-----+
 *                    |
 *                    v
 *               +----------+
 *               | coord    |
 *               +----+-----+
 *                    |
 *                    v
 *               +----------+
 *               | review   |
 *               +----+-----+
 *                    |
 *                    v
 *               +----------+
 *               |  super   |
 *               +----+-----+
 *                    |
 *          +--------+--------+---------+
 *          |        |        |         |
 *          v        v        v         v
 *     +--------+ +------+ +------+ +--------+
 *     | impl   | |review| |paused| |completed|
 *     |(cont)  | |(retry)| |      | |        |
 *     +--------+ +------+ +------+ +--------+
 * ```
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M16 milestone
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import type {
  LoopPhase,
  LoopState,
  PhaseTransition,
  SupervisorDecision,
  Strategy,
} from './types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Serializable version of LoopState for persistence.
 */
export interface SerializableLoopState {
  loopId: string;
  phase: LoopPhase;
  strategy: Strategy | null;
  iteration: number;
  currentMilestone: string | null;
  sessionIds: string[];
  activeSessionId: string | null;
  phaseHistory: Array<{
    from: LoopPhase;
    to: LoopPhase;
    timestamp: string;
    reason: string;
    sessionId: string | null;
  }>;
  error: string | null;
  startedAt: string;
  endedAt: string | null;
}

/**
 * State transition event for logging.
 */
export interface StateTransitionEvent {
  timestamp: string;
  from: LoopPhase;
  to: LoopPhase;
  reason: string;
  iteration: number;
  milestone: string | null;
  sessionId: string | null;
  decision?: SupervisorDecision | undefined;
}

/**
 * State machine configuration.
 */
export interface StateMachineConfig {
  /** Path to state persistence file (for crash recovery) */
  stateFilePath?: string | undefined;
  /** Path to state transition log (JSONL format) */
  transitionLogPath?: string | undefined;
  /** Whether to enable state persistence */
  enablePersistence?: boolean | undefined;
}

/**
 * Valid transitions from each state.
 *
 * Defines the allowed phase transitions. Any transition not in this map
 * will be rejected by the state machine.
 */
const VALID_TRANSITIONS: Record<LoopPhase, LoopPhase[]> = {
  // Initial state can only go to startup
  startup: ['implementation', 'planning', 'failed', 'completed'],

  // Planning (for PLANNING strategy) can go to implementation or fail
  planning: ['implementation', 'failed'],

  // Implementation can go to coordination, failed, or completed (ONE_OFF)
  implementation: ['coordination', 'failed', 'completed', 'paused'],

  // Coordination can go to review, back to implementation (if abandoned), or failed
  coordination: ['review', 'implementation', 'failed', 'paused'],

  // Review can go to supervision or failed
  review: ['supervision', 'failed', 'paused'],

  // Supervision can go back to implementation, review, paused, or terminal states
  supervision: [
    'implementation', // CONTINUE_DEVELOPMENT or MILESTONE_COMPLETE
    'review', // NEW_REVIEW_ROUND
    'paused', // BLOCKED
    'completed', // DEVELOPMENT_COMPLETE
    'failed', // ABANDONED
  ],

  // Paused can resume to any active phase or fail
  paused: ['implementation', 'coordination', 'review', 'supervision', 'failed', 'completed'],

  // Terminal states cannot transition
  completed: [],
  failed: [],
};

// =============================================================================
// State Machine Implementation
// =============================================================================

/**
 * Formal state machine for the loop driver.
 *
 * Manages state transitions with validation, persistence, and logging.
 * Ensures the loop driver always follows valid execution paths and can
 * recover from crashes.
 *
 * @example
 * ```typescript
 * const machine = new LoopStateMachine({
 *   stateFilePath: '/path/to/state.json',
 *   transitionLogPath: '/path/to/transitions.jsonl',
 *   enablePersistence: true,
 * });
 *
 * await machine.initialize(initialState);
 *
 * // Transition to a new state
 * await machine.transition('implementation', 'Starting implementation phase');
 *
 * // Get current state
 * const state = machine.getState();
 * ```
 */
export class LoopStateMachine {
  private state: LoopState | null = null;
  private readonly config: StateMachineConfig;
  private transitionHandlers: Array<(transition: PhaseTransition) => void> = [];
  /**
   * Tail of the durable-state operation queue.
   *
   * State mutations are synchronous, but their atomic file writes are not. A
   * single queue preserves invocation order for the immutable snapshots taken
   * by persistState(), preventing a slower older write from replacing a newer
   * snapshot on disk.
   */
  private persistenceQueue: Promise<void> = Promise.resolve();

  /**
   * Creates a new loop state machine.
   *
   * @param config - State machine configuration
   */
  constructor(config: StateMachineConfig = {}) {
    this.config = {
      enablePersistence: config.enablePersistence ?? false,
      stateFilePath: config.stateFilePath ?? undefined,
      transitionLogPath: config.transitionLogPath ?? undefined,
    };
  }

  /**
   * Initializes the state machine with an initial state.
   *
   * If persistence is enabled and a previous state exists, it will be loaded
   * for crash recovery.
   *
   * @param initialState - Initial loop state
   * @param forceNew - Force creating a new state even if a persisted state exists
   */
  async initialize(initialState: LoopState, forceNew = false): Promise<void> {
    // Try to load persisted state for crash recovery
    if (this.config.enablePersistence && this.config.stateFilePath && !forceNew) {
      try {
        const persisted = await this.loadState();
        if (persisted && !this.isTerminalState(persisted.phase)) {
          console.log(`[StateMachine] Recovering from persisted state: ${persisted.phase}`);
          this.state = persisted;
          return;
        }
      } catch {
        // No persisted state or it's corrupted, continue with fresh state
      }
    }

    this.state = initialState;

    // Persist initial state
    if (this.config.enablePersistence) {
      await this.persistState();
    }
  }

  /**
   * Gets the current state.
   *
   * @returns Current loop state
   * @throws Error if state machine is not initialized
   */
  getState(): LoopState {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }
    return { ...this.state };
  }

  /**
   * Gets the current phase.
   *
   * @returns Current phase
   * @throws Error if state machine is not initialized
   */
  getPhase(): LoopPhase {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }
    return this.state.phase;
  }

  /**
   * Checks if a transition is valid from the current state.
   *
   * @param to - Target phase
   * @returns true if the transition is valid
   */
  canTransition(to: LoopPhase): boolean {
    if (!this.state) {
      return false;
    }
    return VALID_TRANSITIONS[this.state.phase].includes(to);
  }

  /**
   * Transitions to a new phase.
   *
   * Validates the transition, updates state, persists changes, and logs
   * the transition event.
   *
   * @param to - Target phase
   * @param reason - Reason for the transition
   * @param options - Additional transition options
   * @throws Error if the transition is invalid
   */
  async transition(
    to: LoopPhase,
    reason: string,
    options?: {
      decision?: SupervisorDecision | undefined;
      sessionId?: string | undefined;
    },
  ): Promise<PhaseTransition> {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }

    const from = this.state.phase;

    // Validate transition
    if (!this.canTransition(to)) {
      throw new Error(
        `Invalid state transition: ${from} -> ${to}. ` +
          `Valid transitions from ${from}: ${VALID_TRANSITIONS[from].join(', ')}`,
      );
    }

    // Create transition record
    const transition: PhaseTransition = {
      from,
      to,
      timestamp: new Date(),
      reason,
      sessionId: options?.sessionId ?? this.state.activeSessionId,
    };

    // Update state
    this.state.phase = to;
    this.state.phaseHistory.push(transition);

    // Set endedAt for terminal states
    if (this.isTerminalState(to)) {
      this.state.endedAt = new Date();
    }

    // Log transition event
    await this.logTransition({
      timestamp: transition.timestamp.toISOString(),
      from,
      to,
      reason,
      iteration: this.state.iteration,
      milestone: this.state.currentMilestone,
      sessionId: transition.sessionId,
      decision: options?.decision,
    });

    // Persist state
    if (this.config.enablePersistence) {
      await this.persistState();
    }

    // Notify handlers
    for (const handler of this.transitionHandlers) {
      try {
        handler(transition);
      } catch (error) {
        console.error('[StateMachine] Error in transition handler:', error);
      }
    }

    return transition;
  }

  /**
   * Updates state without transitioning phase.
   *
   * Use this for updates that don't change the phase, such as
   * incrementing iteration or updating milestone.
   *
   * @param updates - Partial state updates
   */
  async updateState(
    updates: Partial<Pick<LoopState, 'iteration' | 'currentMilestone' | 'error' | 'strategy'>>,
  ): Promise<void> {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }

    // Apply updates
    if (updates.iteration !== undefined) {
      this.state.iteration = updates.iteration;
    }
    if (updates.currentMilestone !== undefined) {
      this.state.currentMilestone = updates.currentMilestone;
    }
    if (updates.error !== undefined) {
      this.state.error = updates.error;
    }
    if (updates.strategy !== undefined) {
      this.state.strategy = updates.strategy;
    }

    // Persist state
    if (this.config.enablePersistence) {
      await this.persistState();
    }
  }

  /**
   * Adds a session ID to the state.
   *
   * @param sessionId - Session ID to add
   */
  async addSessionId(sessionId: string): Promise<void> {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }

    if (this.state.sessionIds.includes(sessionId)) {
      return;
    }

    this.state.sessionIds.push(sessionId);

    if (this.config.enablePersistence) {
      await this.persistState();
    }
  }

  /**
   * Sets the active session ID.
   *
   * @param sessionId - Active session ID (or null to clear)
   */
  async setActiveSessionId(sessionId: string | null): Promise<void> {
    if (!this.state) {
      throw new Error('State machine not initialized');
    }

    this.state.activeSessionId = sessionId;

    if (this.config.enablePersistence) {
      await this.persistState();
    }
  }

  /**
   * Registers a transition handler.
   *
   * @param handler - Handler function called on each transition
   * @returns Function to unregister the handler
   */
  onTransition(handler: (transition: PhaseTransition) => void): () => void {
    this.transitionHandlers.push(handler);
    return () => {
      const index = this.transitionHandlers.indexOf(handler);
      if (index >= 0) {
        this.transitionHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Checks if a phase is a terminal state.
   *
   * @param phase - Phase to check
   * @returns true if the phase is terminal (completed or failed)
   */
  isTerminalState(phase: LoopPhase): boolean {
    return phase === 'completed' || phase === 'failed';
  }

  /**
   * Checks if the current state is a terminal state.
   *
   * @returns true if in a terminal state
   */
  isTerminal(): boolean {
    return this.state !== null && this.isTerminalState(this.state.phase);
  }

  /**
   * Gets valid transitions from the current state.
   *
   * @returns Array of valid target phases
   */
  getValidTransitions(): LoopPhase[] {
    if (!this.state) {
      return [];
    }
    return [...VALID_TRANSITIONS[this.state.phase]];
  }

  // ===========================================================================
  // Persistence Methods
  // ===========================================================================

  /**
   * Persists the current state to disk.
   */
  private persistState(): Promise<void> {
    if (!this.config.stateFilePath || !this.state) {
      return Promise.resolve();
    }

    const serializable = this.serializeState(this.state);
    const content = JSON.stringify(serializable, null, 2);
    const stateFilePath = this.config.stateFilePath;

    return this.enqueuePersistence(() => this.writeStateAtomically(stateFilePath, content));
  }

  /**
   * Enqueues one durable-state operation without poisoning later operations if
   * this caller's write fails. The original promise is returned so the caller
   * still observes its own persistence error.
   */
  private enqueuePersistence(operation: () => Promise<void>): Promise<void> {
    const queued = this.persistenceQueue.then(operation);
    this.persistenceQueue = queued.catch(() => undefined);
    return queued;
  }

  /** Writes one already-snapshotted state value to disk atomically. */
  private async writeStateAtomically(stateFilePath: string, content: string): Promise<void> {
    // Ensure directory exists
    const dir = path.dirname(stateFilePath);
    await fs.mkdir(dir, { recursive: true });

    // Write atomically by writing to a unique temp file first, then rename.
    // Unique temp paths also make cleanup safe after an individual failure.
    const unique = `${process.pid}.${Date.now()}.${Math.floor(Math.random() * 1e9)}`;
    const tempPath = `${stateFilePath}.${unique}.tmp`;
    await fs.writeFile(tempPath, content, 'utf-8');
    try {
      await fs.rename(tempPath, stateFilePath);
    } catch (err) {
      // Best-effort cleanup if the rename failed for any reason.
      await fs.rm(tempPath, { force: true }).catch(() => undefined);
      throw err;
    }
  }

  /**
   * Loads state from disk for crash recovery.
   *
   * @returns Loaded state or null if not found
   */
  private async loadState(): Promise<LoopState | null> {
    if (!this.config.stateFilePath) {
      return null;
    }

    try {
      const content = await fs.readFile(this.config.stateFilePath, 'utf-8');
      const serializable = JSON.parse(content) as SerializableLoopState;
      return this.deserializeState(serializable);
    } catch {
      return null;
    }
  }

  /**
   * Serializes state for persistence.
   *
   * @param state - State to serialize
   * @returns Serializable state
   */
  private serializeState(state: LoopState): SerializableLoopState {
    return {
      ...state,
      startedAt: state.startedAt.toISOString(),
      endedAt: state.endedAt?.toISOString() ?? null,
      phaseHistory: state.phaseHistory.map(t => ({
        ...t,
        timestamp: t.timestamp.toISOString(),
      })),
    };
  }

  /**
   * Deserializes state from persistence.
   *
   * @param serializable - Serializable state
   * @returns Loop state
   */
  private deserializeState(serializable: SerializableLoopState): LoopState {
    return {
      ...serializable,
      startedAt: new Date(serializable.startedAt),
      endedAt: serializable.endedAt ? new Date(serializable.endedAt) : null,
      phaseHistory: serializable.phaseHistory.map(t => ({
        ...t,
        timestamp: new Date(t.timestamp),
      })),
    };
  }

  /**
   * Logs a state transition event to the transition log.
   *
   * @param event - Transition event to log
   */
  private async logTransition(event: StateTransitionEvent): Promise<void> {
    if (!this.config.transitionLogPath) {
      return;
    }

    try {
      // Ensure directory exists
      const dir = path.dirname(this.config.transitionLogPath);
      await fs.mkdir(dir, { recursive: true });

      // Append to JSONL file
      const line = JSON.stringify(event) + '\n';
      await fs.appendFile(this.config.transitionLogPath, line, 'utf-8');
    } catch (error) {
      console.error('[StateMachine] Error logging transition:', error);
    }
  }

  /**
   * Clears persisted state (for cleanup after successful completion).
   */
  async clearPersistedState(): Promise<void> {
    if (!this.config.stateFilePath) {
      return;
    }

    const stateFilePath = this.config.stateFilePath;
    await this.enqueuePersistence(async () => {
      try {
        await fs.unlink(stateFilePath);
      } catch {
        // Ignore if file doesn't exist
      }
    });
  }
}

// =============================================================================
// Factory Functions
// =============================================================================

/**
 * Creates a new loop state machine.
 *
 * @param config - State machine configuration
 * @returns Configured state machine
 */
export function createStateMachine(config?: StateMachineConfig): LoopStateMachine {
  return new LoopStateMachine(config);
}

/**
 * Creates a state machine configured for a specific dump directory.
 *
 * @param dumpDir - Dump directory path
 * @returns Configured state machine with persistence enabled
 */
export function createStateMachineForDump(dumpDir: string): LoopStateMachine {
  return new LoopStateMachine({
    stateFilePath: path.join(dumpDir, 'loop-state.json'),
    transitionLogPath: path.join(dumpDir, 'loop-state-log.jsonl'),
    enablePersistence: true,
  });
}

/**
 * Reads the transition log from a dump directory.
 *
 * @param logPath - Path to the transition log file
 * @returns Array of transition events
 */
export async function readTransitionLog(logPath: string): Promise<StateTransitionEvent[]> {
  try {
    const content = await fs.readFile(logPath, 'utf-8');
    const lines = content.trim().split('\n').filter(Boolean);
    return lines.map(line => JSON.parse(line) as StateTransitionEvent);
  } catch {
    return [];
  }
}

/**
 * Gets a human-readable description of a phase.
 *
 * @param phase - Loop phase
 * @returns Human-readable description
 */
export function getPhaseDescription(phase: LoopPhase): string {
  const descriptions: Record<LoopPhase, string> = {
    startup: 'Analyzing task and selecting execution strategy',
    planning: 'Creating status file with milestones',
    implementation: 'Working on current milestone deliverables',
    coordination: 'Reviewing implementation and selecting reviewers',
    review: 'Running review agents',
    supervision: 'Evaluating progress and deciding next action',
    paused: 'Waiting for human feedback or intervention',
    completed: 'Task completed successfully',
    failed: 'Task failed or was cancelled',
  };
  return descriptions[phase];
}

/**
 * Gets a human-readable description of a supervisor decision.
 *
 * @param decision - Supervisor decision
 * @returns Human-readable description
 */
export function getDecisionDescription(decision: SupervisorDecision): string {
  const descriptions: Record<SupervisorDecision, string> = {
    CONTINUE_DEVELOPMENT: 'Continue implementation on current milestone',
    NEW_REVIEW_ROUND: 'Request additional review round',
    MILESTONE_COMPLETE: 'Current milestone complete, advancing to next',
    DEVELOPMENT_COMPLETE: 'All milestones complete, task finished',
    BLOCKED: 'Cannot proceed without human intervention',
    ABANDONED: 'Task cannot be completed',
  };
  return descriptions[decision];
}
