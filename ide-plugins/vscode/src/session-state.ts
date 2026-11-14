/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// How the chat-sessions surface presents a task's status, and the resume
// action it offers. Kept free of the `vscode` module so the rules run under
// vitest without an editor; `chat-sessions.ts` maps the result onto the API.
//
// A `stopped` or `interrupted` session is dormant, not failed: its execution
// ended and the session did not, and it can be resumed. VS Code's
// `ChatSessionStatus` has no value for that, so such an item carries no status
// at all and says `Stopped` or `Interrupted` in its description and tooltip
// (operator decision 2026-11-12, specs/Session-Activity-States.md
// § How an execution ends, decision 5).

/** The parts of a daemon session this module reads. */
export interface SessionStateLike {
  id: string;
  status: string;
  /**
   * The explicit resumability a session record may carry, as the
   * `session.finished` event does (specs/Agent-Notification-Channel.md
   * § Event shape). When it is a boolean it decides; otherwise the status
   * does.
   */
  resumable?: unknown;
}

/** A task's sessions as the chat-sessions surface groups them. */
export interface TaskGroupLike {
  taskId: string;
  /** The status the group shows, the highest-priority status of its sessions. */
  status: string;
  /** The group's sessions, oldest first. */
  sessions: readonly SessionStateLike[];
}

/** The `ChatSessionStatus` values, by name, so this module stays editor-free. */
export type ChatStatusKind = 'completed' | 'failed' | 'in_progress' | 'needs_input';

export interface TaskGroupPresentation {
  /** The chat status to set, absent for a status the enum cannot express. */
  kind?: ChatStatusKind;
  /** `Stopped` or `Interrupted` for a dormant group, else absent. */
  stateLabel?: string;
  /** Whether the resume action applies to this group. */
  resumable: boolean;
  /** The session the resume action resumes, when `resumable`. */
  resumeSessionId?: string;
  description: string;
  tooltip?: string;
}

export type ResumeOutcome =
  | { resumed: true; sessionId: string }
  | { resumed: false; reason: string };

/** The one REST call the resume action makes (`ApiClient.resumeSession`). */
export interface ResumeClient {
  resumeSession(id: string): Promise<unknown>;
}

/** The command that resumes the session of a chat-session item. */
export const RESUME_COMMAND = 'agentHarbor.chatSessions.resume';

const DORMANT_LABELS: Readonly<Record<string, string>> = {
  stopped: 'Stopped',
  interrupted: 'Interrupted',
};

/**
 * Whether a status names a live execution, which a resume does not apply to.
 * Matches the statuses `chatStatusKind` maps to `in_progress`/`needs_input`.
 */
function isLiveStatus(status: string): boolean {
  const kind = chatStatusKind(status);
  return kind === 'in_progress' || kind === 'needs_input';
}

/**
 * The chat status for a daemon status. `stopped` and `interrupted` have none:
 * they are not failures, and the enum has no dormant value.
 */
export function chatStatusKind(status: string): ChatStatusKind | undefined {
  switch (status) {
    case 'completed':
      return 'completed';
    case 'failed':
    case 'cancelled':
      return 'failed';
    case 'running':
    case 'in_progress':
    case 'queued':
    case 'pending':
      return 'in_progress';
    case 'needs_input':
    case 'blocked':
    case 'waiting_for_input':
      return 'needs_input';
    default:
      return undefined;
  }
}

/** `Stopped` / `Interrupted` for a dormant status, else undefined. */
export function dormantStateLabel(status: string): string | undefined {
  return DORMANT_LABELS[status];
}

/**
 * Whether a session can be resumed: its explicit `resumable` flag when it
 * carries one, else exactly the dormant statuses `stopped` and `interrupted`.
 * A `failed`, `cancelled` or `completed` session is an outcome, not resumable.
 */
export function isSessionResumable(session: SessionStateLike): boolean {
  if (typeof session.resumable === 'boolean') {
    return session.resumable;
  }
  return dormantStateLabel(session.status) !== undefined;
}

/**
 * The session a group's resume action targets: the newest resumable session,
 * and none while any session of the group is still live (resuming next to a
 * running execution would start a second one).
 */
export function resumeTarget(group: TaskGroupLike): SessionStateLike | undefined {
  if (isLiveStatus(group.status) || group.sessions.some(session => isLiveStatus(session.status))) {
    return undefined;
  }
  return [...group.sessions].reverse().find(isSessionResumable);
}

/** The description, tooltip and chat status of a task group's item. */
export function presentTaskGroup(group: TaskGroupLike): TaskGroupPresentation {
  const kind = chatStatusKind(group.status);
  const stateLabel = dormantStateLabel(group.status);
  const target = resumeTarget(group);
  const count = `${group.sessions.length} session${group.sessions.length === 1 ? '' : 's'}`;
  const base = `${group.taskId} · ${count}`;
  const presentation: TaskGroupPresentation = {
    ...(kind !== undefined ? { kind } : {}),
    resumable: target !== undefined,
    ...(target !== undefined ? { resumeSessionId: target.id } : {}),
    description: stateLabel !== undefined ? `${stateLabel} · ${base}` : base,
  };
  if (stateLabel !== undefined) {
    presentation.stateLabel = stateLabel;
    presentation.tooltip =
      target !== undefined
        ? `${stateLabel} · resumable (Agent Harbor: Resume Session)\n${base}`
        : `${stateLabel}\n${base}`;
  }
  return presentation;
}

/**
 * Resume a task group's resumable session through `POST
 * /api/v1/sessions/{id}/resume`. A group with no resumable session is refused
 * without a request.
 */
export async function resumeTaskGroup(
  client: ResumeClient,
  group: TaskGroupLike,
): Promise<ResumeOutcome> {
  const target = resumeTarget(group);
  if (target === undefined) {
    const label = dormantStateLabel(group.status) ?? group.status;
    return {
      resumed: false,
      reason: `Agent Harbor task ${group.taskId} (${label}) is not resumable`,
    };
  }
  await client.resumeSession(target.id);
  return { resumed: true, sessionId: target.id };
}
