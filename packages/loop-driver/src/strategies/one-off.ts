/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ONE_OFF execution strategy implementation.
 *
 * The ONE_OFF strategy is designed for simple, well-defined tasks that can be
 * completed in a single implementation session. It provides the simplest
 * execution flow:
 *
 * Flow: Start-Up Agent -> Implementation Agent -> Done
 *
 * Characteristics:
 * - Single file or small, localized change
 * - Clear, unambiguous requirements
 * - No planning document needed
 * - Direct implementation with optional review pass
 * - Estimated completion: < 1 hour
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M15 milestone
 */

import type { ExecutionStrategy, StrategyExecutionContext, StrategyResult } from '../types.js';
import { collectSessionEventsWithStatusFallback } from '../session-events.js';
import { buildAgentSettingsFields, parseAcpCmd, buildExecutionModeFields } from './utils.js';

// =============================================================================
// ONE_OFF Strategy Implementation
// =============================================================================

/**
 * ONE_OFF execution strategy.
 *
 * Executes a single implementation session without creating a status file.
 * Best suited for simple, well-defined tasks.
 *
 * @example
 * ```typescript
 * const strategy = new OneOffStrategy();
 * const result = await strategy.execute(context);
 * ```
 */
export class OneOffStrategy implements ExecutionStrategy {
  readonly name = 'ONE_OFF' as const;

  /**
   * Executes the ONE_OFF strategy.
   *
   * 1. Creates an implementation session via REST API
   * 2. Sends the task prompt to the implementation agent
   * 3. Waits for session completion
   * 4. Returns result (success/failure)
   *
   * @param context - Strategy execution context
   * @returns Strategy execution result
   */
  async execute(context: StrategyExecutionContext): Promise<StrategyResult> {
    const { config, apiClient, recorder, log, emit, transitionTo } = context;

    log('Executing ONE_OFF strategy');

    // Transition to implementation phase
    await transitionTo('implementation', 'Starting single-session implementation');

    // Check for cancellation
    if (context.isCancelled()) {
      await transitionTo('failed', 'Loop cancelled before implementation');
      return {
        success: false,
        decision: null,
        summary: 'Loop cancelled before implementation started',
        completedMilestones: [],
      };
    }

    try {
      // Create task via REST API
      const taskRequest = this.createTaskRequest(context);

      if (recorder) {
        await recorder.recordApiRequest({
          method: 'POST',
          url: '/tasks',
          body: taskRequest,
        });
      }

      const response = await apiClient.createTask(taskRequest);

      if (recorder) {
        await recorder.recordApiResponse({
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

      await context.setActiveSessionId(sessionId);
      await context.addSessionId(sessionId);

      emit({
        type: 'session_start',
        loopId: context.state.loopId,
        sessionId,
        role: 'implementation',
        iteration: context.state.iteration,
        timestamp: new Date(),
      });

      // Record session start
      let sessionDir: string | undefined;
      if (recorder) {
        sessionDir = await recorder.startSession(
          sessionId,
          'implementation',
          context.state.iteration,
        );
        await recorder.recordSessionPrompt(sessionDir, config.prompt);
      }

      // Wait for session to complete while collecting events
      const eventsUrl = apiClient.getSessionEventsUrl(sessionId);
      const { events, finalStatus } = await collectSessionEventsWithStatusFallback({
        eventsUrl,
        sessionId,
        timeoutMs: config.sessionTimeoutMs,
        signal: context.abortSignal,
        getSession: id => apiClient.getSession(id),
        cancelSession: id => apiClient.cancelSession(id),
        log,
      });

      await context.setActiveSessionId(null);

      emit({
        type: 'session_end',
        loopId: context.state.loopId,
        sessionId,
        role: 'implementation',
        status: finalStatus,
        timestamp: new Date(),
      });

      // Record all SSE events and session end
      if (recorder && sessionDir) {
        for (const event of events) {
          await recorder.recordSseEvent(event);
          await recorder.recordSessionTranscriptEvent(sessionDir, event);
        }

        await recorder.endSession(sessionDir, {
          sessionId,
          role: 'implementation',
          iteration: context.state.iteration,
          status: finalStatus,
          startedAt: new Date().toISOString(),
          endedAt: new Date().toISOString(),
        });
      }

      // Determine result based on session status
      if (finalStatus === 'completed') {
        await transitionTo('completed', 'Implementation completed successfully');
        return {
          success: true,
          decision: 'DEVELOPMENT_COMPLETE',
          summary: 'ONE_OFF task completed successfully in a single session',
          completedMilestones: [],
        };
      } else {
        await context.setError(`Session ended with status: ${finalStatus}`);
        await transitionTo('failed', `Session ${finalStatus}`);
        return {
          success: false,
          decision: null,
          summary: `ONE_OFF task failed: session ended with status ${finalStatus}`,
          completedMilestones: [],
        };
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      await context.setError(message);
      log(`Error in ONE_OFF execution: ${message}`);
      await transitionTo('failed', message);

      return {
        success: false,
        decision: null,
        summary: `ONE_OFF task failed: ${message}`,
        completedMilestones: [],
      };
    }
  }

  /**
   * Creates a task request for the implementation session.
   *
   * @param context - Strategy execution context
   * @returns Task creation request
   */
  private createTaskRequest(
    context: StrategyExecutionContext,
  ): StrategyExecutionContext['apiClient'] extends { createTask: (req: infer R) => unknown }
    ? R
    : never {
    const { config, state } = context;

    return {
      prompt: config.prompt,
      repo: {
        mode: 'none' as const,
      },
      runtime: {
        type: 'local' as const,
      },
      agents: [
        {
          type: config.agentType,
          version: 'latest',
          ...buildAgentSettingsFields(config.model),
          ...(config.acpAgentCmd
            ? {
                acpStdioLaunchCommand: parseAcpCmd(config.acpAgentCmd),
              }
            : {}),
        },
      ],
      workspace_path: config.workspace,
      ...buildExecutionModeFields({
        workingCopyMode: config.workingCopyMode,
        noSandbox: config.noSandbox,
      }),
      output: {
        format: 'stream-json' as const,
        flavor: 'ah' as const,
        nonInteractive: true,
      },
      ...(config.llmProvider
        ? {
            llmProvider: {
              ...config.llmProvider,
              // Override API key with role-specific key for LlmMockServer routing
              apiKey: config.llmProvider.apiKey.startsWith('test-key-')
                ? `test-key-implementation`
                : config.llmProvider.apiKey,
            },
          }
        : {}),
      ...(config.parentSessionId ? { parentSessionId: config.parentSessionId } : {}),
      labels: {
        'loop-driver': 'true',
        'loop-id': state.loopId,
        role: 'implementation',
        iteration: String(state.iteration),
        strategy: 'ONE_OFF',
      },
    };
  }
}

/**
 * Creates a new ONE_OFF strategy instance.
 *
 * @returns Configured ONE_OFF strategy
 */
export function createOneOffStrategy(): OneOffStrategy {
  return new OneOffStrategy();
}
