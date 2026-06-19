/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  Session,
  SessionEvent,
  SubAgentEvent,
  DelegationEvent,
  OrchestrationEvent,
  ContextFilesEvent,
} from '../../api.js';

export type DraftSaveStatus = 'unsaved' | 'saving' | 'saved' | 'error';

export interface DraftSaveState {
  status: DraftSaveStatus;
  lastError?: string | null;
  // Internal tracking for request invalidation
  nextRequestId: number;
  inFlightRequestId?: number;
}

export interface FocusState {
  focusedElement: 'draft-textarea' | 'session-card' | 'modal' | 'none';
  focusedDraftId?: string;
  focusedSessionId?: string;
  focusedDraftAgentCount?: number;
  /**
   * Identifier of the modal currently holding focus (e.g.
   * `'session-details'`, `'launch-options'`). Set together with
   * `focusedElement === 'modal'` so the footer renderer can switch its
   * shortcut hints to the modal-specific set (`Esc Cancel • Tab Next`).
   */
  focusedModalId?: string;
}

export type ActivityRow =
  | { type: 'thinking'; text: string }
  | {
      type: 'tool';
      name: string;
      lastLine?: string;
      output?: string;
      status?: string;
    }
  | { type: 'file'; path: string; linesAdded: number; linesRemoved: number };

export interface LiveActivityState {
  rows: ActivityRow[];
  currentTool: string | null;
}

export interface SessionRecord {
  session: Session;
  activity: LiveActivityState;
}

export const ACTIVE_SESSION_STATUSES: Session['status'][] = [
  'running',
  'queued',
  'provisioning',
  'paused',
  'resuming',
  'stopping',
];

export const isActiveStatus = (status: Session['status']) =>
  ACTIVE_SESSION_STATUSES.includes(status);

const textDecoder = new TextDecoder();

const isByteArray = (value: unknown): value is number[] =>
  Array.isArray(value) && value.every(byte => Number.isInteger(byte) && byte >= 0 && byte <= 255);

const decodeTextField = (value: unknown): string => {
  if (typeof value === 'string') return value;
  if (isByteArray(value)) return textDecoder.decode(new Uint8Array(value));
  if (value === null || value === undefined) return '';
  return String(value);
};

const decodeOptionalTextField = (value: unknown): string | undefined => {
  if (value === null || value === undefined) return undefined;
  return decodeTextField(value);
};

const decodeJsonField = (value: unknown): unknown => {
  if (isByteArray(value)) {
    const text = decodeTextField(value);
    try {
      return JSON.parse(text) as unknown;
    } catch {
      return text;
    }
  }

  if (typeof value === 'string') {
    try {
      return JSON.parse(value) as unknown;
    } catch {
      return value;
    }
  }

  return value;
};

export const convertEventToActivityRow = (event: any): ActivityRow | null => {
  if (event.thought) {
    return { type: 'thinking', text: decodeTextField(event.thought) };
  }
  if (event.file_path) {
    return {
      type: 'file',
      path: decodeTextField(event.file_path),
      linesAdded: event.lines_added || 0,
      linesRemoved: event.lines_removed || 0,
    };
  }
  if (event.tool_name) {
    if (event.tool_output) {
      return {
        type: 'tool',
        name: decodeTextField(event.tool_name),
        output: decodeTextField(event.tool_output),
        status: event.tool_status,
      };
    }
    return { type: 'tool', name: decodeTextField(event.tool_name) };
  }
  return null;
};

export const formatActivityRow = (row: ActivityRow): string[] => {
  switch (row.type) {
    case 'thinking':
      return [`Thoughts: ${row.text}`];
    case 'tool':
      if (row.output) {
        return [`Tool usage: ${row.name}: ${row.output}`];
      }
      if (row.lastLine) {
        return [`Tool usage: ${row.name}`, `  ${row.lastLine}`];
      }
      return [`Tool usage: ${row.name}`];
    case 'file':
      return [`File edits: ${row.path} (+${row.linesAdded} -${row.linesRemoved})`];
  }
};

export const initialActivityFromRecentEvents = (
  recent: Array<SessionEvent | Record<string, unknown>> | undefined,
): LiveActivityState => {
  const rows: ActivityRow[] = (recent || [])
    .map(convertEventToActivityRow)
    .filter((row): row is ActivityRow => row !== null)
    .slice(-3);
  return { rows, currentTool: null };
};

/**
 * Pure function to apply a SessionEvent to the current LiveActivityState.
 *
 * This function encapsulates all activity row update logic including:
 * - Adding new rows for thinking, tool start, and file edit events
 * - In-place updates for last_line (no scrolling)
 * - In-place updates for tool_output (completion)
 * - Enforcing max 3 rows (oldest disappears when adding new rows)
 *
 * @param current - Current activity state
 * @param event - SSE event to apply
 * @returns New activity state after applying the event
 */
export const applyEventToActivity = (
  current: LiveActivityState,
  event: SessionEvent,
): LiveActivityState => {
  // Status events don't affect activity rows
  if (event.type === 'status') {
    return current;
  }

  const next: LiveActivityState = { ...current, rows: current.rows.slice() };

  if (event.type === 'thinking') {
    // Thinking event: add new row and scroll (keep last 3)
    next.rows = [
      ...current.rows,
      { type: 'thinking' as const, text: decodeTextField((event as any).thought) },
    ].slice(-3);
  } else if (
    event.type === 'tool_execution' &&
    !(event as any).tool_output &&
    !(event as any).last_line
  ) {
    // Tool start: add new row and scroll (keep last 3)
    next.rows = [
      ...current.rows,
      { type: 'tool' as const, name: decodeTextField((event as any).tool_name) },
    ].slice(-3);
    next.currentTool = decodeTextField((event as any).tool_name);
  } else if (event.type === 'tool_execution') {
    const lastLine = decodeOptionalTextField((event as any).last_line);
    const toolOutput = decodeOptionalTextField((event as any).tool_output);
    const toolStatus = decodeOptionalTextField((event as any).tool_status);

    if (lastLine !== undefined) {
      // last_line: update tool row in place (no scrolling)
      // Only update if we have a current tool being tracked
      if (current.currentTool) {
        next.rows = current.rows.map(row =>
          row.type === 'tool' && row.name === current.currentTool ? { ...row, lastLine } : row,
        );
      }
      // If no current tool, ignore the last_line event
    } else if (toolOutput !== undefined) {
      // tool_output: update tool row in place with output (no scrolling)
      if (current.currentTool) {
        next.rows = current.rows.map(row =>
          row.type === 'tool' && row.name === current.currentTool
            ? {
                type: 'tool',
                name: row.name,
                output: toolOutput,
                ...(toolStatus ? { status: toolStatus } : {}),
              }
            : row,
        );
        next.currentTool = null;
      }
    }
  } else if (event.type === 'file_edit') {
    // File edit: add new row and scroll (keep last 3)
    next.rows = [
      ...current.rows,
      {
        type: 'file' as const,
        path: decodeTextField((event as any).file_path),
        linesAdded: ((event as any).lines_added as number) || 0,
        linesRemoved: ((event as any).lines_removed as number) || 0,
      },
    ].slice(-3);
  } else if (event.type === 'sub_agent') {
    // Sub-agent lifecycle event: display inner event type with sub-agent context
    const e = event as SubAgentEvent;
    const innerType = e.innerEvent?.type ?? 'unknown';
    const label = `[Sub-agent ${decodeTextField(e.subAgentId)}] ${innerType}`;
    next.rows = [...current.rows, { type: 'tool' as const, name: label }].slice(-3);
  } else if (event.type === 'delegation') {
    // Delegation lifecycle event: display as thinking row
    const e = event as DelegationEvent;
    const kind = decodeTextField(e.kind);
    const description = decodeOptionalTextField(e.description);
    const label = `Delegation ${kind}: ${description ?? `${e.activeSubAgents}/${e.totalSubAgents} agents`}`;
    next.rows = [...current.rows, { type: 'thinking' as const, text: label }].slice(-3);
  } else if (event.type === 'orchestration') {
    // Orchestration event: display as thinking row
    const e = event as OrchestrationEvent;
    const kind = decodeTextField(e.kind);
    const description = decodeOptionalTextField(e.description);
    const label = `Orchestration ${kind}: ${description ?? ''}`;
    next.rows = [...current.rows, { type: 'thinking' as const, text: label }].slice(-3);
  } else if (event.type === 'context_files') {
    // Context files event: display as thinking row summarizing the change
    const e = event as ContextFilesEvent;
    const files = decodeJsonField(e.files);
    const changedFileCount = Array.isArray(files) ? files.length : 0;
    const label = `Context files ${decodeTextField(e.kind)}: ${changedFileCount} file(s), ${e.totalCount} total`;
    next.rows = [...current.rows, { type: 'thinking' as const, text: label }].slice(-3);
  }

  return next;
};
