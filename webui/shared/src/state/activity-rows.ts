/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { SessionEvent } from '../api.js';

// =============================================================================
// ToolKind - Canonical terminology for execution types
// =============================================================================

/**
 * Distinguishes between different types of tool/command executions.
 *
 * This type aligns with the canonical terminology defined in specs/Public/Glossary.md:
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
 * @see specs/Public/Glossary.md for canonical definitions
 */
export type ToolKind = 'ToolInvocation' | 'ShellExecution' | 'ProcessExecution';

/**
 * Tool names that are recognized as shell execution commands.
 *
 * These tool names indicate a ShellExecution (terminal/create) rather than
 * a standard LLM ToolInvocation.
 */
const SHELL_EXECUTION_TOOL_NAMES = new Set([
  'bash',
  'Bash',
  'shell',
  'terminal',
  'execute',
  'run',
  'command',
]);

/**
 * Derives the ToolKind from a SessionEvent.
 *
 * This function maps event types to their canonical ToolKind category:
 *
 * - `ToolInvocation`: Returned for `thinking`, `file_edit`, `file_read`, `plan`,
 *   and `tool_execution` events that are not shell commands.
 * - `ShellExecution`: Returned for `tool_execution` events where the tool_name
 *   indicates a shell command (bash, shell, terminal, etc.).
 * - `ProcessExecution`: Reserved for future command-trace shim events
 *   (`CommandStart`, `CommandChunk`, `CommandEnd`). Currently not emitted by
 *   the REST API.
 *
 * Returns `undefined` for events that don't represent tool/command executions
 * (e.g., `status`, `log`, `progress`, `user_input`, `turn_complete`, `error`).
 *
 * @param event - The session event to classify
 * @returns The ToolKind classification, or undefined if not applicable
 *
 * @see specs/Public/Glossary.md for canonical terminology
 */
export function deriveToolKind(event: SessionEvent): ToolKind | undefined {
  switch (event.type) {
    case 'thinking':
    case 'file_edit':
    case 'file_read':
    case 'plan':
    case 'diff':
      // These are all LLM-initiated tool invocations
      return 'ToolInvocation';

    case 'tool_execution': {
      // Determine if this is a shell execution or a tool invocation
      // based on the tool_name
      const toolName = event.tool_name ?? '';
      if (SHELL_EXECUTION_TOOL_NAMES.has(toolName)) {
        return 'ShellExecution';
      }
      // Default to ToolInvocation for other tool_execution events
      return 'ToolInvocation';
    }

    // Events that don't represent tool/command executions
    case 'status':
    case 'log':
    case 'progress':
    case 'user_input':
    case 'turn_complete':
    case 'error':
      return undefined;

    default:
      // Future-proofing: unknown event types return undefined
      return undefined;
  }
}

// =============================================================================
// ActivityRow - Compact summary lines for WebUI task list
// =============================================================================

/**
 * A compact, fixed-height line used in the WebUI task list.
 *
 * Activity rows are displayed in the active task card (three rows maximum).
 * This is **not** a full Activity Card; it is a summary line only.
 *
 * The optional `toolKind` field classifies the row according to canonical
 * terminology (see specs/Public/Glossary.md):
 * - `ToolInvocation`: LLM-initiated tool calls
 * - `ShellExecution`: Shell commands via terminal/create
 * - `ProcessExecution`: Command-trace shim processes (future)
 *
 * @see specs/Public/Glossary.md for Activity Row definition
 */
export type ActivityRow =
  | { kind: 'thinking'; text: string; toolKind?: ToolKind }
  | { kind: 'tool'; toolName: string; text: string; toolKind?: ToolKind }
  | { kind: 'tool-output'; toolName: string; text: string; toolKind?: ToolKind }
  | { kind: 'last-line'; toolName: string; text: string; toolKind?: ToolKind }
  | { kind: 'file-edit'; filePath: string; added?: number; removed?: number; toolKind?: ToolKind };

/**
 * Reduce activity rows to the last three visible rows based on incoming SSE events.
 * Implements PRD rules for activity area behavior.
 *
 * Each row is assigned an optional `toolKind` based on canonical terminology:
 * - `ToolInvocation`: LLM-initiated tool calls (thinking, file_edit, non-shell tool_execution)
 * - `ShellExecution`: Shell commands (bash, shell, terminal tool_execution)
 *
 * @see specs/Public/Glossary.md for canonical definitions
 */
/**
 * Helper to conditionally include toolKind in object spread.
 * This is needed because TypeScript's exactOptionalPropertyTypes mode requires
 * that optional properties are either present with a valid value or not present at all.
 * Using `{ toolKind }` when toolKind is undefined would violate this constraint.
 */
function spreadToolKind(
  toolKind: ToolKind | undefined,
): { toolKind: ToolKind } | Record<string, never> {
  return toolKind !== undefined ? { toolKind } : {};
}

export function reduceActivityRows(current: ActivityRow[], event: SessionEvent): ActivityRow[] {
  const next = current.slice(0, 3); // copy, cap handled at end
  const toolKind = deriveToolKind(event);
  const toolKindSpread = spreadToolKind(toolKind);

  switch (event.type) {
    case 'thinking': {
      // Append new thinking row (scroll up)
      const row: ActivityRow = { kind: 'thinking', text: event.thought, ...toolKindSpread };
      return cap3([...next, row]);
    }
    case 'tool_execution': {
      const toolName = event.tool_name ?? 'tool';
      if (event.last_line) {
        // Update the existing last tool row in place or create if absent, without scrolling
        const idx = findLastToolRowIndex(next, toolName);
        if (idx >= 0) {
          const updated = next.slice();
          updated[idx] = { kind: 'last-line', toolName, text: event.last_line, ...toolKindSpread };
          return updated;
        }
        // No existing tool row -> create a tool row without scrolling beyond 3
        if (next.length === 0)
          return [{ kind: 'last-line', toolName, text: event.last_line, ...toolKindSpread }];
        const updated = next.slice();
        updated[updated.length - 1] = {
          kind: 'last-line',
          toolName,
          text: event.last_line,
          ...toolKindSpread,
        };
        return updated;
      }
      if (event.tool_output || event.tool_status) {
        // Replace any existing last-line row for this tool with tool-output row
        const idx = findLastToolRowIndex(next, toolName);
        const text = event.tool_output ?? '';
        if (idx >= 0) {
          const updated = next.slice();
          updated[idx] = { kind: 'tool-output', toolName, text, ...toolKindSpread };
          return updated;
        }
        // Otherwise treat as a new row
        return cap3([...next, { kind: 'tool-output', toolName, text, ...toolKindSpread }]);
      }
      // Tool usage start: append a new tool row
      return cap3([
        ...next,
        { kind: 'tool', toolName, text: `Tool usage: ${toolName}`, ...toolKindSpread },
      ]);
    }
    case 'file_edit': {
      return cap3([
        ...next,
        {
          kind: 'file-edit',
          filePath: event.file_path,
          ...(event.lines_added !== undefined ? { added: event.lines_added } : {}),
          ...(event.lines_removed !== undefined ? { removed: event.lines_removed } : {}),
          ...toolKindSpread,
        },
      ]);
    }
    case 'log': {
      // Logs are not in the 3-line activity by PRD; ignore for rows
      return next;
    }
    case 'progress': {
      // Progress not shown in the 3 rows by PRD; ignore
      return next;
    }
    case 'status': {
      // Status reflected in header, not rows
      return next;
    }
    default:
      return next;
  }
}

export function applyEventSequence(events: SessionEvent[]): ActivityRow[] {
  return events.reduce<ActivityRow[]>((rows, e) => reduceActivityRows(rows, e), []);
}

function cap3(rows: ActivityRow[]): ActivityRow[] {
  if (rows.length <= 3) return rows;
  return rows.slice(rows.length - 3);
}

function findLastToolRowIndex(rows: ActivityRow[], toolName: string): number {
  for (let i = rows.length - 1; i >= 0; i--) {
    const r = rows[i]!;
    if (r.kind === 'tool' || r.kind === 'last-line' || r.kind === 'tool-output') {
      if (r.toolName === toolName) return i;
    }
  }
  return -1;
}
