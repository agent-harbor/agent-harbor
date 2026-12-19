/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-5: Activity Card ViewModel
 *
 * Individual activity card state management for the activity timeline.
 * Manages type-specific content, expansion state, hero status, dimming,
 * elapsed time tracking, exit status, output size, and content copying.
 *
 * ## Canonical Terminology (M0 Foundation)
 *
 * This ViewModel uses canonical terminology from specs/Glossary.md:
 *
 * - **ActivityCardVM**: Full ViewModel for timeline cards, manages expansion, hero, dimmed state
 * - **ActivityRow** (in state/activity-rows.ts): Compact 3-line summary for task cards
 *
 * The `executionKind` field classifies cards according to canonical execution types:
 *
 * - **ToolInvocation**: LLM-initiated tool call (fs/read, fs/write, web.run)
 *   Maps to: thought, edited, read, deleted cards
 *   Code: SessionEvent::ToolUse / SessionEvent::ToolResult (core)
 *
 * - **ShellExecution**: Shell command via ACP terminal/create (may include pipeline)
 *   Maps to: ran cards with shell commands (bash, terminal, execute)
 *   Code: SessionEvent::SandboxCommandStarted / SandboxCommandCompleted (core)
 *
 * - **ProcessExecution**: Single OS process from command-trace shim
 *   Maps to: ran cards from trace events (augments parent ShellExecution)
 *   Code: SessionEvent::{CommandStart, CommandChunk, CommandEnd} (core)
 *
 * ## Bridge to ActivityRow
 *
 * Both `ActivityRow` (state/) and `ActivityCardVM` (viewmodel/) represent
 * session events, but serve different purposes:
 *
 * - `ActivityRow`: Compact summary line (3 max) in task card overview
 * - `ActivityCardVM`: Full card in the activity timeline with all state
 *
 * Both use `ToolKind` (ActivityRow) or `ExecutionKind` (ActivityCardVM) for
 * classification using the same canonical terminology.
 *
 * ## Architecture Pattern
 *
 * This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, animations, and visual effects.
 *
 * ## Key Principle
 *
 * ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * ## Usage
 *
 * ```typescript
 * const card = new ActivityCardVM({
 *   id: 'card-1',
 *   cardType: 'ran',
 *   timestamp: new Date(),
 *   content: {
 *     command: 'npm test',
 *     output: 'All tests passed',
 *     exitCode: 0,
 *     duration: 5000,
 *   },
 *   executionKind: 'ShellExecution',
 * });
 *
 * card.toggleExpanded();
 * card.updateElapsed(10000);
 * const text = card.copyContent();
 * ```
 *
 * @see specs/Glossary.md for canonical terminology definitions
 * @see state/activity-rows.ts for the compact ActivityRow implementation
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Distinguishes between different types of tool/command executions.
 *
 * This type aligns with the canonical terminology defined in specs/Glossary.md:
 *
 * - **ToolInvocation**: An LLM-initiated tool call (e.g., `fs/read`, `fs/write`, `web.run`).
 *   Code: `SessionEvent::ToolUse` / `SessionEvent::ToolResult` (core).
 *   UI: Typically READ, EDITED, DELETED, THOUGHT cards depending on tool.
 *
 * - **ShellExecution**: A shell command launched via ACP `terminal/create` (may include a pipeline).
 *   Code: `SessionEvent::SandboxCommandStarted` / `SandboxCommandCompleted` (core).
 *   UI: RAN card.
 *
 * - **ProcessExecution**: A single OS process captured by the command-trace shim.
 *   Code: `SessionEvent::{CommandStart, CommandChunk, CommandEnd}` (core).
 *   UI: Typically does not create its own card; it augments the parent Shell Execution.
 *
 * This mirrors `ToolKind` in `state/activity-rows.ts` for consistent terminology
 * across the compact ActivityRow and full ActivityCardVM representations.
 *
 * @see specs/Glossary.md for canonical definitions
 * @see state/activity-rows.ts for the ToolKind type
 */
export type ExecutionKind = 'ToolInvocation' | 'ShellExecution' | 'ProcessExecution';

/**
 * Types of activity cards in the timeline.
 *
 * Semantic enum - View layer maps to icons and styling.
 *
 * - thought: Agent thinking/reasoning (typically ToolInvocation)
 * - ran: Tool/command execution (ShellExecution or ProcessExecution)
 * - edited: File modifications (ToolInvocation)
 * - read: File reading (ToolInvocation)
 * - deleted: File deletion (ToolInvocation)
 * - completed: Task completion
 * - user: User instructions/messages
 *
 * @see ExecutionKind for the underlying execution classification
 */
export type ActivityCardType =
  | 'thought'
  | 'ran'
  | 'edited'
  | 'read'
  | 'deleted'
  | 'completed'
  | 'user'
  | 'plan'
  | 'sub-agent'
  | 'delegation'
  | 'orchestration'
  | 'llm-request'
  | 'agent-question'
  | 'anti-halting';

/**
 * Exit status for 'ran' type cards.
 *
 * Semantic enum - View layer determines colors (e.g., success=green, failure=red).
 *
 * - success: Command exited with code 0
 * - failure: Command exited with non-zero code
 * - null: Not applicable (non-ran cards or running)
 */
export type ExitStatus = 'success' | 'failure' | null;

/**
 * Output size metrics for commands that produce output.
 */
export interface OutputSize {
  /** Size in bytes */
  bytes: number;
  /** Estimated token count */
  tokens: number;
  /** Number of lines */
  lines: number;
}

// =============================================================================
// Content Type Interfaces
// =============================================================================

/**
 * Content for 'thought' type cards.
 *
 * Agent's thinking/reasoning displayed as markdown.
 */
export interface ThoughtContent {
  /** The thought text (may contain markdown) */
  text: string;
}

/**
 * Content for 'ran' type cards (command execution).
 *
 * Shows command, output, exit code, and duration.
 */
export interface RanContent {
  /** The command that was executed */
  command: string;
  /** Command output (stdout/stderr combined) */
  output: string;
  /** Exit code (0 = success, non-zero = failure) */
  exitCode: number;
  /** Execution duration in milliseconds */
  duration: number;
}

/**
 * A single file modification entry.
 */
export interface EditedFile {
  /** File path */
  path: string;
  /** Number of lines added */
  additions: number;
  /** Number of lines deleted */
  deletions: number;
}

/**
 * Content for 'edited' type cards (file modifications).
 *
 * Lists files that were modified with change counts.
 */
export interface EditedContent {
  /** List of modified files */
  files: EditedFile[];
}

/**
 * A single file read entry.
 */
export interface ReadFile {
  /** File path */
  path: string;
  /** Optional line range that was read */
  lineRange?: { start: number; end: number };
}

/**
 * Content for 'read' type cards.
 *
 * Lists files that were read.
 */
export interface ReadContent {
  /** List of files read */
  files: ReadFile[];
}

/**
 * A single file deletion entry.
 */
export interface DeletedFile {
  /** File path */
  path: string;
}

/**
 * Content for 'deleted' type cards.
 *
 * Lists files that were deleted.
 */
export interface DeletedContent {
  /** List of deleted files */
  files: DeletedFile[];
}

/**
 * Content for 'completed' type cards.
 *
 * Shows task completion summary.
 */
export interface CompletedContent {
  /** Summary of what was accomplished */
  summary: string;
  /** List of accomplishments */
  accomplishments: string[];
}

/**
 * Content for 'user' type cards.
 *
 * User's instructions/messages to the agent.
 */
export interface UserContent {
  /** User's message text */
  message: string;
  /** Whether the message has been confirmed by the server */
  isConfirmed: boolean;
}

/**
 * Status of a plan entry.
 *
 * Uses underscores to match the PlanCard component's expected values.
 * - pending: Task not yet started
 * - in_progress: Task currently being worked on
 * - completed: Task finished
 */
export type PlanEntryStatus = 'pending' | 'in_progress' | 'completed';

/** Priority level for a plan entry. */
export type PlanEntryPriority = 'high' | 'medium' | 'low';

/** A single entry in a plan / todo list. */
export interface PlanContentEntry {
  /** Description of the plan step */
  content: string;
  /** Current status of this step */
  status: PlanEntryStatus;
  /** Optional priority emphasis */
  priority?: PlanEntryPriority;
}

/**
 * Content for plan / todo list cards.
 */
export interface PlanContent {
  /** Ordered list of plan entries */
  entries: PlanContentEntry[];
  /** Whether this card represents an update to a previous plan */
  isUpdate?: boolean;
}

/**
 * Content for sub-agent lifecycle cards.
 */
export interface SubAgentContent {
  /** Sub-agent identifier */
  subAgentId: string;
  /** Lifecycle kind */
  kind: 'spawned' | 'progress' | 'completed' | 'failed' | 'report_received';
  /** Task description if available */
  task?: string;
  /** Message if available */
  message?: string;
}

/**
 * Content for delegation lifecycle cards.
 */
export interface DelegationContent {
  /** Delegation lifecycle kind */
  kind: 'started' | 'step' | 'completed';
  /** Description of the delegation step */
  description?: string;
  /** Number of active sub-agents */
  activeSubAgents: number;
  /** Total sub-agents in the delegation */
  totalSubAgents: number;
}

/**
 * Content for orchestration cards.
 */
export interface OrchestrationContent {
  /** Orchestration event kind */
  kind: 'milestone_updated' | 'session_orchestrated' | 'review_requested';
  /** Target session if applicable */
  targetSessionId?: string;
  /** Description of the orchestration event */
  description?: string;
}

/**
 * Content for LLM request activity cards.
 */
export interface LlmRequestContent {
  model: string;
  inputTokens: number;
  outputTokens: number;
  hasToolCalls: boolean;
  responseSummary: string;
}

/**
 * Content for anti-halting intervention cards.
 */
export interface AntiHaltingContent {
  eventKind: string;
  classification: string;
  confidencePct?: number;
  diagnosticLevel?: string;
  command?: string;
  commandId?: string;
  pid?: number;
  summary: string;
  recoveryAction?: string;
  feedback?: string;
  ptyAttachable: boolean;
}

/**
 * Union type for all card content types.
 */
export type CardContent =
  | ThoughtContent
  | RanContent
  | EditedContent
  | ReadContent
  | DeletedContent
  | CompletedContent
  | UserContent
  | PlanContent
  | SubAgentContent
  | DelegationContent
  | OrchestrationContent
  | LlmRequestContent
  | AntiHaltingContent;

// =============================================================================
// Configuration
// =============================================================================

/**
 * Configuration for creating an ActivityCardVM.
 *
 * @see ExecutionKind for the executionKind classification
 * @see specs/Glossary.md for canonical terminology
 */
export interface ActivityCardConfig {
  /** Unique card identifier */
  id: string;
  /** Type of activity this card represents */
  cardType: ActivityCardType;
  /** When the activity occurred */
  timestamp: Date;
  /** Type-specific content */
  content: CardContent;
  /**
   * Canonical execution classification.
   *
   * Classifies the activity according to canonical terminology:
   * - ToolInvocation: LLM-initiated tool call (thought, edited, read, deleted)
   * - ShellExecution: Shell command via terminal/create (ran with bash/shell)
   * - ProcessExecution: Command-trace shim process (augments parent)
   *
   * @see ExecutionKind
   * @see state/activity-rows.ts ToolKind for the ActivityRow equivalent
   */
  executionKind?: ExecutionKind;
  /** Whether the card is initially expanded (default: false) */
  isExpanded?: boolean;
  /** Whether this is the currently active card (default: false) */
  isHero?: boolean;
  /** Whether the card is dimmed (after fork point) (default: false) */
  isDimmed?: boolean;
  /** Output size metrics for commands (default: null) */
  outputSize?: OutputSize | null;
}

// =============================================================================
// Type Guards
// =============================================================================

export function isAntiHaltingContent(content: CardContent): content is AntiHaltingContent {
  return 'eventKind' in content && 'classification' in content && 'ptyAttachable' in content;
}

/**
 * Type guard for ThoughtContent.
 *
 * ThoughtContent has `text` property, no `command` or `files`.
 */
export function isThoughtContent(content: CardContent): content is ThoughtContent {
  return 'text' in content && !('command' in content) && !('files' in content);
}

/**
 * Type guard for RanContent.
 *
 * RanContent has `command`, `output`, `exitCode`, `duration`.
 */
export function isRanContent(content: CardContent): content is RanContent {
  return 'command' in content && 'exitCode' in content;
}

/**
 * Type guard for EditedContent.
 *
 * EditedContent has `files` array where each file has `additions` property.
 */
export function isEditedContent(content: CardContent): content is EditedContent {
  if (!('files' in content) || !Array.isArray(content.files)) {
    return false;
  }
  // Empty files array is valid for EditedContent
  if (content.files.length === 0) {
    return true;
  }
  // EditedContent files have 'additions' property
  const first = content.files[0] as unknown as Record<string, unknown>;
  return 'additions' in first;
}

/**
 * Type guard for ReadContent.
 *
 * ReadContent has `files` array where each file has `path` and optional `lineRange`.
 * Distinguished from EditedContent (no `additions`) and DeletedContent (may have `lineRange`).
 *
 * Note: When files have only `path`, this is ambiguous with DeletedContent.
 * The ViewModel uses cardType to disambiguate at runtime.
 */
export function isReadContent(content: CardContent): content is ReadContent {
  if (!('files' in content) || !Array.isArray(content.files)) {
    return false;
  }
  // Empty files array is valid for ReadContent
  if (content.files.length === 0) {
    return true;
  }
  const first = content.files[0] as unknown as Record<string, unknown>;
  // ReadContent files have 'path' and may have 'lineRange', but no 'additions' or 'deletions'
  if ('additions' in first || 'deletions' in first) {
    return false;
  }
  // If it has lineRange, it's definitely ReadContent
  if ('lineRange' in first) {
    return true;
  }
  // If it only has 'path', we allow it as ReadContent (ambiguous with DeletedContent,
  // but the ViewModel checks cardType first)
  return 'path' in first;
}

/**
 * Type guard for DeletedContent.
 *
 * DeletedContent has `files` array where each file has only `path`.
 *
 * Note: This is ambiguous with ReadContent when files have no lineRange.
 * The ViewModel uses cardType to disambiguate at runtime.
 */
export function isDeletedContent(content: CardContent): content is DeletedContent {
  if (!('files' in content) || !Array.isArray(content.files)) {
    return false;
  }
  // Empty files array could be DeletedContent
  if (content.files.length === 0) {
    return true;
  }
  const first = content.files[0] as unknown as Record<string, unknown>;
  // DeletedContent files have only 'path', no 'additions', 'deletions', or 'lineRange'
  if ('additions' in first || 'deletions' in first || 'lineRange' in first) {
    return false;
  }
  return 'path' in first;
}

/**
 * Type guard for CompletedContent.
 */
export function isCompletedContent(content: CardContent): content is CompletedContent {
  return 'summary' in content && 'accomplishments' in content;
}

/**
 * Type guard for UserContent.
 */
export function isUserContent(content: CardContent): content is UserContent {
  return 'message' in content && 'isConfirmed' in content;
}

/**
 * Type guard for PlanContent.
 */
export function isPlanContent(content: CardContent): content is PlanContent {
  return 'entries' in content && Array.isArray((content as PlanContent).entries);
}

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Determines exit status from exit code.
 *
 * @param exitCode - The command's exit code (or null if not applicable)
 * @returns 'success' for 0, 'failure' for non-zero, null for null input
 */
export function determineExitStatus(exitCode: number | null): ExitStatus {
  if (exitCode === null) {
    return null;
  }
  return exitCode === 0 ? 'success' : 'failure';
}

/**
 * Extracts copyable text from card content.
 *
 * For each card type, returns the most useful text representation:
 * - thought: the thought text
 * - ran: command and output
 * - edited: list of file paths with changes
 * - read: list of file paths with line ranges
 * - deleted: list of deleted file paths
 * - completed: summary and accomplishments
 * - user: the user's message
 *
 * @param cardType - Type of the card
 * @param content - Card content
 * @returns Copyable text representation
 */
export function extractCopyableText(cardType: ActivityCardType, content: CardContent): string {
  switch (cardType) {
    case 'thought': {
      const thoughtContent = content as ThoughtContent;
      return thoughtContent.text;
    }

    case 'ran': {
      const ranContent = content as RanContent;
      const lines: string[] = [];
      lines.push(`$ ${ranContent.command}`);
      if (ranContent.output) {
        lines.push(ranContent.output);
      }
      // A string, so a large exit code (a Windows NTSTATUS) keeps its digits ungrouped.
      const exitCode = String(ranContent.exitCode);
      lines.push(
        format(
          t({ comment: 'exitCode: the exit code of a shell command' })`Exit code: ${exitCode}`,
        ),
      );
      return lines.join('\n');
    }

    case 'edited': {
      const editedContent = content as EditedContent;
      if (editedContent.files.length === 0) {
        return format(t`No files edited`);
      }
      return editedContent.files.map(f => `${f.path} (+${f.additions} -${f.deletions})`).join('\n');
    }

    case 'read': {
      const readContent = content as ReadContent;
      if (readContent.files.length === 0) {
        return format(t`No files read`);
      }
      return readContent.files
        .map(f => {
          if (f.lineRange) {
            return `${f.path}:${f.lineRange.start}-${f.lineRange.end}`;
          }
          return f.path;
        })
        .join('\n');
    }

    case 'deleted': {
      const deletedContent = content as DeletedContent;
      if (deletedContent.files.length === 0) {
        return format(t`No files deleted`);
      }
      return deletedContent.files.map(f => f.path).join('\n');
    }

    case 'completed': {
      const completedContent = content as CompletedContent;
      const lines: string[] = [];
      lines.push(completedContent.summary);
      if (completedContent.accomplishments.length > 0) {
        lines.push('');
        lines.push(format(t`Accomplishments:`));
        for (const acc of completedContent.accomplishments) {
          lines.push(`- ${acc}`);
        }
      }
      return lines.join('\n');
    }

    case 'user': {
      const userContent = content as UserContent;
      return userContent.message;
    }

    case 'plan': {
      const planContent = content as PlanContent;
      return planContent.entries.map(e => `[${e.status}] ${e.content}`).join('\n');
    }

    case 'sub-agent': {
      const c = content as SubAgentContent;
      const kind = c.kind;
      const detail = c.task ?? c.message ?? c.subAgentId;
      return format(
        t({
          comment:
            'kind: the lifecycle event key (spawned, progress, completed, failed, report_received); detail: the sub-agent task, message or id',
        })`Sub-agent ${kind}: ${detail}`,
      );
    }

    case 'delegation': {
      const c = content as DelegationContent;
      const kind = c.kind;
      let detail = c.description;
      if (detail === undefined) {
        const active = c.activeSubAgents;
        const count = c.totalSubAgents;
        detail = format(
          tn(
            '{$active}/{$count} agents',
            '{$active}/{$count} agents',
            { count, active },
            {
              comment: 'active: sub-agents running now; count: sub-agents in the delegation',
            },
          ),
        );
      }
      return format(
        t({
          comment:
            'kind: the delegation event key (started, step, completed); detail: its description or the sub-agent counts',
        })`Delegation ${kind}: ${detail}`,
      );
    }

    case 'orchestration': {
      const c = content as OrchestrationContent;
      const kind = c.kind;
      const description = c.description ?? '';
      return format(
        t({
          comment:
            'kind: the orchestration event key (milestone_updated, session_orchestrated, review_requested); description: its description, possibly empty',
        })`Orchestration ${kind}: ${description}`,
      );
    }
    case 'anti-halting': {
      const c = content as AntiHaltingContent;
      const lines = [c.summary];
      if (c.command) lines.unshift(`$ ${c.command}`);
      if (c.recoveryAction) lines.push(`Action: ${c.recoveryAction}`);
      if (c.feedback) lines.push(c.feedback);
      return lines.join('\n');
    }
    default:
      return JSON.stringify(content, null, 2);
  }
}

/**
 * Calculates output size metrics from a string.
 *
 * @param output - The output string
 * @returns OutputSize metrics
 */
export function calculateOutputSize(output: string): OutputSize {
  const bytes = new TextEncoder().encode(output).length;
  // Rough token estimate: ~4 characters per token
  const tokens = Math.ceil(output.length / 4);
  // Count lines (split by newline, minimum 1 if non-empty)
  const lines = output ? output.split('\n').length : 0;

  return { bytes, tokens, lines };
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for individual Activity Cards.
 *
 * Manages state for a single activity card in the timeline:
 * - Card identity (id, type, timestamp, executionKind)
 * - Expansion state (collapsed/expanded)
 * - Hero state (currently active card)
 * - Dimmed state (after fork point)
 * - Elapsed time (for active/running cards)
 * - Exit status (for 'ran' type cards)
 * - Output size metrics
 * - Content copying
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values (colors, CSS classes). The View layer handles
 * all visual mapping.
 *
 * @see ExecutionKind for canonical execution classification
 * @see specs/Glossary.md for terminology definitions
 */
export class ActivityCardVM {
  private readonly _id: string;
  private readonly _cardType: ActivityCardType;
  private readonly _timestamp: Date;
  private readonly _content: CardContent;
  private readonly _executionKind: ExecutionKind | undefined;

  private _isExpanded: boolean;
  private _isHero: boolean;
  private _isDimmed: boolean;
  private _elapsedTime: number | null;
  private _outputSize: OutputSize | null;

  /**
   * Creates a new ActivityCardVM instance.
   *
   * @param config - Configuration for the activity card
   */
  constructor(config: ActivityCardConfig) {
    this._id = config.id;
    this._cardType = config.cardType;
    this._timestamp = config.timestamp;
    this._content = config.content;
    this._executionKind = config.executionKind;

    this._isExpanded = config.isExpanded ?? false;
    this._isHero = config.isHero ?? false;
    this._isDimmed = config.isDimmed ?? false;
    this._elapsedTime = null;
    this._outputSize = config.outputSize ?? null;

    // Auto-calculate output size for 'ran' type cards if not provided
    if (this._outputSize === null && this._cardType === 'ran' && isRanContent(this._content)) {
      this._outputSize = calculateOutputSize(this._content.output);
    }
  }

  // ---------------------------------------------------------------------------
  // Identity Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the unique card identifier.
   */
  get id(): string {
    return this._id;
  }

  /**
   * Gets the card type.
   */
  get cardType(): ActivityCardType {
    return this._cardType;
  }

  /**
   * Gets the timestamp when the activity occurred.
   */
  get timestamp(): Date {
    return this._timestamp;
  }

  /**
   * Gets the card content.
   */
  get content(): CardContent {
    return this._content;
  }

  /**
   * Gets the execution kind classification.
   *
   * This classifies the activity according to canonical terminology:
   * - ToolInvocation: LLM-initiated tool call (thought, edited, read, deleted)
   * - ShellExecution: Shell command via terminal/create (ran with bash/shell)
   * - ProcessExecution: Command-trace shim process (augments parent)
   *
   * Returns undefined if not explicitly set (e.g., for user or completed cards).
   *
   * @see ExecutionKind
   * @see specs/Glossary.md for canonical definitions
   */
  get executionKind(): ExecutionKind | undefined {
    return this._executionKind;
  }

  /**
   * Returns true if this is a ToolInvocation (LLM-initiated tool call).
   */
  get isToolInvocation(): boolean {
    return this._executionKind === 'ToolInvocation';
  }

  /**
   * Returns true if this is a ShellExecution (terminal/create command).
   */
  get isShellExecution(): boolean {
    return this._executionKind === 'ShellExecution';
  }

  /**
   * Returns true if this is a ProcessExecution (command-trace shim process).
   */
  get isProcessExecution(): boolean {
    return this._executionKind === 'ProcessExecution';
  }

  // ---------------------------------------------------------------------------
  // Expansion State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the card is expanded.
   */
  get isExpanded(): boolean {
    return this._isExpanded;
  }

  /**
   * Sets the expanded state.
   *
   * @param expanded - Whether the card should be expanded
   */
  setExpanded(expanded: boolean): void {
    this._isExpanded = expanded;
  }

  /**
   * Toggles the expanded state.
   */
  toggleExpanded(): void {
    this._isExpanded = !this._isExpanded;
  }

  /**
   * Expands the card.
   */
  expand(): void {
    this._isExpanded = true;
  }

  /**
   * Collapses the card.
   */
  collapse(): void {
    this._isExpanded = false;
  }

  // ---------------------------------------------------------------------------
  // Hero State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether this is the hero (currently active) card.
   */
  get isHero(): boolean {
    return this._isHero;
  }

  /**
   * Sets the hero state.
   *
   * @param hero - Whether this card is the hero card
   */
  setHero(hero: boolean): void {
    this._isHero = hero;
  }

  // ---------------------------------------------------------------------------
  // Dimmed State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the card is dimmed (after fork point).
   */
  get isDimmed(): boolean {
    return this._isDimmed;
  }

  /**
   * Sets the dimmed state.
   *
   * @param dimmed - Whether the card should be dimmed
   */
  setDimmed(dimmed: boolean): void {
    this._isDimmed = dimmed;
  }

  // ---------------------------------------------------------------------------
  // Elapsed Time
  // ---------------------------------------------------------------------------

  /**
   * Gets the elapsed time in milliseconds.
   *
   * Used for active/running cards to show how long they've been running.
   * Returns null for non-active cards or completed actions.
   */
  get elapsedTime(): number | null {
    return this._elapsedTime;
  }

  /**
   * Gets whether elapsed time is being tracked.
   */
  get hasElapsedTime(): boolean {
    return this._elapsedTime !== null;
  }

  /**
   * Updates the elapsed time.
   *
   * Typically called by a timer/interval when this is the hero card.
   *
   * @param elapsedMs - Elapsed time in milliseconds
   */
  updateElapsed(elapsedMs: number): void {
    this._elapsedTime = elapsedMs;
  }

  /**
   * Clears the elapsed time.
   *
   * Called when the card is no longer active.
   */
  clearElapsed(): void {
    this._elapsedTime = null;
  }

  /**
   * Starts tracking elapsed time from a reference point.
   *
   * Sets elapsed time to the difference between now and the timestamp.
   *
   * @param now - Current time (defaults to Date.now())
   */
  startElapsedTracking(now: number = Date.now()): void {
    this._elapsedTime = now - this._timestamp.getTime();
  }

  // ---------------------------------------------------------------------------
  // Exit Status
  // ---------------------------------------------------------------------------

  /**
   * Gets the exit status for 'ran' type cards.
   *
   * Returns 'success' for exit code 0, 'failure' for non-zero.
   * Returns null for non-ran card types.
   */
  get exitStatus(): ExitStatus {
    if (this._cardType !== 'ran' || !isRanContent(this._content)) {
      return null;
    }
    return determineExitStatus(this._content.exitCode);
  }

  /**
   * Gets whether this card represents a successful action.
   *
   * Only applicable to 'ran' type cards.
   */
  get isSuccess(): boolean {
    return this.exitStatus === 'success';
  }

  /**
   * Gets whether this card represents a failed action.
   *
   * Only applicable to 'ran' type cards.
   */
  get isFailure(): boolean {
    return this.exitStatus === 'failure';
  }

  // ---------------------------------------------------------------------------
  // Output Size
  // ---------------------------------------------------------------------------

  /**
   * Gets the output size metrics.
   *
   * Primarily used for 'ran' type cards to show output statistics.
   * Returns null if not applicable or not set.
   */
  get outputSize(): OutputSize | null {
    return this._outputSize;
  }

  /**
   * Sets the output size metrics.
   *
   * @param size - Output size metrics or null
   */
  setOutputSize(size: OutputSize | null): void {
    this._outputSize = size;
  }

  /**
   * Gets whether output size metrics are available.
   */
  get hasOutputSize(): boolean {
    return this._outputSize !== null;
  }

  // ---------------------------------------------------------------------------
  // Content Access
  // ---------------------------------------------------------------------------

  /**
   * Gets the content as ThoughtContent (if applicable).
   */
  get thoughtContent(): ThoughtContent | null {
    if (this._cardType === 'thought' && isThoughtContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as RanContent (if applicable).
   */
  get ranContent(): RanContent | null {
    if (this._cardType === 'ran' && isRanContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as EditedContent (if applicable).
   */
  get editedContent(): EditedContent | null {
    if (this._cardType === 'edited' && isEditedContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as ReadContent (if applicable).
   */
  get readContent(): ReadContent | null {
    if (this._cardType === 'read' && isReadContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as DeletedContent (if applicable).
   */
  get deletedContent(): DeletedContent | null {
    if (this._cardType === 'deleted' && isDeletedContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as CompletedContent (if applicable).
   */
  get completedContent(): CompletedContent | null {
    if (this._cardType === 'completed' && isCompletedContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as UserContent (if applicable).
   */
  get userContent(): UserContent | null {
    if (this._cardType === 'user' && isUserContent(this._content)) {
      return this._content;
    }
    return null;
  }

  /**
   * Gets the content as PlanContent (if applicable).
   */
  get planContent(): PlanContent | null {
    if (this._cardType === 'plan' && isPlanContent(this._content)) {
      return this._content;
    }
    return null;
  }

  // ---------------------------------------------------------------------------
  // Content Copying
  // ---------------------------------------------------------------------------

  /**
   * Extracts copyable text from the card content.
   *
   * Returns a text representation suitable for copying to clipboard.
   * The format varies by card type:
   * - thought: the thought text
   * - ran: command + output + exit code
   * - edited: file paths with change counts
   * - read: file paths with line ranges
   * - deleted: file paths
   * - completed: summary + accomplishments
   * - user: the message
   *
   * @returns Text content for copying
   */
  copyContent(): string {
    return extractCopyableText(this._cardType, this._content);
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets the total additions for 'edited' type cards.
   */
  get totalAdditions(): number {
    const edited = this.editedContent;
    if (!edited) return 0;
    return edited.files.reduce((sum, f) => sum + f.additions, 0);
  }

  /**
   * Gets the total deletions for 'edited' type cards.
   */
  get totalDeletions(): number {
    const edited = this.editedContent;
    if (!edited) return 0;
    return edited.files.reduce((sum, f) => sum + f.deletions, 0);
  }

  /**
   * Gets the file count for file-related card types.
   */
  get fileCount(): number {
    const edited = this.editedContent;
    if (edited) return edited.files.length;

    const read = this.readContent;
    if (read) return read.files.length;

    const deleted = this.deletedContent;
    if (deleted) return deleted.files.length;

    return 0;
  }

  /**
   * Gets the command for 'ran' type cards.
   */
  get command(): string | null {
    const ran = this.ranContent;
    return ran?.command ?? null;
  }

  /**
   * Gets the exit code for 'ran' type cards.
   */
  get exitCode(): number | null {
    const ran = this.ranContent;
    return ran?.exitCode ?? null;
  }

  /**
   * Gets the duration for 'ran' type cards.
   */
  get duration(): number | null {
    const ran = this.ranContent;
    return ran?.duration ?? null;
  }

  /**
   * Gets the accomplishment count for 'completed' type cards.
   */
  get accomplishmentCount(): number {
    const completed = this.completedContent;
    return completed?.accomplishments.length ?? 0;
  }

  /**
   * Gets whether a user message is confirmed for 'user' type cards.
   */
  get isMessageConfirmed(): boolean {
    const user = this.userContent;
    return user?.isConfirmed ?? false;
  }

  /**
   * Summary text for the card (useful for display).
   *
   * Returns a brief description based on card type.
   */
  get summary(): string {
    switch (this._cardType) {
      case 'thought':
        return format(t`Thinking...`);

      case 'ran': {
        const ran = this.ranContent;
        if (ran) {
          return ran.command;
        }
        return format(t`Running command`);
      }

      case 'edited': {
        const count = this.fileCount;
        return format(tn('Edited {$count} file', 'Edited {$count} files', { count }));
      }

      case 'read': {
        const count = this.fileCount;
        return format(
          tn('Read {$count} file', 'Read {$count} files', { count }, { ctx: 'past tense' }),
        );
      }

      case 'deleted': {
        const count = this.fileCount;
        return format(tn('Deleted {$count} file', 'Deleted {$count} files', { count }));
      }

      case 'completed': {
        const completed = this.completedContent;
        return completed?.summary ?? format(t`Task completed`);
      }

      case 'user':
        return format(t`User message`);

      case 'plan': {
        if (isPlanContent(this._content)) {
          const count = this._content.entries.length;
          const isUpdate = this._content.isUpdate ?? false;
          if (isUpdate) {
            return format(
              tn('Plan updated ({$count} item)', 'Plan updated ({$count} items)', { count }),
            );
          }
          return format(tn('Agent plan ({$count} item)', 'Agent plan ({$count} items)', { count }));
        }
        return format(t`Agent plan`);
      }

      default:
        return format(t({ ctx: 'activity card' })`Activity`);
    }
  }
}
