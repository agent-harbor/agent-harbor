/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A task's status in the sidebar webview, and its Resume button.
 *
 * A stopped or interrupted task shows `Stopped` / `Interrupted` with a
 * `resumable` marker and a Resume button, never the failure status (operator
 * decision 2026-11-12, specs/Session-Activity-States.md § How an execution
 * ends, decision 5). The rules are the chat-sessions surface's
 * (`../session-state.ts`), so both VS Code surfaces say the same thing. The
 * button asks the extension to run `agentHarbor.chatSessions.resume` for the
 * task, the command the chat-session item's menu runs.
 */

import { Show } from 'solid-js';

import { presentTaskGroup, type SessionStateLike } from '../session-state.js';

/** How the webview shows one task's status. */
export interface WebviewTaskStatus {
  /** The status word or label shown. */
  text: string;
  /** The status the label stands for (`data-task-status`). */
  status: string;
  resumable: boolean;
}

/**
 * The webview's status for a task. `fallbackStatus` is the shared accordion
 * view model's status, shown for every task that is not dormant.
 */
export function webviewTaskStatus(
  taskId: string,
  sessions: readonly SessionStateLike[],
  fallbackStatus: string,
): WebviewTaskStatus {
  const presentation = presentTaskGroup({ taskId, sessions });
  if (presentation.stateLabel === undefined) {
    return { text: fallbackStatus, status: fallbackStatus, resumable: false };
  }
  return {
    text: presentation.stateLabel,
    status: presentation.status,
    resumable: presentation.resumable,
  };
}

/** The status text, its `resumable` marker and, when it applies, Resume. */
export function TaskStatusLabel(props: {
  taskId: string;
  status: WebviewTaskStatus;
  onResume: (taskId: string) => void;
  busy?: boolean;
}) {
  return (
    <span class="ah-task-status" data-task-status={props.status.status}>
      <span data-testid="task-status-text">{props.status.text}</span>
      <Show when={props.status.resumable}>
        <span class="ah-task-resumable" data-testid="task-status-resumable">
          resumable
        </span>
        <button
          class="ah-task-resume"
          type="button"
          data-testid="task-resume"
          title="Resume Session"
          aria-label={`Resume task ${props.taskId}`}
          disabled={props.busy === true}
          onClick={event => {
            event.stopPropagation();
            props.onResume(props.taskId);
          }}
        >
          Resume
        </button>
      </Show>
    </span>
  );
}
