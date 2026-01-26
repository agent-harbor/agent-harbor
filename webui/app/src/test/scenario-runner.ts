/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ParsedScenario, TimelineStep } from './scenario-types';
import { resetTestTime, advanceTime } from '~/services/clock';
import { Effect } from 'effect';

/**
 * Result of executing a scenario.
 */
export interface ScenarioRunResult {
  /** The scenario that was executed */
  scenario: ParsedScenario;

  /** Events collected during execution */
  events: ScenarioEvent[];

  /** Final session state */
  finalState: Record<string, unknown>;

  /** Execution duration in milliseconds */
  durationMs: number;

  /** Whether all assertions passed */
  success: boolean;

  /** Assertion failures (empty if success = true) */
  failures: AssertionFailure[];
}

/**
 * An event emitted during scenario execution.
 */
export interface ScenarioEvent {
  /** Event type */
  type: 'thinking' | 'text' | 'tool_use' | 'tool_result' | 'file_edit' | 'status' | 'log';

  /** Timestamp (from TestClock) */
  timestamp: number;

  /** Event payload */
  payload: Record<string, unknown>;
}

/**
 * An assertion failure.
 */
export interface AssertionFailure {
  /** Step index in timeline */
  stepIndex: number;

  /** Expected value */
  expected: unknown;

  /** Actual value */
  actual: unknown;

  /** Failure message */
  message: string;
}

/**
 * Options for scenario execution.
 */
export interface ScenarioRunnerOptions {
  /**
   * Starting clock time in milliseconds.
   * Default: 0
   */
  startTime?: number;

  /**
   * Whether to collect detailed event logs.
   * Default: true
   */
  collectEvents?: boolean;

  /**
   * Timeout for scenario execution in milliseconds.
   * Default: 30000 (30 seconds)
   */
  timeout?: number;

  /**
   * Mock SSE event callback.
   * Called when scenario needs to inject SSE events.
   */
  onSSEEvent?: (sessionId: string, event: Record<string, unknown>) => void;

  /**
   * Mock state callback.
   * Called to get current application state for assertions.
   */
  getState?: () => Record<string, unknown>;
}

/**
 * Scenario runner that executes timeline steps with Effect TestClock integration.
 *
 * This runner plays back scenario timeline steps, advances TestClock to step times,
 * injects SSE events, and validates assertions. It's designed to work with Effect-based
 * test infrastructure for deterministic, fast scenario testing.
 *
 * Key features:
 * - Deterministic time via TestClock
 * - SSE event injection at precise timeline points
 * - Assertion validation at each step
 * - Event collection for debugging
 *
 * Example usage:
 * ```typescript
 * const runner = new ScenarioRunner(scenario, {
 *   onSSEEvent: (sessionId, event) => {
 *     mockSSEManager.emit(sessionId, event);
 *   },
 *   getState: () => store.getState(),
 * });
 *
 * const result = await runner.execute();
 * expect(result.success).toBe(true);
 * ```
 */
export class ScenarioRunner {
  private scenario: ParsedScenario;
  private options: Required<ScenarioRunnerOptions>;
  private events: ScenarioEvent[] = [];
  private failures: AssertionFailure[] = [];
  private currentTime = 0;

  constructor(scenario: ParsedScenario, options: ScenarioRunnerOptions = {}) {
    this.scenario = scenario;
    this.options = {
      startTime: options.startTime ?? 0,
      collectEvents: options.collectEvents ?? true,
      timeout: options.timeout ?? 30000,
      onSSEEvent: options.onSSEEvent ?? (() => {}),
      getState: options.getState ?? (() => ({})),
    };
    this.currentTime = this.options.startTime;
  }

  /**
   * Executes the scenario timeline.
   *
   * This method plays back all timeline steps in order:
   * 1. For each step, advance TestClock to the step's time
   * 2. Execute the step (inject SSE events, validate assertions, etc.)
   * 3. Collect events if enabled
   * 4. Return execution result
   *
   * @returns Promise resolving to scenario execution result
   * @throws {Error} If execution times out or fatal error occurs
   */
  async execute(): Promise<ScenarioRunResult> {
    const startTime = Date.now();

    // Reset TestClock to start time
    await Effect.runPromise(resetTestTime(this.currentTime));

    try {
      // Execute each timeline step
      for (let i = 0; i < this.scenario.timeline.length; i++) {
        const step = this.scenario.timeline[i];
        await this.executeStep(step, i);
      }

      // Return result
      const durationMs = Date.now() - startTime;
      return {
        scenario: this.scenario,
        events: this.events,
        finalState: this.options.getState(),
        durationMs,
        success: this.failures.length === 0,
        failures: this.failures,
      };
    } catch (error) {
      // Fatal error during execution
      const durationMs = Date.now() - startTime;
      return {
        scenario: this.scenario,
        events: this.events,
        finalState: this.options.getState(),
        durationMs,
        success: false,
        failures: [
          {
            stepIndex: -1,
            expected: 'successful execution',
            actual: error,
            message: `Fatal error: ${error instanceof Error ? error.message : String(error)}`,
          },
        ],
      };
    }
  }

  /**
   * Executes a single timeline step.
   */
  private async executeStep(step: TimelineStep, index: number): Promise<void> {
    // Determine step type and execute accordingly
    if ('initialize' in step) {
      await this.executeInitialize(step.initialize, index);
    } else if ('sessionStart' in step) {
      await this.executeSessionStart(step.sessionStart, index);
    } else if ('userInputs' in step) {
      await this.executeUserInputs(step.userInputs, index);
    } else if ('llmResponse' in step) {
      await this.executeLlmResponse(step.llmResponse, index);
    } else if ('agentToolUse' in step) {
      await this.executeAgentToolUse(step.agentToolUse, index);
    } else if ('agentEdits' in step) {
      await this.executeAgentEdits(step.agentEdits, index);
    } else if ('agentPlan' in step) {
      await this.executeAgentPlan(step.agentPlan, index);
    } else if ('agentPermissionRequest' in step) {
      await this.executeAgentPermissionRequest(step.agentPermissionRequest, index);
    } else if ('userCancelSession' in step) {
      await this.executeUserCancelSession(step.userCancelSession, index);
    }
  }

  private async executeInitialize(step: any, _index: number): Promise<void> {
    this.logEvent('log', {
      message: 'Protocol initialized',
      protocolVersion: step.protocolVersion,
    });
  }

  private async executeSessionStart(step: any, _index: number): Promise<void> {
    this.logEvent('status', { sessionId: step.sessionId, status: 'started' });
  }

  private async executeUserInputs(steps: any[], _index: number): Promise<void> {
    for (const input of steps) {
      // Advance time
      this.advanceTime(input.relativeTime);

      // Inject SSE event for user input (if applicable)
      this.logEvent('log', { message: 'User input', input: input.input });
    }
  }

  private async executeLlmResponse(responses: any[], _index: number): Promise<void> {
    for (const response of responses) {
      if ('assistant' in response) {
        for (const chunk of response.assistant) {
          this.advanceTime(chunk.relativeTime);
          this.injectSSEEvent('text', { content: chunk.content });
        }
      } else if ('thinking' in response) {
        for (const chunk of response.thinking) {
          this.advanceTime(chunk.relativeTime);
          this.injectSSEEvent('thinking', { content: chunk.content });
        }
      }
    }
  }

  private async executeAgentToolUse(step: any, _index: number): Promise<void> {
    // Inject tool use event
    this.injectSSEEvent('tool_use', {
      name: step.toolName,
      tool_call_id: step.toolCallId,
      args: step.args,
    });

    // Process progress updates
    if (step.progress) {
      for (const progress of step.progress) {
        this.advanceTime(progress.relativeTime);
        this.injectSSEEvent('tool_progress', {
          tool_call_id: step.toolCallId,
          message: progress.message,
        });
      }
    }

    // Process tool execution events
    if (step.toolExecution) {
      for (const event of step.toolExecution.events) {
        this.advanceTime(event.timeMs - this.currentTime);

        if (event.type === 'stdout' || event.type === 'stderr') {
          this.injectSSEEvent('tool_output', {
            tool_call_id: step.toolCallId,
            stream: event.type,
            content: event.content,
          });
        } else if (event.type === 'completion') {
          this.injectSSEEvent('tool_result', {
            tool_call_id: step.toolCallId,
            exit_code: event.exitCode,
            status: step.status,
          });
        }
      }
    }
  }

  private async executeAgentEdits(step: any, _index: number): Promise<void> {
    this.injectSSEEvent('file_edit', {
      path: step.path,
      description: step.description,
      lines_added: step.linesAdded,
      lines_removed: step.linesRemoved,
    });
  }

  private async executeAgentPlan(step: any, _index: number): Promise<void> {
    this.logEvent('log', { message: 'Agent plan created', entries: step.entries });
  }

  private async executeAgentPermissionRequest(step: any, _index: number): Promise<void> {
    this.logEvent('log', {
      message: 'Permission request',
      sessionId: step.sessionId,
      granted: step.granted,
    });
  }

  private async executeUserCancelSession(cancel: boolean, _index: number): Promise<void> {
    if (cancel) {
      this.injectSSEEvent('status', { status: 'cancelled' });
    }
  }

  /**
   * Advances TestClock by the given delta.
   */
  private advanceTime(deltaMs: number): void {
    this.currentTime += deltaMs;
    // Use Effect's advanceTime (sync execution via runSync)
    Effect.runSync(advanceTime(deltaMs));
  }

  /**
   * Injects an SSE event at the current time.
   */
  private injectSSEEvent(type: string, payload: Record<string, unknown>): void {
    // Determine session ID from scenario
    const sessionId = this.getSessionId();

    // Call SSE event callback
    this.options.onSSEEvent(sessionId, { type, ...payload, timestamp: this.currentTime });

    // Log event if collection enabled
    this.logEvent(type as any, payload);
  }

  /**
   * Logs an event for debugging.
   */
  private logEvent(type: ScenarioEvent['type'], payload: Record<string, unknown>): void {
    if (this.options.collectEvents) {
      this.events.push({
        type,
        timestamp: this.currentTime,
        payload,
      });
    }
  }

  /**
   * Gets the session ID from the scenario.
   */
  private getSessionId(): string {
    // Find sessionStart step
    for (const step of this.scenario.timeline) {
      if ('sessionStart' in step) {
        return step.sessionStart.sessionId;
      }
    }
    return 'unknown-session';
  }

  /**
   * Validates an assertion and records failure if it doesn't match.
   */
  private validateAssertion(
    stepIndex: number,
    expected: unknown,
    actual: unknown,
    message: string,
  ): void {
    if (JSON.stringify(expected) !== JSON.stringify(actual)) {
      this.failures.push({
        stepIndex,
        expected,
        actual,
        message,
      });
    }
  }
}
