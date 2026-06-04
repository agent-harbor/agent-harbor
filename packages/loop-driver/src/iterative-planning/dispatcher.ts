/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Iterative-planning execution-mode dispatcher for the Loop Driver.
 *
 * This is the new handler IP-M6 adds. The REST server routes a task with
 * `taskExecutor.mode === "iterative-planning"` to this dispatcher; the
 * dispatcher:
 *
 *   1. Loads the outer-agent prompt from `iterativePlanning.outerAgentPrompt`,
 *      substituting `{{GOAL}}`, `{{OUTPUT_PATH}}`, `{{ITERATION_MODE}}`,
 *      `{{MAX_ITERATIONS}}`, `{{REPO_ROOT}}`, `{{MILESTONES_SPEC_PATH}}`, and
 *      `{{RELATED_SPECS}}` from the bundle + the orchestrator-supplied goal.
 *      If the prompt was pre-substituted server-side (per IP-M4), the
 *      template loader returns it verbatim.
 *
 *   2. Spawns the orchestrator session through the configured task-spawner
 *      hook. (The hook abstracts the REST `POST /tasks` call so the
 *      dispatcher can be unit-tested without a live server.)
 *
 *   3. Handles `POST /tasks/{id}/sub-sessions` requests by routing the
 *      requested role (`discovery`, `structural-review`, `technical-review`)
 *      to the corresponding template in `iterativePlanning.subAgentPrompts`.
 *
 *   4. Emits phase-transition events on the task's event stream as the
 *      orchestrator progresses through Discovery / Draft / Review / Fix /
 *      FinalReview / Report. The orchestrator triggers transitions by
 *      requesting sub-sessions or by emitting a phase marker; the
 *      dispatcher exposes `recordPhase` so the driver and tests can inject
 *      transitions.
 *
 *   5. On a critical-phase (Discovery or Draft) sub-session failure, fails
 *      the task with exit code 3. Failures during a review iteration are
 *      reported as events but do not fail the task (per IP-M6 "Error path"
 *      and IP-M8 "retry policy").
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M6
 * @see specs/Public/Iterative-Planning.md - "Properties surfaced to the backend"
 */

import type {
  IterativePlanningBundle,
  IterativePlanningEvent,
  IterativePlanningPhase,
  IterativePlanningPhaseEvent,
  IterativePlanningResult,
  IterativePlanningSubAgentRole,
  IterativePlanningSubSessionFailureEvent,
  IterativePlanningTaskStatus,
} from './types.js';
import { CRITICAL_PHASES, CRITICAL_PHASE_FAILURE_EXIT_CODE } from './types.js';
import {
  loadOuterAgentPrompt,
  loadSubAgentPrompt,
  placeholdersFromBundle,
  type PlaceholderValues,
} from './templates.js';

// =============================================================================
// External contracts (injected at construction)
// =============================================================================

/**
 * Request the dispatcher passes to {@link IterativePlanningTaskSpawner.spawn}
 * to create the orchestrator session. Carries the substituted prompt plus
 * task-level metadata; the spawner is responsible for calling
 * `POST /tasks` (or the test stand-in) and returning the assigned task id.
 */
export interface SpawnOrchestratorRequest {
  prompt: string;
  goal: string;
  bundle: IterativePlanningBundle;
  /** Optional labels propagated to the task creation request. */
  labels?: Record<string, string>;
}

/**
 * Result of an orchestrator-spawn call. The task id is what the REST server
 * assigns when the orchestrator session is created.
 */
export interface SpawnOrchestratorResult {
  taskId: string;
  /** Optional session id for the orchestrator itself, for cross-referencing
   *  events on the task stream. */
  sessionId?: string;
}

/**
 * Pluggable task-spawning interface. Production wires this to the REST
 * `POST /tasks` call; tests pass a fake that returns a deterministic task id.
 */
export interface IterativePlanningTaskSpawner {
  spawn(request: SpawnOrchestratorRequest): Promise<SpawnOrchestratorResult>;
}

/**
 * Pluggable sub-session-spawning interface. The dispatcher invokes this
 * whenever the orchestrator posts a sub-session request; the implementation
 * sends `POST /tasks/{id}/sub-sessions` with the prepared prompt.
 *
 * Implementations must surface failures (LLM provider unreachable, REST
 * backend rejection) as thrown errors so the dispatcher can route them
 * through its critical-phase failure logic.
 */
export interface IterativePlanningSubSessionSpawner {
  spawn(request: SpawnSubSessionRequest): Promise<SpawnSubSessionResult>;
}

/** Request body for a sub-session spawn. */
export interface SpawnSubSessionRequest {
  taskId: string;
  role: IterativePlanningSubAgentRole;
  /** The substituted template body to send to the sub-agent. */
  prompt: string;
  /** Phase the orchestrator is currently in. Used by the dispatcher to
   *  decide whether a failure is critical. */
  phase: IterativePlanningPhase;
  /** Iteration number for `Review` / `Fix` / `FinalReview` (else 0). */
  iteration: number;
}

/** Result of a sub-session spawn. */
export interface SpawnSubSessionResult {
  sessionId: string;
  /** Sub-session terminal status, observed at completion. The dispatcher
   *  treats anything other than `completed` as a failure. */
  status: 'completed' | 'failed' | 'cancelled';
  /** Optional error message attached to a non-completed status. */
  error?: string;
}

/** Pluggable event sink. Wires to the task's SSE stream in production. */
export interface IterativePlanningEventSink {
  emit(event: IterativePlanningEvent): void;
}

// =============================================================================
// Dispatcher
// =============================================================================

/**
 * Construction options for {@link IterativePlanningDispatcher}.
 */
export interface IterativePlanningDispatcherOptions {
  /** Repository root used to resolve relative template paths in the bundle. */
  repoRoot: string;

  /** Iterative-planning property bundle from the REST request. */
  bundle: IterativePlanningBundle;

  /** Goal text (the user's free-form `/plan` body). */
  goal: string;

  /** Task spawner used to create the orchestrator session. */
  taskSpawner: IterativePlanningTaskSpawner;

  /** Sub-session spawner used for discovery / review sub-agents. */
  subSessionSpawner: IterativePlanningSubSessionSpawner;

  /** Event sink that fans events out to the task's SSE stream. */
  eventSink: IterativePlanningEventSink;

  /**
   * Optional override for the default `MAX_ITERATIONS` placeholder when the
   * bundle does not set one. Defaults to 5 (matching the user-facing
   * default in `specs/Public/Iterative-Planning.md`).
   */
  defaultMaxIterations?: number;
}

/**
 * Main dispatcher class for the iterative-planning execution mode.
 *
 * The class is small by design: it holds the bundle + the injected
 * contracts, exposes one method to spawn the orchestrator, one method to
 * route a sub-session request, and one method to record a phase transition.
 *
 * Frontends consume the resulting event stream by subscribing to the
 * task's SSE feed; the {@link IterativePlanningDispatcher.result} method
 * returns the accumulated events + the terminal status when the
 * orchestrator finishes.
 *
 * @example
 * ```typescript
 * const dispatcher = new IterativePlanningDispatcher({ ... });
 * const { taskId } = await dispatcher.start();
 * // ... orchestrator runs, posting sub-sessions through `routeSubSession`
 * const result = dispatcher.result();
 * ```
 */
export class IterativePlanningDispatcher {
  private readonly options: IterativePlanningDispatcherOptions;
  private readonly events: IterativePlanningEvent[] = [];
  private taskId: string | null = null;
  private currentPhase: IterativePlanningPhase | null = null;
  private status: IterativePlanningTaskStatus | null = null;
  private exitCode = 0;
  private error: string | undefined;

  constructor(options: IterativePlanningDispatcherOptions) {
    this.options = options;
  }

  /**
   * Returns the task id assigned by the orchestrator-spawn call, or `null`
   * if {@link start} has not been called.
   */
  getTaskId(): string | null {
    return this.taskId;
  }

  /**
   * Loads the outer-agent prompt, substitutes placeholders, and asks the
   * task spawner to create the orchestrator session.
   *
   * Emits the initial `Discovery` phase event once the task is created so
   * downstream subscribers see a Phase-A marker even if the orchestrator's
   * own discovery dispatch is the first thing that lands on the stream.
   */
  async start(): Promise<SpawnOrchestratorResult> {
    const placeholders = this.buildPlaceholders();
    const prompt = await loadOuterAgentPrompt(this.options.bundle, {
      repoRoot: this.options.repoRoot,
      values: placeholders,
    });

    const spawnResult = await this.options.taskSpawner.spawn({
      prompt,
      goal: this.options.goal,
      bundle: this.options.bundle,
      labels: {
        'loop-driver': 'true',
        'execution-mode': 'iterative-planning',
      },
    });

    this.taskId = spawnResult.taskId;

    // Surface the initial Discovery phase. Subsequent transitions are
    // driven either by orchestrator-issued sub-session requests
    // (which call `routeSubSession`) or by the orchestrator explicitly
    // calling `recordPhase` (e.g. Draft / Report — phases the
    // orchestrator handles without dispatching a sub-agent).
    this.recordPhase('Discovery', { iteration: 0 });

    return spawnResult;
  }

  /**
   * Routes an orchestrator-issued `POST /tasks/{id}/sub-sessions` request
   * to the corresponding sub-agent template in
   * `iterativePlanning.subAgentPrompts`. Loads the template, substitutes
   * placeholders, and forwards the prepared prompt to the sub-session
   * spawner.
   *
   * Emits a phase event for the appropriate phase (Discovery for the
   * discovery role; Review for either of the reviewer roles, unless the
   * caller overrides `phase` to indicate the FinalReview pass).
   *
   * On a non-`completed` sub-session result this method also emits a
   * `subsession_failure` event; if the originating phase is one of
   * {@link CRITICAL_PHASES} the dispatcher additionally fails the task
   * with exit code {@link CRITICAL_PHASE_FAILURE_EXIT_CODE}.
   */
  async routeSubSession(request: RouteSubSessionRequest): Promise<SpawnSubSessionResult> {
    if (this.taskId === null) {
      throw new Error(
        'IterativePlanningDispatcher.routeSubSession called before start() — ' +
          'orchestrator task id has not yet been assigned',
      );
    }

    const phase = request.phase ?? defaultPhaseForRole(request.role);
    const iteration = request.iteration ?? (phase === 'Discovery' ? 0 : 1);

    // Surface the phase entry before we spawn so observers see the
    // transition even if the spawner is slow or eventually fails.
    this.recordPhase(phase, { iteration });

    const placeholders: PlaceholderValues = {
      ...this.buildPlaceholders(),
      MILESTONE_FILE_PATH: this.options.bundle.outputPath,
      ITERATION_NUMBER: String(iteration),
      ...(request.extraPlaceholders ?? {}),
    };

    const prompt = await loadSubAgentPrompt(this.options.bundle, request.role, {
      repoRoot: this.options.repoRoot,
      values: placeholders,
    });

    let result: SpawnSubSessionResult;
    try {
      result = await this.options.subSessionSpawner.spawn({
        taskId: this.taskId,
        role: request.role,
        prompt,
        phase,
        iteration,
      });
    } catch (err) {
      // Spawner errors get the same critical/non-critical treatment as a
      // non-completed result: a thrown error is just a failure delivered
      // out-of-band.
      const message = err instanceof Error ? err.message : String(err);
      this.recordSubSessionFailure({
        phase,
        role: request.role,
        sessionId: '',
        error: message,
      });
      throw err;
    }

    if (result.status !== 'completed') {
      this.recordSubSessionFailure({
        phase,
        role: request.role,
        sessionId: result.sessionId,
        error: result.error ?? `sub-session ended with status: ${result.status}`,
      });
    }

    return result;
  }

  /**
   * Records a phase transition. Called internally when start() or
   * routeSubSession() drives a transition; orchestrator-issued transitions
   * for phases the driver does not see directly (Draft, Fix, FinalReview,
   * Report) are surfaced by the orchestrator calling this through the
   * driver's event-callback API.
   */
  recordPhase(
    phase: IterativePlanningPhase,
    options: { iteration?: number; sessionId?: string; message?: string } = {},
  ): IterativePlanningPhaseEvent {
    const event: IterativePlanningPhaseEvent = {
      type: 'iterative_planning_phase',
      taskId: this.taskId ?? '',
      phase,
      iteration: options.iteration ?? 0,
      timestamp: new Date(),
    };
    if (options.sessionId !== undefined) {
      event.sessionId = options.sessionId;
    }
    if (options.message !== undefined) {
      event.message = options.message;
    }
    this.currentPhase = phase;
    this.events.push(event);
    this.options.eventSink.emit(event);

    if (phase === 'Report' && this.status === null) {
      // The orchestrator only reaches Report when the loop converged.
      this.status = 'completed';
      this.exitCode = 0;
    }

    return event;
  }

  /**
   * Marks the task as failed. Idempotent: subsequent calls are no-ops once
   * a failure has been recorded.
   */
  fail(error: string, exitCode = CRITICAL_PHASE_FAILURE_EXIT_CODE): void {
    if (this.status === 'failed') return;
    this.status = 'failed';
    this.exitCode = exitCode;
    this.error = error;
  }

  /**
   * Returns the accumulated result. Once the orchestrator reports Phase F
   * (Report), the result's status flips to `completed`; on a critical-phase
   * failure it flips to `failed` with exit code 3.
   */
  result(): IterativePlanningResult {
    return {
      taskId: this.taskId ?? '',
      status: this.status ?? 'completed',
      exitCode: this.exitCode,
      ...(this.error !== undefined ? { error: this.error } : {}),
      events: [...this.events],
    };
  }

  /** Read-only access to the in-progress event log. */
  getEvents(): ReadonlyArray<IterativePlanningEvent> {
    return [...this.events];
  }

  /** Phase last recorded by the dispatcher (orchestrator-driven). */
  getCurrentPhase(): IterativePlanningPhase | null {
    return this.currentPhase;
  }

  // ===========================================================================
  // Internals
  // ===========================================================================

  private buildPlaceholders(): PlaceholderValues {
    const args: Parameters<typeof placeholdersFromBundle>[0] = {
      bundle: this.options.bundle,
      goal: this.options.goal,
      repoRoot: this.options.repoRoot,
    };
    if (this.options.defaultMaxIterations !== undefined) {
      args.defaultMaxIterations = this.options.defaultMaxIterations;
    }
    return placeholdersFromBundle(args);
  }

  private recordSubSessionFailure(args: {
    phase: IterativePlanningPhase;
    role: IterativePlanningSubAgentRole;
    sessionId: string;
    error: string;
  }): void {
    const isCritical = CRITICAL_PHASES.includes(args.phase);
    if (isCritical) {
      this.fail(args.error);
    }
    const event: IterativePlanningSubSessionFailureEvent = {
      type: 'iterative_planning_subsession_failure',
      taskId: this.taskId ?? '',
      phase: args.phase,
      role: args.role,
      sessionId: args.sessionId,
      error: args.error,
      failedTask: isCritical,
      timestamp: new Date(),
    };
    this.events.push(event);
    this.options.eventSink.emit(event);
  }
}

// =============================================================================
// Helper types
// =============================================================================

/**
 * Arguments for {@link IterativePlanningDispatcher.routeSubSession}.
 */
export interface RouteSubSessionRequest {
  /** Role name as it appears in the orchestrator's sub-session POST. */
  role: IterativePlanningSubAgentRole;
  /**
   * Explicit phase override. When omitted, derived from the role:
   *  - `discovery` → `Discovery`
   *  - `structural-review` / `technical-review` → `Review`
   *
   * Pass `FinalReview` when the orchestrator is running the end-of-loop
   * pass at the close of `auto` or `<N>` mode.
   */
  phase?: IterativePlanningPhase;
  /** Iteration number (1-based) for Review / FinalReview phases. */
  iteration?: number;
  /** Extra placeholder values the orchestrator wants substituted. */
  extraPlaceholders?: PlaceholderValues;
}

/** Default phase for a sub-agent role. */
function defaultPhaseForRole(role: IterativePlanningSubAgentRole): IterativePlanningPhase {
  if (role === 'discovery') return 'Discovery';
  return 'Review';
}

// =============================================================================
// Convenience factory
// =============================================================================

/**
 * Creates a new {@link IterativePlanningDispatcher}.
 */
export function createIterativePlanningDispatcher(
  options: IterativePlanningDispatcherOptions,
): IterativePlanningDispatcher {
  return new IterativePlanningDispatcher(options);
}
