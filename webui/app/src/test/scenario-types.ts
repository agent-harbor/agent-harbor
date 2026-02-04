/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TypeScript types for YAML scenario files.
 * These mirror the Rust scenario format used by e2e-tests and mock-agent.
 *
 * See tests/scenarios/ for examples of YAML scenario files.
 */

/**
 * A complete parsed scenario file.
 */
export interface ParsedScenario {
  /** Scenario name (unique identifier) */
  name: string;

  /** Human-readable description of what the scenario tests */
  description?: string;

  /** Tags for categorization and filtering */
  tags?: string[];

  /** ACP protocol capabilities required/tested by this scenario */
  acp?: AcpCapabilities;

  /** Timeline of events that make up the scenario */
  timeline: TimelineStep[];
}

/**
 * ACP protocol capabilities.
 */
export interface AcpCapabilities {
  /** Whether scenario requires loadSession support */
  loadSession?: boolean;

  /** Prompt capabilities (multimodal support) */
  promptCapabilities?: {
    image?: boolean;
    audio?: boolean;
    files?: boolean;
    richText?: boolean;
  };
}

/**
 * A single step in the scenario timeline.
 * Each step represents an event at a specific time.
 */
export type TimelineStep =
  | { initialize: InitializeStep }
  | { sessionStart: SessionStartStep }
  | { userInputs: UserInputStep[] }
  | { llmResponse: LlmResponseStep[] }
  | { agentToolUse: AgentToolUseStep }
  | { agentEdits: AgentEditsStep }
  | { agentPlan: AgentPlanStep }
  | { agentPermissionRequest: AgentPermissionRequestStep }
  | { userCancelSession: boolean }
  | { assert: WebUIAssertStep }
  | { baseTimeDelta: number };

/**
 * Protocol initialization step.
 */
export interface InitializeStep {
  /** Protocol version (usually 1) */
  protocolVersion: number;

  /** Client capabilities */
  clientCapabilities?: {
    fs?: {
      readTextFile?: boolean;
      writeTextFile?: boolean;
    };
    terminal?: boolean;
  };
}

/**
 * Session start marker (boundary between historical and live events).
 */
export interface SessionStartStep {
  /** Session ID */
  sessionId: string;

  /** Expected PromptResponse for this session */
  expectedPromptResponse?: {
    sessionId: string;
    stopReason: string;
  };
}

/**
 * User input step (prompt sent to agent).
 */
export interface UserInputStep {
  /** Relative time in milliseconds from previous step */
  relativeTime: number;

  /** User's prompt text */
  input: string;

  /** Expected response for this prompt */
  expectedResponse?: {
    sessionId: string;
    stopReason: string;
  };
}

/**
 * LLM response step (text/thinking from agent).
 */
export type LlmResponseStep =
  | { assistant: AssistantMessageChunk[] }
  | { thinking: ThinkingChunk[] };

/**
 * Assistant message chunk (text content).
 */
export interface AssistantMessageChunk {
  /** Relative time in milliseconds */
  relativeTime: number;

  /** Text content */
  content: string;
}

/**
 * Thinking chunk (extended thinking block).
 */
export interface ThinkingChunk {
  /** Relative time in milliseconds */
  relativeTime: number;

  /** Thinking content */
  content: string;
}

/**
 * Agent tool use step (tool invocation with progress updates).
 */
export interface AgentToolUseStep {
  /** Tool name (e.g., "runCmd", "readTextFile") */
  toolName: string;

  /** Unique tool call ID */
  toolCallId: string;

  /** Raw input (as JSON) */
  rawInput: Record<string, unknown>;

  /** Parsed arguments */
  args: Record<string, unknown>;

  /** Progress updates */
  progress?: ProgressUpdate[];

  /** Tool execution details */
  toolExecution?: ToolExecution;

  /** Current status */
  status: 'in_progress' | 'completed' | 'failed';
}

/**
 * Progress update during tool execution.
 */
export interface ProgressUpdate {
  /** Relative time in milliseconds */
  relativeTime: number;

  /** Progress message */
  message: string;
}

/**
 * Tool execution with output events.
 */
export interface ToolExecution {
  /** Start time in milliseconds */
  startTimeMs: number;

  /** Output events */
  events: ToolExecutionEvent[];
}

/**
 * Tool execution event (stdout, stderr, or completion).
 */
export type ToolExecutionEvent =
  | { type: 'stdout'; timeMs: number; content: string }
  | { type: 'stderr'; timeMs: number; content: string }
  | { type: 'completion'; timeMs: number; exitCode: number };

/**
 * Agent file edit step.
 */
export interface AgentEditsStep {
  /** File path */
  path: string;

  /** Old text being replaced */
  oldText: string;

  /** New text */
  newText: string;

  /** Description of the edit */
  description: string;

  /** Lines added */
  linesAdded: number;

  /** Lines removed */
  linesRemoved: number;
}

/**
 * Agent plan step (structured plan with tasks).
 */
export interface AgentPlanStep {
  /** Plan entries */
  entries: PlanEntry[];
}

/**
 * A single entry in the agent's plan.
 */
export interface PlanEntry {
  /** Task content/description */
  content: string;

  /** Priority (high, medium, low) */
  priority: 'high' | 'medium' | 'low';

  /** Current status */
  status: 'pending' | 'in_progress' | 'completed' | 'failed';
}

/**
 * Agent permission request step.
 */
export interface AgentPermissionRequestStep {
  /** Session ID */
  sessionId: string;

  /** Permission options */
  options: PermissionOption[];

  /** Whether permission was granted */
  granted: boolean;
}

/**
 * A single permission option.
 */
export interface PermissionOption {
  /** Option ID */
  id: string;

  /** Display label */
  label: string;

  /** Permission kind */
  kind: 'allow_once' | 'allow_always' | 'deny';
}

/**
 * Validates that a parsed scenario has all required fields.
 */
export function validateScenario(scenario: unknown): scenario is ParsedScenario {
  if (typeof scenario !== 'object' || scenario === null) {
    return false;
  }

  const s = scenario as Partial<ParsedScenario>;

  // Required fields
  if (typeof s.name !== 'string' || !s.name) {
    return false;
  }

  if (!Array.isArray(s.timeline)) {
    return false;
  }

  // Optional fields have correct types
  if (s.description !== undefined && typeof s.description !== 'string') {
    return false;
  }

  if (s.tags !== undefined && !Array.isArray(s.tags)) {
    return false;
  }

  return true;
}

/**
 * Extracts the session ID from a scenario's sessionStart step.
 * Returns undefined if no sessionStart step is found.
 */
export function getScenarioSessionId(scenario: ParsedScenario): string | undefined {
  for (const step of scenario.timeline) {
    if ('sessionStart' in step) {
      return step.sessionStart.sessionId;
    }
  }
  return undefined;
}

/**
 * Filters timeline steps by type.
 */
export function filterTimelineSteps<T extends keyof TimelineStep>(
  scenario: ParsedScenario,
  stepType: T,
): Array<TimelineStep[T]> {
  return scenario.timeline
    .filter((step): step is TimelineStep & Record<T, unknown> => stepType in step)
    .map(step => step[stepType]);
}

// =============================================================================
// WebUI State Assertion Types
// =============================================================================

/**
 * Assertion step for validating WebUI state during scenario execution.
 *
 * Each field is optional — only specified fields are checked. This allows
 * scenarios to assert on exactly the state properties they care about.
 *
 * Used by the ScenarioRunner to validate LiveStore state at specific
 * points in a timeline, enabling declarative state-transition testing
 * without a browser.
 */
export interface WebUIAssertStep {
  /** Human-readable description of what this assertion checks */
  description?: string;

  /** Assert on a specific session's state */
  session?: SessionAssertion;

  /** Assert on a specific draft's state */
  draft?: DraftAssertion;

  /** Assert on the current focus state */
  focus?: FocusAssertion;

  /** Assert on the current footer shortcuts */
  footer?: FooterAssertion;
}

/**
 * Assertions about a session's current state.
 */
export interface SessionAssertion {
  /** Session ID to check */
  id: string;

  /** Expected session status (e.g. 'running', 'completed') */
  status?: string;

  /** Expected number of activity rows (max 3) */
  activityRowCount?: number;

  /**
   * Substrings that must appear in at least one formatted activity line.
   * Each entry is checked independently — all must match.
   */
  activityContains?: string[];

  /**
   * Substrings that must NOT appear in any formatted activity line.
   * Each entry is checked independently — none may match.
   */
  activityNotContains?: string[];
}

/**
 * Assertions about a draft's current state.
 */
export interface DraftAssertion {
  /** Draft ID to check */
  id: string;

  /** Expected save status */
  saveStatus?: 'unsaved' | 'saving' | 'saved' | 'error';

  /** Expected prompt text */
  prompt?: string;
}

/**
 * Assertions about the current UI focus state.
 */
export interface FocusAssertion {
  /** Expected focused element type */
  element?: 'draft-textarea' | 'session-card' | 'none';

  /** Expected focused draft ID (when element is 'draft-textarea') */
  draftId?: string;

  /** Expected focused session ID (when element is 'session-card') */
  sessionId?: string;
}

/**
 * Assertions about the footer shortcuts display.
 */
export interface FooterAssertion {
  /** Substring that must appear in the left footer shortcuts */
  leftContains?: string;

  /** Substring that must appear in the right footer shortcuts */
  rightContains?: string;
}
