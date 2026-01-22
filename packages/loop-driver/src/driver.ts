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
 * This is a stub implementation for M13 (project setup). The actual loop
 * logic will be implemented in M14-M16.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org
 */

import * as fs from 'node:fs/promises';
import * as crypto from 'node:crypto';
import { ApiClient, type CreateTaskRequest } from './api/client.js';
import { SSEClient, waitForSessionCompletion } from './api/sse.js';
import { parseStatusFileFromPath } from './status-file/parser.js';
// Status file writer will be used in M14+ for updating status files after agent sessions
// import { writeStatusFileToPath, updateLastUpdated } from './status-file/writer.js';
import { DumpRecorder, createDumpPath } from './dump/recorder.js';
import { generateSummary } from './dump/summary.js';
import {
  type LoopConfig,
  type LoopState,
  type LoopResult,
  type LoopPhase,
  type PhaseTransition,
  type LoopEvent,
  type SessionRole,
  type StartupDecision,
  type StatusFile,
  LoopConfigSchema,
} from './types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Event handler for loop events.
 */
export type LoopEventHandler = (event: LoopEvent) => void;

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
  private isRunning = false;
  private isCancelled = false;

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
    if (this.isRunning) {
      throw new Error('Loop driver is already running');
    }

    this.isRunning = true;
    this.isCancelled = false;

    try {
      // Initialize dump recorder if dump directory specified
      if (this.config.dumpDir) {
        const dumpDir = createDumpPath(this.config.dumpDir, this.extractTaskName());
        this.recorder = new DumpRecorder(dumpDir);
        await this.recorder.initialize();
        await this.recorder.recordTaskConfig(this.config);

        // Record initial status file snapshot if exists
        if (this.config.statusFilePath) {
          try {
            const content = await fs.readFile(this.config.statusFilePath, 'utf-8');
            await this.recorder.recordStatusFileSnapshot(content, 'initial');
          } catch {
            // Status file may not exist yet
          }
        }
      }

      // Execute the loop
      await this.executeLoop();

      // Generate summary
      if (this.recorder) {
        await this.recorder.finalize(this.state);
        await generateSummary(this.recorder.getDumpDir());
      }

      return this.createResult();
    } finally {
      this.isRunning = false;
      this.cleanup();
    }
  }

  /**
   * Cancels the running loop.
   *
   * Stops all active sessions and terminates the loop.
   */
  async cancel(): Promise<void> {
    this.isCancelled = true;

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

  // ===========================================================================
  // Private Methods - Loop Execution
  // ===========================================================================

  /**
   * Executes the main loop.
   *
   * This is a stub implementation for M13. The actual loop logic
   * (phases 0-4) will be implemented in M14-M16.
   */
  private async executeLoop(): Promise<void> {
    this.log('Starting loop execution');

    // Transition to startup phase
    await this.transitionTo('startup', 'Loop started');

    // TODO (M14): Implement Start-Up Agent
    // For now, use forced strategy or default to ONE_OFF
    const strategy = this.config.forceStrategy ?? 'ONE_OFF';
    this.state.strategy = strategy;

    // Create a placeholder startup decision
    const startupDecision: StartupDecision = {
      strategy,
      reasoning: 'Strategy selected via configuration (M13 stub)',
    };

    if (this.recorder) {
      await this.recorder.recordStartupDecision(startupDecision);
    }

    this.emit({
      type: 'progress',
      loopId: this.state.loopId,
      message: `Selected strategy: ${strategy}`,
      timestamp: new Date(),
    });

    // Check for cancellation
    if (this.isCancelled) {
      await this.transitionTo('failed', 'Loop cancelled');
      return;
    }

    // Based on strategy, execute appropriate flow
    // TODO (M15-M16): Implement actual strategy execution
    switch (strategy) {
      case 'ONE_OFF':
        await this.executeOneOffStub();
        break;
      case 'PLANNING':
        await this.executePlanningStub();
        break;
      default:
        this.log(`Strategy ${strategy} not yet implemented (M13 stub)`);
        await this.transitionTo('completed', `Stub execution for ${strategy}`);
    }
  }

  /**
   * Stub implementation for ONE_OFF strategy.
   */
  private async executeOneOffStub(): Promise<void> {
    this.log('Executing ONE_OFF strategy (stub)');

    // Transition to implementation phase
    await this.transitionTo('implementation', 'Starting implementation');

    // TODO (M15): Launch actual implementation agent
    // For now, just create a task and monitor it

    try {
      // Create task via REST API
      const taskRequest = this.createTaskRequest('implementation');

      if (this.recorder) {
        await this.recorder.recordApiRequest({
          method: 'POST',
          url: '/tasks',
          body: taskRequest,
        });
      }

      const response = await this.apiClient.createTask(taskRequest);

      if (this.recorder) {
        await this.recorder.recordApiResponse({
          method: 'POST',
          url: '/tasks',
          status: 200,
          body: response,
        });
      }

      const sessionId = response.session_ids[0];
      if (!sessionId) {
        throw new Error('No session ID returned from task creation');
      }

      this.state.activeSessionId = sessionId;
      this.state.sessionIds.push(sessionId);

      this.emit({
        type: 'session_start',
        loopId: this.state.loopId,
        sessionId,
        role: 'implementation',
        iteration: this.state.iteration,
        timestamp: new Date(),
      });

      // Record session start
      let sessionDir: string | undefined;
      if (this.recorder) {
        sessionDir = await this.recorder.startSession(
          sessionId,
          'implementation',
          this.state.iteration,
        );
        await this.recorder.recordSessionPrompt(sessionDir, this.config.prompt);
      }

      // Wait for session to complete
      const eventsUrl = this.apiClient.getSessionEventsUrl(sessionId);
      const finalStatus = await waitForSessionCompletion(eventsUrl, this.config.sessionTimeoutMs);

      this.state.activeSessionId = null;

      this.emit({
        type: 'session_end',
        loopId: this.state.loopId,
        sessionId,
        role: 'implementation',
        status: finalStatus,
        timestamp: new Date(),
      });

      // Record session end
      if (this.recorder && sessionDir) {
        await this.recorder.endSession(sessionDir, {
          sessionId,
          role: 'implementation',
          iteration: this.state.iteration,
          status: finalStatus,
          startedAt: new Date().toISOString(),
          endedAt: new Date().toISOString(),
        });
      }

      // Transition based on result
      if (finalStatus === 'completed') {
        await this.transitionTo('completed', 'Implementation completed');
      } else {
        this.state.error = `Session ended with status: ${finalStatus}`;
        await this.transitionTo('failed', `Session ${finalStatus}`);
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.state.error = message;
      this.log(`Error in ONE_OFF execution: ${message}`);
      await this.transitionTo('failed', message);
    }
  }

  /**
   * Stub implementation for PLANNING strategy.
   */
  private async executePlanningStub(): Promise<void> {
    this.log('Executing PLANNING strategy (stub)');

    // Transition to planning phase
    await this.transitionTo('planning', 'Starting planning');

    // Check if status file exists
    let statusFile: StatusFile | null = null;
    if (this.config.statusFilePath) {
      try {
        statusFile = await parseStatusFileFromPath(this.config.statusFilePath);
        this.state.currentMilestone = statusFile.document.currentMilestone;
        this.log(`Loaded status file, current milestone: ${this.state.currentMilestone}`);
      } catch (error) {
        this.log(`No status file found or parse error: ${error}`);
      }
    }

    // TODO (M15): Create status file if it doesn't exist

    // Transition to implementation
    await this.transitionTo('implementation', 'Planning complete, starting implementation');

    // TODO (M16): Implement the full 4-step loop

    // For now, just mark as completed
    this.log('PLANNING loop stub - actual loop logic comes in M16');
    await this.transitionTo('completed', 'PLANNING stub completed');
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
   * Transitions to a new phase.
   *
   * @param to - Target phase
   * @param reason - Reason for transition
   */
  private async transitionTo(to: LoopPhase, reason: string): Promise<void> {
    const from = this.state.phase;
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
   * Creates the final result.
   */
  private createResult(): LoopResult {
    const durationMs = this.state.endedAt
      ? this.state.endedAt.getTime() - this.state.startedAt.getTime()
      : Date.now() - this.state.startedAt.getTime();

    return {
      state: { ...this.state },
      success: this.state.phase === 'completed',
      decision: null, // TODO: Populate from supervisor decision
      summary: this.createResultSummary(),
      completedMilestones: [], // TODO: Track completed milestones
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
  // Private Methods - Task Creation
  // ===========================================================================

  /**
   * Creates a task request for the REST API.
   *
   * @param role - Role of the session being created
   * @returns Task creation request
   */
  private createTaskRequest(role: SessionRole): CreateTaskRequest {
    // Build prompt based on role
    // TODO (M14-M16): Generate role-specific prompts based on session role
    // For now, use the base prompt for all roles
    const prompt = this.config.prompt;
    void role; // Suppress unused warning until M14 implements role-specific prompts

    return {
      prompt,
      repo: {
        mode: 'none', // Workspace is provided via workspace_path
      },
      runtime: {
        type: 'local',
      },
      agent: {
        type: this.config.agentType,
        version: 'latest',
        settings: {
          model: this.config.model,
        },
      },
      workspace_path: this.config.workspace,
      working_copy_mode: this.config.workingCopyMode,
      output: {
        format: 'stream-json',
        flavor: 'ah',
        nonInteractive: true,
      },
      labels: {
        'loop-driver': 'true',
        'loop-id': this.state.loopId,
        role,
        iteration: String(this.state.iteration),
      },
    };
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

  /**
   * Cleans up resources.
   */
  private cleanup(): void {
    if (this.activeSSEClient) {
      this.activeSSEClient.close();
      this.activeSSEClient = null;
    }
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
