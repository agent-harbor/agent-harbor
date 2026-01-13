/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createMemo, createSignal } from 'solid-js';

import type { Session } from '../../../lib/api.js';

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

type LiveActivityState = {
  rows: ActivityRow[];
  currentTool: string | null;
};

const convertEventToRow = (event: any): ActivityRow | null => {
  if (event.thought) {
    return { type: 'thinking', text: event.thought };
  }
  if (event.file_path) {
    return {
      type: 'file',
      path: event.file_path,
      linesAdded: event.lines_added || 0,
      linesRemoved: event.lines_removed || 0,
    };
  }
  if (event.tool_name) {
    if (event.tool_output) {
      return {
        type: 'tool',
        name: event.tool_name,
        output: event.tool_output,
        status: event.tool_status,
      };
    }
    return { type: 'tool', name: event.tool_name };
  }
  return null;
};

const formatActivityRow = (row: ActivityRow): string[] => {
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

/**
 * Hook that provides live activity state for a session.
 * Note: In the LiveStore-based architecture, real-time updates come from LiveStore
 * subscriptions rather than direct SSE connections. This hook provides a simplified
 * interface for components that need activity display.
 */
export const useSessionLiveActivity = (session: () => Session) => {
  // Convert recent_events to initial rows if available
  const sessionData = session();
  const recentEvents = (sessionData as any).recent_events || [];
  const initialRows: ActivityRow[] = recentEvents
    .map(convertEventToRow)
    .filter((row: ActivityRow | null): row is ActivityRow => row !== null);

  const [liveActivityState, _setLiveActivityState] = createSignal<LiveActivityState>({
    rows: initialRows,
    currentTool: null,
  });
  const [sessionStatus, _setSessionStatus] = createSignal(session().status);

  const liveActivityLines = createMemo(() => {
    const activity = liveActivityState();
    const allLines = activity.rows.flatMap(formatActivityRow);
    const lastThree = allLines.slice(-3);

    while (lastThree.length < 3) {
      lastThree.unshift('');
    }

    return lastThree;
  });

  const canStop = createMemo(() =>
    ['running', 'queued', 'provisioning', 'paused'].includes(sessionStatus()),
  );
  const canCancel = createMemo(() =>
    ['queued', 'provisioning', 'running', 'paused'].includes(sessionStatus()),
  );

  // In the LiveStore architecture, session events are stored in the session_events table
  // and can be queried reactively. For now, we just show initial state.
  // TODO: Subscribe to LiveStore session events table for real-time updates

  return {
    sessionStatus,
    liveActivityLines,
    canStop,
    canCancel,
  };
};
