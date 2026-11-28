/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  ParsedScenario,
  TimelineStep,
  WebUIAssertStep,
  SessionAssertion,
  DraftAssertion,
  FocusAssertion,
  FooterAssertion,
} from './scenario-types';
import { resetTestTime, advanceTime } from '@agent-harbor/webui-shared/services/clock';
import { Effect } from 'effect';
import type { Session, DraftTask } from '~/lib/api';
import type { DraftSaveState, FocusState } from '@agent-harbor/webui-shared/state/types/index';

/**
 * Result of executing a scenario.
 */
export interface ScenarioRunResult {
  /** The scenario that was executed */
  scenario: ParsedScenario;

  /** Events collected during execution */
  events: ScenarioEvent[];

  /** Final session state */
  finalState: ScenarioState;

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
  type: 'thinking' | 'text' | 'tool_execution' | 'file_edit' | 'status' | 'log';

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
 * Structured state returned by the getState callback.
 *
 * Provides typed access to LiveStore state for assertion validation.
 * All fields are optional — callers provide only what their tests need.
 */
export interface ScenarioState {
  /** All current sessions */
  sessions?: Session[];

  /** All current drafts */
  drafts?: DraftTask[];

  /**
   * Formatted activity lines per session ID.
   * Each session maps to an array of display strings (max 3 non-empty lines).
   */
  activityLines?: Record<string, string[]>;

  /** Current UI focus state */
  focusState?: FocusState;

  /** Draft save states keyed by draft ID */
  draftSaveStates?: Record<string, DraftSaveState>;

  /** Footer shortcuts (left and right labels) */
  footerShortcuts?: { left: string; right: string };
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
   * Called when scenario needs to inject SSE events into LiveStore.
   *
   * The event object matches the SessionEvent type from @agent-harbor/sse-client:
   * - ThinkingEvent: { type: 'thinking', thought: string, sessionId, ts }
   * - ToolExecutionEvent: { type: 'tool_execution', tool_name: string, ... }
   * - FileEditEvent: { type: 'file_edit', file_path: string, ... }
   * - StatusEvent: { type: 'status', status: string, sessionId, ts }
   */
  onSSEEvent?: (sessionId: string, event: Record<string, unknown>) => void;

  /**
   * State callback for assertions.
   * Called to get current application state when an assert step is executed.
   * Returns structured state matching ScenarioState interface.
   */
  getState?: () => ScenarioState;
}

/**
 * Scenario runner that executes timeline steps with Effect TestClock integration.
 *
 * This runner plays back scenario timeline steps, advances TestClock to step times,
 * injects SSE events into LiveStore (via the onSSEEvent callback), and validates
 * assertions against application state (via the getState callback).
 *
 * SSE events are emitted in the SessionEvent format expected by LiveStore:
 * - Thinking events use `thought` (not `content`)
 * - Tool events use `tool_execution` type with `tool_name` field
 * - File edits use `file_path` (not `path`)
 * All events include `sessionId` and `ts` (ISO 8601) fields.
 *
 * Key features:
 * - Deterministic time via TestClock
 * - SSE event injection at precise timeline points
 * - Inline assertion validation via `assert` steps
 * - Time advancement via `baseTimeDelta` steps
 * - Event collection for debugging
 *
 * Example usage:
 * ```typescript
 * const runner = new ScenarioRunner(scenario, {
 *   onSSEEvent: (sessionId, event) => {
 *     store['applySessionEvent'](sessionId, event as SessionEvent);
 *   },
 *   getState: () => ({
 *     sessions: store.listSessions(),
 *     activityLines: Object.fromEntries(
 *       store.listSessions().map(s => [s.id, store.getLiveActivityLines(s.id)])
 *     ),
 *   }),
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
        const step = this.scenario.timeline[i]!;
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
   *
   * Dispatches to the appropriate handler based on the step's discriminant key.
   * Handles all standard scenario timeline events plus WebUI-specific extensions
   * (assert, baseTimeDelta).
   */
  private async executeStep(step: TimelineStep, index: number): Promise<void> {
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
    } else if ('assert' in step) {
      this.executeAssert(step.assert, index);
    } else if ('baseTimeDelta' in step) {
      this.executeBaseTimeDelta(step.baseTimeDelta);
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
      this.doAdvanceTime(input.relativeTime);
      this.logEvent('log', { message: 'User input', input: input.input });
    }
  }

  /**
   * Executes LLM response steps, emitting SSE events in SessionEvent format.
   *
   * Handles both `thinking` and `think` keys (Scenario-Format.md uses `think`).
   * Thinking events emit { type: 'thinking', thought: '...' } matching
   * the ThinkingEvent interface from @agent-harbor/sse-client.
   *
   * Assistant text events are logged but do not produce LiveStore state changes,
   * since LiveStore's SessionEvent union does not include a plain text event type.
   */
  private async executeLlmResponse(responses: any[], _index: number): Promise<void> {
    for (const response of responses) {
      if ('assistant' in response) {
        for (const chunk of response.assistant) {
          this.doAdvanceTime(chunk.relativeTime);
          // Assistant text is logged but does not map to a SessionEvent type
          // that LiveStore processes. It could be used for future chat display.
          this.logEvent('text', { content: chunk.content });
        }
      } else if ('thinking' in response || 'think' in response) {
        // Handle both 'thinking' (TypeScript types) and 'think' (YAML Scenario-Format.md)
        const chunks = response.thinking || response.think;
        for (const chunk of chunks) {
          this.doAdvanceTime(chunk.relativeTime);
          // Emit ThinkingEvent: uses `thought` field, not `content`
          // See: js-libs/sse-client/src/types.ts ThinkingEvent interface
          this.injectSSEEvent('thinking', { thought: chunk.content });
        }
      }
    }
  }

  /**
   * Executes agent tool use steps, emitting ToolExecutionEvent-format SSE events.
   *
   * Maps scenario format to LiveStore's SessionEvent structure:
   * - Tool start: { type: 'tool_execution', tool_name: '...', tool_call_id: '...' }
   * - Progress/stdout: { type: 'tool_execution', tool_name: '...', last_line: '...' }
   * - Completion: { type: 'tool_execution', tool_name: '...', tool_output: '...', tool_status: '...' }
   *
   * See: js-libs/sse-client/src/types.ts ToolExecutionEvent interface
   * See: webui/shared/src/state/types/index.ts applyEventToActivity()
   */
  private async executeAgentToolUse(step: any, _index: number): Promise<void> {
    // Tool start event — triggers new activity row in LiveStore
    this.injectSSEEvent('tool_execution', {
      tool_name: step.toolName,
      tool_call_id: step.toolCallId,
      tool_args: step.args,
    });

    // Progress updates — emitted as last_line updates (in-place, no scrolling)
    if (step.progress) {
      for (const progress of step.progress) {
        this.doAdvanceTime(progress.relativeTime);
        this.injectSSEEvent('tool_execution', {
          tool_name: step.toolName,
          tool_call_id: step.toolCallId,
          last_line: progress.message,
        });
      }
    }

    // Tool execution events (stdout/stderr/completion)
    if (step.toolExecution) {
      for (const event of step.toolExecution.events) {
        // Advance to absolute time of this event
        const delta = event.timeMs - this.currentTime;
        if (delta > 0) {
          this.doAdvanceTime(delta);
        }

        if (event.type === 'stdout' || event.type === 'stderr') {
          // stdout/stderr lines map to last_line in-place updates
          this.injectSSEEvent('tool_execution', {
            tool_name: step.toolName,
            tool_call_id: step.toolCallId,
            last_line: event.content,
          });
        } else if (event.type === 'completion') {
          // Completion maps to tool_output with status
          this.injectSSEEvent('tool_execution', {
            tool_name: step.toolName,
            tool_call_id: step.toolCallId,
            tool_output: `exit code: ${event.exitCode}`,
            tool_status: step.status,
          });
        }
      }
    }
  }

  /**
   * Executes agent file edit steps, emitting FileEditEvent-format SSE events.
   *
   * Uses `file_path` (not `path`) to match the FileEditEvent interface.
   * See: js-libs/sse-client/src/types.ts FileEditEvent interface
   */
  private async executeAgentEdits(step: any, _index: number): Promise<void> {
    this.injectSSEEvent('file_edit', {
      file_path: step.path,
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

  // ---------------------------------------------------------------------------
  // WebUI-specific step handlers
  // ---------------------------------------------------------------------------

  /**
   * Advances TestClock by an explicit time delta.
   *
   * Used in YAML scenarios as:
   * ```yaml
   * - baseTimeDelta: 500
   * ```
   *
   * This fires any pending TestClock callbacks (e.g. debounce timers)
   * scheduled before the new time.
   */
  private executeBaseTimeDelta(deltaMs: number): void {
    this.doAdvanceTime(deltaMs);
    this.logEvent('log', {
      message: `Time advanced by ${deltaMs}ms`,
      currentTime: this.currentTime,
    });
  }

  /**
   * Validates WebUI state assertions.
   *
   * Reads current state via getState() callback and checks each specified
   * assertion field. Only fields present in the assert step are validated —
   * omitted fields are ignored, allowing focused assertions.
   *
   * Used in YAML scenarios as:
   * ```yaml
   * - assert:
   *     description: "Session is running with 3 activity rows"
   *     session:
   *       id: "session-1"
   *       status: "running"
   *       activityRowCount: 3
   *       activityContains: ["Thoughts:", "Tool usage:"]
   *       activityNotContains: ["old thought"]
   * ```
   */
  private executeAssert(assertion: WebUIAssertStep, index: number): void {
    const state = this.options.getState();
    const desc = assertion.description ? ` (${assertion.description})` : '';

    if (assertion.session) {
      this.assertSession(assertion.session, state, index, desc);
    }

    if (assertion.draft) {
      this.assertDraft(assertion.draft, state, index, desc);
    }

    if (assertion.focus) {
      this.assertFocus(assertion.focus, state, index, desc);
    }

    if (assertion.footer) {
      this.assertFooter(assertion.footer, state, index, desc);
    }
  }

  /**
   * Validates session-related assertions against current state.
   */
  private assertSession(
    expected: SessionAssertion,
    state: ScenarioState,
    index: number,
    desc: string,
  ): void {
    const session = state.sessions?.find(s => s.id === expected.id);

    if (!session) {
      this.failures.push({
        stepIndex: index,
        expected: `session '${expected.id}' to exist`,
        actual: 'not found',
        message: `Assert step ${index}${desc}: session '${expected.id}' not found`,
      });
      return;
    }

    if (expected.status !== undefined) {
      this.validateAssertion(
        index,
        expected.status,
        session.status,
        `Assert step ${index}${desc}: session '${expected.id}' status`,
      );
    }

    // Activity assertions require activityLines in state
    const lines = state.activityLines?.[expected.id];

    if (expected.activityRowCount !== undefined) {
      const nonEmptyCount = lines?.filter(l => l !== '').length ?? 0;
      this.validateAssertion(
        index,
        expected.activityRowCount,
        nonEmptyCount,
        `Assert step ${index}${desc}: session '${expected.id}' activity row count`,
      );
    }

    if (expected.activityContains) {
      const allLines = (lines ?? []).join('\n');
      for (const needle of expected.activityContains) {
        if (!allLines.includes(needle)) {
          this.failures.push({
            stepIndex: index,
            expected: `activity to contain '${needle}'`,
            actual: allLines,
            message: `Assert step ${index}${desc}: session '${expected.id}' activity missing '${needle}'`,
          });
        }
      }
    }

    if (expected.activityNotContains) {
      const allLines = (lines ?? []).join('\n');
      for (const needle of expected.activityNotContains) {
        if (allLines.includes(needle)) {
          this.failures.push({
            stepIndex: index,
            expected: `activity to NOT contain '${needle}'`,
            actual: allLines,
            message: `Assert step ${index}${desc}: session '${expected.id}' activity unexpectedly contains '${needle}'`,
          });
        }
      }
    }
  }

  /**
   * Validates draft-related assertions against current state.
   */
  private assertDraft(
    expected: DraftAssertion,
    state: ScenarioState,
    index: number,
    desc: string,
  ): void {
    const draft = state.drafts?.find(d => d.id === expected.id);

    if (!draft) {
      this.failures.push({
        stepIndex: index,
        expected: `draft '${expected.id}' to exist`,
        actual: 'not found',
        message: `Assert step ${index}${desc}: draft '${expected.id}' not found`,
      });
      return;
    }

    if (expected.prompt !== undefined) {
      this.validateAssertion(
        index,
        expected.prompt,
        draft.prompt,
        `Assert step ${index}${desc}: draft '${expected.id}' prompt`,
      );
    }

    if (expected.saveStatus !== undefined) {
      const saveState = state.draftSaveStates?.[expected.id];
      this.validateAssertion(
        index,
        expected.saveStatus,
        saveState?.status,
        `Assert step ${index}${desc}: draft '${expected.id}' save status`,
      );
    }
  }

  /**
   * Validates focus-related assertions against current state.
   */
  private assertFocus(
    expected: FocusAssertion,
    state: ScenarioState,
    index: number,
    desc: string,
  ): void {
    const focus = state.focusState;

    if (!focus) {
      this.failures.push({
        stepIndex: index,
        expected: 'focus state to be available',
        actual: 'undefined',
        message: `Assert step ${index}${desc}: focus state not provided by getState()`,
      });
      return;
    }

    if (expected.element !== undefined) {
      this.validateAssertion(
        index,
        expected.element,
        focus.focusedElement,
        `Assert step ${index}${desc}: focused element`,
      );
    }

    if (expected.draftId !== undefined) {
      this.validateAssertion(
        index,
        expected.draftId,
        focus.focusedDraftId,
        `Assert step ${index}${desc}: focused draft ID`,
      );
    }

    if (expected.sessionId !== undefined) {
      this.validateAssertion(
        index,
        expected.sessionId,
        focus.focusedSessionId,
        `Assert step ${index}${desc}: focused session ID`,
      );
    }
  }

  /**
   * Validates footer shortcut assertions against current state.
   */
  private assertFooter(
    expected: FooterAssertion,
    state: ScenarioState,
    index: number,
    desc: string,
  ): void {
    const footer = state.footerShortcuts;

    if (!footer) {
      this.failures.push({
        stepIndex: index,
        expected: 'footer shortcuts to be available',
        actual: 'undefined',
        message: `Assert step ${index}${desc}: footer shortcuts not provided by getState()`,
      });
      return;
    }

    if (expected.leftContains !== undefined && !footer.left.includes(expected.leftContains)) {
      this.failures.push({
        stepIndex: index,
        expected: `footer left to contain '${expected.leftContains}'`,
        actual: footer.left,
        message: `Assert step ${index}${desc}: footer left missing '${expected.leftContains}'`,
      });
    }

    if (expected.rightContains !== undefined && !footer.right.includes(expected.rightContains)) {
      this.failures.push({
        stepIndex: index,
        expected: `footer right to contain '${expected.rightContains}'`,
        actual: footer.right,
        message: `Assert step ${index}${desc}: footer right missing '${expected.rightContains}'`,
      });
    }
  }

  // ---------------------------------------------------------------------------
  // Internal helpers
  // ---------------------------------------------------------------------------

  /**
   * Advances TestClock by the given delta.
   */
  private doAdvanceTime(deltaMs: number): void {
    if (deltaMs <= 0) return;
    this.currentTime += deltaMs;
    // Use Effect's advanceTime (sync execution via runSync).
    // This fires pending TestClock callbacks (debounce timers, intervals).
    Effect.runSync(advanceTime(deltaMs));
  }

  /**
   * Injects an SSE event at the current time.
   *
   * Events include `sessionId` and `ts` fields matching the BaseSessionEvent
   * interface from @agent-harbor/sse-client, ensuring LiveStore receives
   * well-formed SessionEvent objects.
   */
  private injectSSEEvent(type: string, payload: Record<string, unknown>): void {
    const sessionId = this.getSessionId();

    // Build event matching the SessionEvent structure expected by LiveStore.
    // All SessionEvent variants extend BaseSessionEvent which requires
    // sessionId (string) and ts (ISO 8601 string).
    const event: Record<string, unknown> = {
      type,
      sessionId,
      ts: new Date(this.currentTime).toISOString(),
      ...payload,
    };

    this.options.onSSEEvent(sessionId, event);
    this.logEvent(type as ScenarioEvent['type'], payload);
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
