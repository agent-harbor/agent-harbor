/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main Loop Driver class for long-horizon task execution.
 *
 * Orchestrates the 5-step execution loop:
 * 0. Launch Start-Up Agent - analyzes task and selects execution strategy
 * 1. Launch Implementation Agent - works on current milestone
 * 2. Launch Coordinator Review Agent - decides which reviewers to invoke
 * 3. Launch Review Agents - in parallel (with branching) or sequential
 * 4. Launch Supervisor Agent - merges fixes and decides next action
 *
 * M16 completes the loop driver with:
 * - Full lifecycle management (init, start, pause, resume, stop)
 * - Proper error handling and recovery
 * - State persistence for crash recovery
 * - Feedback integration
 * - Clean shutdown handling
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import * as crypto from 'node:crypto';
import { ApiClient, type SessionEvent } from '@agent-harbor/rest-client';
import { SSEClient } from '@agent-harbor/sse-client';
import { DumpRecorder, createDumpPath } from './dump/recorder.js';
import { generateSummary } from './dump/summary.js';
import { recordStatusFileSnapshotFromPath } from './status-file-snapshot.js';
import { getStrategy, isStrategyImplemented } from './strategies/index.js';
import { suggestStrategy } from './prompts/startup-prompt.js';
import {
  LoopStateMachine,
  createStateMachineForDump,
  getPhaseDescription,
} from './state-machine.js';
import { FeedbackManager, type FeedbackRecord } from './feedback/index.js';
import {
  type LoopConfig,
  type LoopState,
  type LoopResult,
  type LoopPhase,
  type PhaseTransition,
  type LoopEvent,
  type StartupDecision,
  type StrategyExecutionContext,
  type Strategy,
  type SupervisorDecision,
  type SpawnSubSessionRequest,
  type SpawnSubSessionResponse,
  LoopConfigSchema,
} from './types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Event handler for loop events.
 */
export type LoopEventHandler = (event: LoopEvent) => void;

/**
 * Driver lifecycle status.
 */
export type DriverStatus = 'idle' | 'initializing' | 'running' | 'paused' | 'stopping' | 'stopped';

/**
 * Extended loop state with status file path for persistence.
 */
export interface PersistedLoopState {
  state: LoopState;
  configPath: string | null;
  statusFilePath: string | null;
  dumpDir: string | null;
}

type LoopStateUpdate = Partial<
  Pick<LoopState, 'iteration' | 'currentMilestone' | 'error' | 'strategy'>
>;

/**
 * Resolves the Start-Up Agent decision currently used by the loop driver.
 *
 * This is a deterministic stand-in for the full manager/start-up agent path:
 * explicit `forceStrategy` still wins, while `auto`/unset strategy uses the
 * prompt heuristic so loop-like requests can activate the curated-backlog loop.
 */
export function resolveStartupDecision(
  config: Pick<LoopConfig, 'forceStrategy' | 'prompt' | 'maxIterations'>,
): StartupDecision {
  const forced = config.forceStrategy !== undefined;
  const suggestion = forced ? null : suggestStrategy(config.prompt);
  const strategy = config.forceStrategy ?? suggestion?.strategy ?? 'PLANNING';

  return {
    strategy,
    reasoning: forced
      ? `Strategy forced by caller: ${strategy}`
      : suggestion
        ? `Auto-selected ${strategy}: ${suggestion.reason}`
        : 'Auto-selected PLANNING: no stronger strategy signal was detected',
    ...(strategy === 'CUSTOM'
      ? {
          customLoopConfig: {
            loopType: 'curated_backlog' as const,
            maxIterations: config.maxIterations,
            description: forced
              ? 'Curated-backlog loop forced via --strategy CUSTOM'
              : 'Curated-backlog loop selected from loop-like task prompt',
          },
        }
      : {}),
  };
}

// =============================================================================
// Loop Driver Implementation
// =============================================================================

/**
 * Main Loop Driver class.
 *
 * Manages the execution of long-horizon tasks through the 5-step loop.
 * Provides methods to start, pause, resume, and cancel execution.
 *
 * @example
 * ```typescript
 * const config: LoopConfig = {
 *   apiBaseUrl: 'http://localhost:8080/api/v1',
 *   workspace: '/path/to/workspace',
 *   prompt: 'Implement feature X',
 *   dumpDir: '/path/to/dump',
 * };
 *
 * const driver = new LoopDriver(config);
 *
 * driver.onEvent((event) => {
 *   console.log('Event:', event);
 * });
 *
 * const result = await driver.run();
 * console.log('Result:', result);
 * ```
 */
export class LoopDriver {
  private readonly config: LoopConfig;
  private readonly apiClient: ApiClient;
  private state: LoopState;
  private recorder: DumpRecorder | null = null;
  private eventHandlers: LoopEventHandler[] = [];
  private activeSSEClient: SSEClient | null = null;
  private stateMachine: LoopStateMachine | null = null;
  private feedbackManager: FeedbackManager | null = null;
  private driverStatus: DriverStatus = 'idle';
  private isCancelled = false;
  private isPaused = false;
  private cancellationController = new AbortController();
  private pauseResolve: (() => void) | null = null;
  private shutdownPromise: Promise<void> | null = null;
  private lastDecision: SupervisorDecision | null = null;

  /**
   * Creates a new Loop Driver instance.
   *
   * @param config - Loop configuration
   * @throws Error if configuration is invalid
   */
  constructor(config: LoopConfig) {
    // Validate configuration
    const validated = LoopConfigSchema.parse(config);
    this.config = validated;

    // Initialize API client
    this.apiClient = new ApiClient(this.config.apiBaseUrl);

    // Initialize state
    this.state = this.createInitialState();
  }

  /**
   * Runs the loop driver.
   *
   * Executes the task according to the selected strategy and returns
   * the final result.
   *
   * @returns Loop execution result
   */
  async run(): Promise<LoopResult> {
    if (this.driverStatus === 'running') {
      throw new Error('Loop driver is already running');
    }

    // Initialize if not already done
    if (this.driverStatus === 'idle' && !this.recorder && this.config.dumpDir) {
      await this.init();
    }

    this.driverStatus = 'running';
    this.isCancelled = false;
    this.isPaused = false;
    this.cancellationController = new AbortController();

    // Create shutdown promise for stop() to wait on
    this.shutdownPromise = (async () => {
      try {
        // Execute the loop
        await this.executeLoop();

        // Generate summary
        if (this.recorder) {
          await this.recorder.finalize(this.state);
          await generateSummary(this.recorder.getDumpDir());
        }
      } finally {
        this.cleanup();
        this.driverStatus = 'stopped';
      }
    })();

    try {
      await this.shutdownPromise;
      return this.createResult();
    } finally {
      this.shutdownPromise = null;
    }
  }

  /**
   * Cancels the running loop.
   *
   * Stops all active sessions and terminates the loop.
   */
  async cancel(): Promise<void> {
    this.isCancelled = true;
    this.cancellationController.abort(new Error('Loop cancelled'));

    // Stop active session if any
    if (this.state.activeSessionId) {
      try {
        await this.apiClient.cancelSession(this.state.activeSessionId);
      } catch (error) {
        console.error('Error cancelling active session:', error);
      }
    }

    // Close SSE client
    if (this.activeSSEClient) {
      this.activeSSEClient.close();
      this.activeSSEClient = null;
    }
  }

  /**
   * Registers an event handler.
   *
   * @param handler - Event handler function
   * @returns Function to unregister the handler
   */
  onEvent(handler: LoopEventHandler): () => void {
    this.eventHandlers.push(handler);
    return () => {
      const index = this.eventHandlers.indexOf(handler);
      if (index >= 0) {
        this.eventHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Gets the current loop state.
   */
  getState(): LoopState {
    return { ...this.state };
  }

  /**
   * Gets the dump directory path (if dump recording is enabled).
   */
  getDumpDir(): string | null {
    return this.recorder?.getDumpDir() ?? null;
  }

  /**
   * Gets the current driver status.
   */
  getStatus(): DriverStatus {
    return this.driverStatus;
  }

  /**
   * Checks if the driver is currently running.
   */
  isRunning(): boolean {
    return this.driverStatus === 'running' || this.driverStatus === 'paused';
  }

  /**
   * Gets the last supervisor decision (if any).
   */
  getLastDecision(): SupervisorDecision | null {
    return this.lastDecision;
  }

  /**
   * Gets the feedback manager (if initialized).
   */
  getFeedbackManager(): FeedbackManager | null {
    return this.feedbackManager;
  }

  // ===========================================================================
  // Lifecycle Methods
  // ===========================================================================

  /**
   * Initializes the driver without starting execution.
   *
   * This sets up the dump recorder, state machine, and feedback manager.
   * Call run() after init() to start execution.
   *
   * @returns The loop ID
   */
  async init(): Promise<string> {
    if (this.driverStatus !== 'idle') {
      throw new Error(`Cannot initialize: driver is ${this.driverStatus}`);
    }

    this.driverStatus = 'initializing';

    try {
      // Initialize dump recorder if dump directory specified
      if (this.config.dumpDir) {
        const dumpDir = createDumpPath(this.config.dumpDir, this.extractTaskName());
        this.recorder = new DumpRecorder(dumpDir);
        await this.recorder.initialize();
        await this.recorder.recordTaskConfig(this.config);

        // Create state machine with persistence
        this.stateMachine = createStateMachineForDump(dumpDir);
        await this.stateMachine.initialize(this.state, false);

        // Register state machine transition handler
        this.stateMachine.onTransition(transition => {
          this.emit({
            type: 'phase_change',
            loopId: this.state.loopId,
            from: transition.from,
            to: transition.to,
            reason: transition.reason,
            timestamp: transition.timestamp,
          });
        });

        // Record initial status file snapshot if exists
        if (this.config.statusFilePath) {
          try {
            await recordStatusFileSnapshotFromPath(
              this.recorder,
              this.config.statusFilePath,
              'initial',
            );
          } catch {
            // Status file may not exist yet
          }
        }
      }

      // Initialize feedback manager
      this.feedbackManager = new FeedbackManager(this.apiClient, {
        taskId: this.config.taskId ?? this.state.loopId,
        pollIntervalMs: 5000,
        defaultTimeoutMs: 3600000, // 1 hour
        enableAutoPolling: false,
      });

      this.driverStatus = 'idle';
      return this.state.loopId;
    } catch (error) {
      this.driverStatus = 'idle';
      throw error;
    }
  }

  /**
   * Pauses the running loop.
   *
   * The loop will pause at the next safe point (typically between phases).
   * Use resume() to continue execution.
   *
   * @returns Promise that resolves when the loop is paused
   */
  async pause(): Promise<void> {
    if (this.driverStatus !== 'running') {
      throw new Error(`Cannot pause: driver is ${this.driverStatus}`);
    }

    this.isPaused = true;
    this.log('Pause requested, will pause at next safe point...');

    // Wait for pause confirmation
    await new Promise<void>(resolve => {
      this.pauseResolve = resolve;
    });

    this.driverStatus = 'paused';
    this.log('Loop paused');

    this.emit({
      type: 'progress',
      loopId: this.state.loopId,
      message: 'Loop paused',
      timestamp: new Date(),
    });
  }

  /**
   * Resumes a paused loop.
   *
   * @param targetPhase - Optional phase to resume to (defaults to current phase)
   */
  async resume(targetPhase?: LoopPhase): Promise<void> {
    if (this.driverStatus !== 'paused') {
      throw new Error(`Cannot resume: driver is ${this.driverStatus}`);
    }

    this.isPaused = false;
    this.driverStatus = 'running';

    // If a target phase is specified and different from current, transition
    if (targetPhase && this.stateMachine && targetPhase !== this.state.phase) {
      if (this.stateMachine.canTransition(targetPhase)) {
        const stateMachine = this.stateMachine;
        await this.runStateMachineMutation(stateMachine, () =>
          stateMachine.transition(targetPhase, 'Resumed with target phase'),
        );
      }
    }

    // Signal to the paused execution that it can continue
    if (this.pauseResolve) {
      this.pauseResolve();
      this.pauseResolve = null;
    }

    this.log('Loop resumed');

    this.emit({
      type: 'progress',
      loopId: this.state.loopId,
      message: `Loop resumed${targetPhase ? ` to phase ${targetPhase}` : ''}`,
      timestamp: new Date(),
    });
  }

  /**
   * Stops the loop gracefully.
   *
   * Completes the current operation and then stops. Use cancel() for
   * immediate termination.
   *
   * @param reason - Reason for stopping
   */
  async stop(reason = 'Stop requested'): Promise<void> {
    if (this.driverStatus === 'idle' || this.driverStatus === 'stopped') {
      return; // Already stopped
    }

    this.driverStatus = 'stopping';
    this.log(`Stop requested: ${reason}`);

    // If paused, resume first so we can complete the stop
    if (this.isPaused && this.pauseResolve) {
      this.isCancelled = true;
      this.pauseResolve();
      this.pauseResolve = null;
    }

    // Mark as cancelled to stop at next check point
    this.isCancelled = true;

    // Wait for shutdown to complete
    if (this.shutdownPromise) {
      await this.shutdownPromise;
    }

    this.driverStatus = 'stopped';
  }

  /**
   * Gets a status summary of the current loop.
   *
   * @returns Human-readable status summary
   */
  getStatusSummary(): string {
    const lines: string[] = [];

    lines.push(`Loop ID: ${this.state.loopId}`);
    lines.push(`Status: ${this.driverStatus}`);
    lines.push(`Phase: ${this.state.phase} - ${getPhaseDescription(this.state.phase)}`);
    lines.push(`Iteration: ${this.state.iteration + 1}`);

    if (this.state.strategy) {
      lines.push(`Strategy: ${this.state.strategy}`);
    }

    if (this.state.currentMilestone) {
      lines.push(`Current Milestone: ${this.state.currentMilestone}`);
    }

    if (this.state.error) {
      lines.push(`Error: ${this.state.error}`);
    }

    const elapsed = Date.now() - this.state.startedAt.getTime();
    lines.push(`Elapsed: ${Math.round(elapsed / 1000)}s`);
    lines.push(`Sessions: ${this.state.sessionIds.length}`);

    if (this.feedbackManager?.hasPendingRequests()) {
      const pending = this.feedbackManager.getPendingRequests();
      lines.push(`Pending Feedback: ${pending.length} requests`);
    }

    return lines.join('\n');
  }

  /**
   * Persists the current state for crash recovery.
   *
   * @param configPath - Path to save config to
   */
  async persistState(configPath?: string): Promise<void> {
    if (!this.recorder) {
      throw new Error('Cannot persist state without dump directory');
    }

    const dumpDir = this.recorder.getDumpDir();

    // Save config if path provided
    if (configPath) {
      await fs.writeFile(configPath, JSON.stringify(this.config, null, 2), 'utf-8');
    }

    // State is already persisted by state machine
    // Save additional metadata for recovery
    const metadata: PersistedLoopState = {
      state: this.state,
      configPath: configPath ?? null,
      statusFilePath: this.config.statusFilePath ?? null,
      dumpDir,
    };

    await fs.writeFile(
      path.join(dumpDir, 'recovery-metadata.json'),
      JSON.stringify(metadata, null, 2),
      'utf-8',
    );
  }

  /**
   * Attempts to recover a loop from persisted state.
   *
   * @param dumpDir - Dump directory containing persisted state
   * @returns Recovered loop driver or null if recovery fails
   */
  static async recover(dumpDir: string): Promise<LoopDriver | null> {
    try {
      // Load recovery metadata (validates the dump directory is valid)
      const metadataPath = path.join(dumpDir, 'recovery-metadata.json');
      const _metadata = JSON.parse(await fs.readFile(metadataPath, 'utf-8')) as PersistedLoopState;

      // Load config
      const configPath = path.join(dumpDir, 'task-config.json');
      const config = JSON.parse(await fs.readFile(configPath, 'utf-8')) as LoopConfig;

      // Create driver with recovered config
      const driver = new LoopDriver(config);

      // Restore state from state machine
      driver.stateMachine = createStateMachineForDump(dumpDir);
      await driver.stateMachine.initialize(driver.state, false);

      // If state machine recovered, use its state
      const recoveredState = driver.stateMachine.getState();
      if (!driver.stateMachine.isTerminal()) {
        driver.state = recoveredState;
        driver.recorder = new DumpRecorder(dumpDir);
        await driver.recorder.initialize();

        console.log(`[LoopDriver] Recovered from ${recoveredState.phase} phase`);
        return driver;
      }

      return null;
    } catch {
      return null;
    }
  }

  // ===========================================================================
  // Private Methods - Loop Execution
  // ===========================================================================

  /**
   * Executes the main loop.
   *
   * Phase 0 (M14): Start-Up Agent analyzes task and selects strategy.
   * Phases 1-4 (M15-M16): Strategy-specific execution flows.
   */
  private async executeLoop(): Promise<void> {
    this.log('Starting loop execution');

    const startupDecision = resolveStartupDecision(this.config);
    const { strategy } = startupDecision;

    await this.recorder?.recordStartupDecision(startupDecision);

    const context = this.createStrategyContext(startupDecision);
    await context.setStrategy(strategy);

    this.emit({
      type: 'progress',
      loopId: this.state.loopId,
      message: `Selected strategy: ${strategy}`,
      timestamp: new Date(),
    });

    if (this.isCancelled) {
      await this.transitionTo('failed', 'Loop cancelled');
      return;
    }

    await this.executeStrategy(startupDecision, context);
  }

  /**
   * Executes the selected strategy.
   *
   * Creates a strategy execution context and delegates to the appropriate
   * strategy implementation.
   *
   * @param decision - StartupDecision with selected strategy
   */
  private async executeStrategy(
    decision: StartupDecision,
    context = this.createStrategyContext(decision),
  ): Promise<void> {
    const { strategy } = decision;

    // Check if the strategy is implemented
    if (!isStrategyImplemented(strategy)) {
      this.log(`Strategy ${strategy} is not yet implemented, falling back to stub`);
      await this.executeStrategyStub(decision);
      return;
    }

    // Get the strategy implementation. Pass apiBaseUrl so SMART strategy can
    // wire the Manager heartbeat runner to the campaign REST server.
    const strategyImpl = getStrategy(strategy, this.config.apiBaseUrl);

    try {
      // Outer restart loop — for the Curated Backlog Loop (CUSTOM strategy),
      // a single strategy.execute() call drains up to `maxIterations` items
      // from the backlog before returning. If the backlog still has open
      // items at that point, the strategy returns success=true with
      // decision=CONTINUE_DEVELOPMENT to signal it wants to be re-invoked
      // against the same backlog file. This outer wrapper honors that signal
      // up to a configurable cap, providing the anti-halting guarantee that
      // is the whole point of Agent Harbor: the user starts the task once
      // and the system keeps it running across as many fresh strategy
      // invocations as needed.
      //
      // For other strategies, execute() runs once and we exit.
      const isCuratedBacklog =
        strategy === 'CUSTOM' && decision.customLoopConfig?.loopType !== undefined;
      const outerMaxRestarts = isCuratedBacklog ? (this.config.outerMaxRestarts ?? 8) : 1;
      let restarts = 0;
      let lastResult: Awaited<ReturnType<typeof strategyImpl.execute>> | null = null;

      while (restarts < outerMaxRestarts) {
        lastResult = await strategyImpl.execute(context);

        // Exit conditions:
        // - Strategy says we're done (success or terminal failure)
        // - Strategy was cancelled
        // - Restart cap will be hit on next iteration
        const wantsRestart =
          isCuratedBacklog && lastResult.success && lastResult.decision === 'CONTINUE_DEVELOPMENT';
        if (!wantsRestart) break;

        restarts++;
        if (this.isCancelled) break;
        this.log(
          `Curated-backlog outer restart ${restarts}/${outerMaxRestarts - 1}: ` +
            `${lastResult.summary}`,
        );

        // Reset to running phase before re-entering the strategy. The strategy
        // itself transitioned to 'paused' on its way out — we transition back
        // here to make the restart visible in the phase history.
        await this.transitionTo(
          'implementation',
          `Curated-backlog outer restart ${restarts}/${outerMaxRestarts - 1}`,
        );
      }

      if (lastResult && lastResult.success && lastResult.decision === 'CONTINUE_DEVELOPMENT') {
        // We hit the outer-restart cap with work still on the backlog.
        // Surface as BLOCKED so the user knows manual attention is needed.
        this.log(
          `Curated-backlog reached outer-restart cap (${outerMaxRestarts}) ` +
            `without draining backlog; surfacing as BLOCKED.`,
        );
        await context.setError(
          'Curated-backlog: reached outer-restart cap without draining all open items',
        );
        await this.transitionTo('paused', 'Outer-restart cap reached; backlog still has items');
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      await context.setError(message);
      this.log(`Strategy execution error: ${message}`);
      await this.transitionTo('failed', `Strategy error: ${message}`);
    } finally {
      // Strategy implementations set this as soon as a child exists so cancel
      // can find it. No strategy result or thrown path may leave that transient
      // pointer looking live after execution has ended.
      await context.setActiveSessionId(null);
    }
  }

  /**
   * Creates a strategy execution context.
   *
   * The context provides strategies with everything they need to execute,
   * including state management helpers that ensure consistency.
   *
   * @param decision - StartupDecision with strategy hints
   * @returns Strategy execution context
   */
  private createStrategyContext(decision: StartupDecision): StrategyExecutionContext {
    // Bind methods that need 'this' access
    const boundTransitionTo = this.transitionTo.bind(this);
    const boundEmit = this.emit.bind(this);
    const boundLog = this.log.bind(this);
    const boundIsCancelled = () => this.isCancelled;
    const boundPauseCheckpoint = this.pauseCheckpoint.bind(this);
    const boundCheckAndDeliverFeedback = this.checkAndDeliverFeedback.bind(this);

    const recorder = this.recorder;
    const stateMachine = this.stateMachine;
    const feedbackManager = this.feedbackManager;
    const getCurrentState = (): Readonly<LoopState> => this.state;

    return {
      config: this.config,
      decision,
      get state(): Readonly<LoopState> {
        // transitionTo() replaces the driver's state object with the state
        // machine's latest snapshot. Resolve it on every access so a strategy
        // never retains the object that preceded a phase transition.
        return getCurrentState();
      },

      // API client adapter
      apiClient: {
        createTask: request => this.apiClient.createTask(request),
        spawnSubSession: (taskId, request) => this.spawnSubSession(taskId, request),
        getSession: id => this.apiClient.getSession(id),
        cancelSession: id => this.apiClient.cancelSession(id),
        sendMessage: (id, message) => this.apiClient.sendMessage(id, message),
        getSessionEventsUrl: id => this.apiClient.getSessionEventsUrl(id),
      },

      // Recorder adapter
      recorder: recorder
        ? {
            recordApiRequest: r => recorder.recordApiRequest(r),
            recordApiResponse: r => recorder.recordApiResponse(r),
            recordSseEvent: e => recorder.recordSseEvent(e as SessionEvent),
            startSession: (id, role, iter) => recorder.startSession(id, role, iter),
            recordSessionPrompt: (dir, prompt) => recorder.recordSessionPrompt(dir, prompt),
            recordSessionTranscriptEvent: (dir, e) =>
              recorder.recordSessionTranscriptEvent(dir, e as SessionEvent),
            endSession: (dir, result) => recorder.endSession(dir, result),
            recordStatusFileSnapshot: (content, label) =>
              recorder.recordStatusFileSnapshot(content, label),
            recordFeedbackRequest: (id, request) => recorder.recordFeedbackRequest(id, request),
            recordFeedbackResponse: (id, response) => recorder.recordFeedbackResponse(id, response),
          }
        : null,

      // Feedback manager (if available)
      feedbackManager: feedbackManager
        ? {
            createRequest: async request => {
              const result = await feedbackManager.createRequest({
                type: request.type,
                question: request.question,
                context: request.context,
                priority: request.priority ?? 'normal',
                options: request.options,
                timeoutMs: request.timeoutMs,
              });
              return { id: result.id };
            },
            hasPendingRequests: () => feedbackManager.hasPendingRequests(),
            getPendingRequests: () =>
              feedbackManager.getPendingRequests().map(r => ({
                id: r.id,
                question: r.question,
              })),
            waitForResponse: async (requestId, timeoutMs) => {
              const response = await feedbackManager.waitForResponse(requestId, timeoutMs);
              return response ? { value: response.value, notes: response.notes } : null;
            },
          }
        : undefined,

      // State management helpers
      transitionTo: boundTransitionTo,

      emit: boundEmit,

      log: boundLog,

      incrementIteration: async () => {
        const iteration = (stateMachine?.getState().iteration ?? this.state.iteration) + 1;
        await this.updateLoopState({ iteration });
      },

      setCurrentMilestone: async (milestoneId: string | null) => {
        await this.updateLoopState({ currentMilestone: milestoneId });
      },

      addSessionId: async (sessionId: string) => {
        const sessionIds = stateMachine?.getState().sessionIds ?? this.state.sessionIds;
        if (sessionIds.includes(sessionId)) {
          return;
        }

        if (stateMachine) {
          await this.runStateMachineMutation(stateMachine, () =>
            stateMachine.addSessionId(sessionId),
          );
        } else {
          this.state.sessionIds.push(sessionId);
        }
      },

      setActiveSessionId: async (sessionId: string | null) => {
        if (stateMachine) {
          await this.runStateMachineMutation(stateMachine, () =>
            stateMachine.setActiveSessionId(sessionId),
          );
        } else {
          this.state.activeSessionId = sessionId;
        }
        // Also update feedback manager
        if (feedbackManager) {
          feedbackManager.setCurrentSession(sessionId);
        }
      },

      setError: async (error: string | null) => {
        await this.updateLoopState({ error });
      },

      setStrategy: async (strategy: Strategy) => {
        await this.updateLoopState({ strategy });
      },

      isCancelled: boundIsCancelled,

      abortSignal: this.cancellationController.signal,

      // Pause checkpoint for cooperative pausing
      pauseCheckpoint: boundPauseCheckpoint,

      // Feedback helpers
      checkAndDeliverFeedback: boundCheckAndDeliverFeedback,
    };
  }

  /**
   * Executes a stub for unimplemented strategies.
   *
   * @param decision - StartupDecision with strategy
   */
  private async executeStrategyStub(decision: StartupDecision): Promise<void> {
    switch (decision.strategy) {
      case 'RESEARCH':
        await this.executeResearchStrategy(decision);
        break;
      case 'CUSTOM':
        await this.executeCustomStrategy(decision);
        break;
      case 'SPEC_WRITING':
        await this.executeSpecWritingStrategy(decision);
        break;
      default:
        this.log(`Strategy ${decision.strategy} not recognized`);
        await this.transitionTo('failed', `Unknown strategy: ${decision.strategy}`);
    }
  }

  /**
   * Executes the RESEARCH strategy.
   *
   * For RESEARCH, the loop:
   * 1. Conducts web research based on the research questions
   * 2. Synthesizes findings into a research report
   * 3. Transitions to PLANNING with research context injected
   *
   * @param decision - StartupDecision with research questions
   */
  private async executeResearchStrategy(decision: StartupDecision): Promise<void> {
    this.log('Executing RESEARCH strategy');

    // Log research questions
    if (decision.researchQuestions && decision.researchQuestions.length > 0) {
      this.log('Research questions:');
      for (const question of decision.researchQuestions) {
        this.log(`  - ${question}`);
      }
    }

    // TODO (M15-M16): Implement research phase
    // 1. Launch research agent with web search access
    // 2. Collect and synthesize research findings
    // 3. Transition to PLANNING with research context

    this.log('RESEARCH strategy stub - actual logic comes in M15-M16');
    await this.transitionTo('completed', 'RESEARCH stub completed');
  }

  /**
   * Executes the CUSTOM strategy.
   *
   * For CUSTOM, the loop:
   * 1. Uses the custom loop configuration for iteration patterns
   * 2. Has specialized stopping conditions
   * 3. Supports exploratory tasks like bug hunting or security audits
   *
   * @param decision - StartupDecision with custom loop configuration
   */
  private async executeCustomStrategy(decision: StartupDecision): Promise<void> {
    this.log('Executing CUSTOM strategy');

    // Log custom loop configuration
    if (decision.customLoopConfig) {
      this.log(`Custom loop type: ${decision.customLoopConfig.loopType}`);
      this.log(`Max iterations: ${decision.customLoopConfig.maxIterations}`);
      this.log(`Description: ${decision.customLoopConfig.description}`);
      if (decision.customLoopConfig.targetPath) {
        this.log(`Target path: ${decision.customLoopConfig.targetPath}`);
      }
    }

    // TODO (M15-M16): Implement custom loop execution
    // 1. Set up custom loop based on configuration
    // 2. Execute iterations with custom stopping conditions
    // 3. Track issues found/fixed per iteration

    this.log('CUSTOM strategy stub - actual logic comes in M15-M16');
    await this.transitionTo('completed', 'CUSTOM stub completed');
  }

  /**
   * Executes the SPEC_WRITING strategy.
   *
   * For SPEC_WRITING, the loop:
   * 1. Triggers the specification writing process (/quickspec or /deepspec)
   * 2. Generates specification documents
   * 3. Runs spec review agents
   * 4. Upon completion, transitions to PLANNING
   *
   * @param decision - StartupDecision with spec writing configuration
   */
  private async executeSpecWritingStrategy(decision: StartupDecision): Promise<void> {
    this.log('Executing SPEC_WRITING strategy');

    // Log spec writing configuration
    if (decision.specWritingConfig) {
      this.log(`Spec type: ${decision.specWritingConfig.specType}`);
      if (decision.specWritingConfig.productBrief) {
        this.log(`Product brief: ${decision.specWritingConfig.productBrief}`);
      }
      if (decision.specWritingConfig.scope) {
        this.log(`Scope: ${decision.specWritingConfig.scope}`);
      }
    }

    // TODO (M15-M16): Implement spec writing workflow
    // 1. Determine quickspec vs deepspec based on configuration
    // 2. Execute specification generation
    // 3. Run spec review agents
    // 4. Transition to PLANNING with generated specs

    this.log('SPEC_WRITING strategy stub - actual logic comes in M15-M16');
    await this.transitionTo('completed', 'SPEC_WRITING stub completed');
  }

  // ===========================================================================
  // Private Methods - State Management
  // ===========================================================================

  /**
   * Creates the initial loop state.
   */
  private createInitialState(): LoopState {
    return {
      loopId: this.generateLoopId(),
      phase: 'startup',
      strategy: null,
      iteration: 0,
      currentMilestone: null,
      sessionIds: [],
      activeSessionId: null,
      phaseHistory: [],
      error: null,
      startedAt: new Date(),
      endedAt: null,
    };
  }

  /**
   * Runs a state-machine mutation and always refreshes the driver's public
   * state. Mutations happen before persistence, so rejected writes must still
   * leave every in-memory reader on the same state-machine snapshot.
   */
  private async runStateMachineMutation<T>(
    stateMachine: LoopStateMachine,
    mutation: () => Promise<T>,
  ): Promise<T> {
    try {
      return await mutation();
    } finally {
      this.state = stateMachine.getState();
    }
  }

  /** Updates mutable loop state through the durable state machine when present. */
  private async updateLoopState(updates: LoopStateUpdate): Promise<void> {
    const stateMachine = this.stateMachine;
    if (stateMachine) {
      await this.runStateMachineMutation(stateMachine, () => stateMachine.updateState(updates));
      return;
    }
    Object.assign(this.state, updates);
  }

  /**
   * Transitions to a new phase.
   *
   * @param to - Target phase
   * @param reason - Reason for transition
   * @param decision - Optional supervisor decision that triggered the transition
   */
  private async transitionTo(
    to: LoopPhase,
    reason: string,
    decision?: SupervisorDecision,
  ): Promise<void> {
    const from = this.state.phase;

    // Use state machine if available
    if (this.stateMachine) {
      const stateMachine = this.stateMachine;
      await this.runStateMachineMutation(stateMachine, () =>
        stateMachine.transition(to, reason, {
          decision,
          sessionId: this.state.activeSessionId ?? undefined,
        }),
      );

      // Store decision
      if (decision) {
        this.lastDecision = decision;
      }

      this.log(`Phase transition: ${from} -> ${to} (${reason})`);
      return;
    }

    // Fallback to direct state management
    const transition: PhaseTransition = {
      from,
      to,
      timestamp: new Date(),
      reason,
      sessionId: this.state.activeSessionId,
    };

    this.state.phase = to;
    this.state.phaseHistory.push(transition);

    if (to === 'completed' || to === 'failed') {
      this.state.endedAt = new Date();
    }

    if (decision) {
      this.lastDecision = decision;
    }

    // Record transition
    if (this.recorder) {
      await this.recorder.recordStateTransition(transition);
    }

    // Emit event
    this.emit({
      type: 'phase_change',
      loopId: this.state.loopId,
      from,
      to,
      reason,
      timestamp: transition.timestamp,
    });

    this.log(`Phase transition: ${from} -> ${to} (${reason})`);
  }

  /**
   * Checks for pending feedback and delivers it to the current session.
   *
   * Should be called before each phase to ensure feedback is delivered.
   *
   * @returns Array of delivered feedback records
   */
  private async checkAndDeliverFeedback(): Promise<FeedbackRecord[]> {
    if (!this.feedbackManager || !this.state.activeSessionId) {
      return [];
    }

    const answered = await this.feedbackManager.checkPendingFeedback();

    for (const record of answered) {
      await this.feedbackManager.deliverFeedback(this.state.activeSessionId, record);
      this.log(`Delivered feedback: ${record.request.question}`);
    }

    return answered;
  }

  /**
   * Pause checkpoint - checks if pause was requested and waits if so.
   *
   * Call this at safe points in the loop where pausing is acceptable.
   *
   * @returns true if execution should continue, false if cancelled
   */
  private async pauseCheckpoint(): Promise<boolean> {
    // Check for cancellation first
    if (this.isCancelled) {
      return false;
    }

    // Check for pause request
    if (this.isPaused) {
      this.log('Pausing at checkpoint...');

      // Persist state before pausing
      if (this.recorder) {
        await this.persistState();
      }

      // Transition to paused state
      const previousPhase = this.state.phase;
      if (this.stateMachine && this.stateMachine.canTransition('paused')) {
        const stateMachine = this.stateMachine;
        await this.runStateMachineMutation(stateMachine, () =>
          stateMachine.transition('paused', 'Pause checkpoint'),
        );
      }

      // Signal that we're paused
      if (this.pauseResolve) {
        this.pauseResolve();
      }

      // Wait for resume
      await new Promise<void>(resolve => {
        this.pauseResolve = resolve;
      });

      // Restore previous phase if we're continuing
      if (
        !this.isCancelled &&
        this.stateMachine &&
        this.stateMachine.canTransition(previousPhase)
      ) {
        const stateMachine = this.stateMachine;
        await this.runStateMachineMutation(stateMachine, () =>
          stateMachine.transition(previousPhase, 'Resumed from pause'),
        );
      }

      return !this.isCancelled;
    }

    return true;
  }

  /**
   * Creates the final result.
   */
  private createResult(): LoopResult {
    const durationMs = this.state.endedAt
      ? this.state.endedAt.getTime() - this.state.startedAt.getTime()
      : Date.now() - this.state.startedAt.getTime();

    return {
      state: { ...this.state },
      success: this.state.phase === 'completed',
      decision: this.lastDecision,
      summary: this.createResultSummary(),
      completedMilestones: [], // TODO: Track completed milestones in status file
      dumpDir: this.recorder?.getDumpDir() ?? null,
      durationMs,
    };
  }

  /**
   * Creates a summary string for the result.
   */
  private createResultSummary(): string {
    if (this.state.error) {
      return `Loop failed: ${this.state.error}`;
    }

    if (this.state.phase === 'completed') {
      return `Loop completed successfully after ${this.state.iteration + 1} iteration(s)`;
    }

    return `Loop ended in phase: ${this.state.phase}`;
  }

  // ===========================================================================
  // Private Methods - Utilities
  // ===========================================================================

  /**
   * Generates a unique loop ID.
   */
  private generateLoopId(): string {
    return `loop-${Date.now()}-${crypto.randomBytes(4).toString('hex')}`;
  }

  /**
   * Extracts a task name from the prompt for dump directory naming.
   */
  private extractTaskName(): string {
    // Take first 50 chars of prompt, sanitize for use as directory name
    return this.config.prompt
      .slice(0, 50)
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '');
  }

  /**
   * Emits an event to all handlers.
   */
  private emit(event: LoopEvent): void {
    for (const handler of this.eventHandlers) {
      try {
        handler(event);
      } catch (error) {
        console.error('Error in loop event handler:', error);
      }
    }
  }

  /**
   * Logs a message.
   */
  private log(message: string): void {
    console.log(`[LoopDriver] ${message}`);
  }

  private sdkAuthorizationHeaders(): Record<string, string> {
    const token = process.env['AH_SDK_TOKEN'];
    return token ? { Authorization: `AhSdkToken ${token}` } : {};
  }

  private async spawnSubSession(
    taskId: string,
    request: SpawnSubSessionRequest,
  ): Promise<SpawnSubSessionResponse> {
    const response = await fetch(
      `${this.apiClient.getBaseUrl()}/tasks/${encodeURIComponent(taskId)}/sub-sessions`,
      {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...this.sdkAuthorizationHeaders(),
        },
        body: JSON.stringify(request),
      },
    );

    if (!response.ok) {
      const body = await response.text();
      throw new Error(
        `Failed to spawn sub-session for task ${taskId}: HTTP ${response.status} ${body}`,
      );
    }

    return (await response.json()) as SpawnSubSessionResponse;
  }

  /**
   * Cleans up resources.
   */
  private cleanup(): void {
    if (this.activeSSEClient) {
      this.activeSSEClient.close();
      this.activeSSEClient = null;
    }

    if (this.feedbackManager) {
      this.feedbackManager.dispose();
    }

    // Keep loop-state.json after terminal states. The dump summary, REST task
    // projection, and WebUI all use it as the public final state record.
  }
}

/**
 * Creates a new Loop Driver instance.
 *
 * @param config - Loop configuration
 * @returns Configured Loop Driver
 */
export function createLoopDriver(config: LoopConfig): LoopDriver {
  return new LoopDriver(config);
}
