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
  | { userCancelSession: boolean };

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
    .filter((step): step is { [K in T]: TimelineStep[K] } => stepType in step)
    .map(step => step[stepType]);
}
