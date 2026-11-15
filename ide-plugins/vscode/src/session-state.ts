/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// How the VS Code surfaces (chat sessions and the sidebar webview) present a
// task's status, and the resume action they offer. Kept free of the `vscode`
// module so the rules run under vitest without an editor; `chat-sessions.ts`
// and the webview map the result onto their own UI.
//
// A `stopped` or `interrupted` session is dormant, not failed: its execution
// ended and the session did not, and it can be resumed. VS Code's
// `ChatSessionStatus` has no value for that, so such an item carries no status
// at all and says `Stopped` or `Interrupted` in its description and tooltip
// (operator decision 2026-11-12, specs/Session-Activity-States.md
// § How an execution ends, decision 5).
//
// The same rules exist in the Emacs sidebar, the Neovim panel and its Vim 9
// fallback; keep the four in step:
//   1. Sessions are ordered newest first by their start time (`startedAt`,
//      else `createdAt`), ties broken by id. The order a server lists them in
//      means nothing: `GET /tasks/{id}/sessions` builds it from a hash map.
//   2. A session is resumable when its explicit `resumable` boolean says so,
//      otherwise exactly when it is `stopped` or `interrupted`.
//   3. A task's resume target is its newest resumable session, and there is
//      none while any session of the task is live (`LIVE_STATUSES`).
//   4. A task with a resume target shows that session's status, so
//      `resumable` never stands beside a failure. Otherwise it shows its most
//      urgent status (input needed, then running, then queued), and among
//      settled statuses the newest session's.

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
  startedAt?: unknown;
  started_at?: unknown;
  createdAt?: unknown;
  created_at?: unknown;
}

/** A task's sessions, in any order. */
export interface TaskGroupLike {
  taskId: string;
  sessions: readonly SessionStateLike[];
}

/** The `ChatSessionStatus` values, by name, so this module stays editor-free. */
export type ChatStatusKind = 'completed' | 'failed' | 'in_progress' | 'needs_input';

/** The shape of `vscode.ChatSessionStatus`, so it can be passed in. */
export interface ChatStatusEnum<T> {
  Completed: T;
  Failed: T;
  InProgress: T;
  NeedsInput: T;
}

export interface TaskGroupPresentation {
  /** The status the task shows, by rule 4. */
  status: string;
  /** The chat status to set, absent for a status the enum cannot express. */
  kind?: ChatStatusKind;
  /** `Stopped` / `Interrupted` for a dormant task, else absent. */
  stateLabel?: string;
  /** Whether the resume action applies to this task. */
  resumable: boolean;
  /** The session the resume action resumes, when `resumable`. */
  resumeSessionId?: string;
  description: string;
  tooltip?: string;
}

export type ResumeOutcome =
  | { resumed: true; sessionId: string; confirmed: boolean }
  | { resumed: false; reason: string };

/** The one REST call the resume action makes (`ApiClient.resumeSession`). */
export interface ResumeClient {
  resumeSession(id: string): Promise<unknown>;
}

/** The command that resumes the session of a task. */
export const RESUME_COMMAND = 'agentHarbor.chatSessions.resume';

/** The URI scheme of the chat-session items' resources. */
export const CHAT_SESSION_SCHEME = 'agent-harbor-chat';

/**
 * How long the resume action waits for the daemon. `POST .../resume` answers
 * only once the session is forked and launched, which takes far longer than
 * an ordinary request. Past this the action stops waiting and says the
 * server may not have finished it: the daemon runs the resume inside the
 * request, so a client that stops waiting may stop it partway.
 */
export const RESUME_TIMEOUT_MS = 90_000;

const DORMANT_LABELS: Readonly<Record<string, string>> = {
  stopped: 'Stopped',
  interrupted: 'Interrupted',
};

/**
 * A paused or pausing session is dormant on the server
 * (`SessionStatus::liveness`), so it is no `ChatSessionStatus` either; the
 * description names it instead. It still blocks a sibling's resume
 * (`LIVE_STATUSES`), and the resume action does not apply to it.
 */
const PAUSE_LABELS: Readonly<Record<string, string>> = {
  paused: 'Paused',
  pausing: 'Pausing',
};

/**
 * Every status of an execution that has not settled: one still starting,
 * running, waiting or changing state. A resume beside one would start a
 * second execution. `SessionStatus` (crates/ah-rest-api-contract) plus the
 * task-level and chat-level spellings the surfaces also see.
 */
export const LIVE_STATUSES: ReadonlySet<string> = new Set([
  'queued',
  'pending',
  'provisioning',
  'running',
  'in_progress',
  'pausing',
  'paused',
  'resuming',
  'stopping',
  'needs_input',
  'waiting_for_input',
  'blocked',
]);

/** Rank of a status when no session is resumable: higher shows first. */
function statusPriority(status: string): number {
  switch (chatStatusKind(status)) {
    case 'needs_input':
      return 4;
    case 'in_progress':
      return status === 'queued' || status === 'pending' ? 2 : 3;
    default:
      return LIVE_STATUSES.has(status) ? 3 : 1;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function sessionStartMillis(session: SessionStateLike): number {
  for (const value of [
    session.startedAt,
    session.started_at,
    session.createdAt,
    session.created_at,
  ]) {
    if (typeof value === 'string') {
      const parsed = Date.parse(value);
      if (Number.isFinite(parsed)) {
        return parsed;
      }
    }
  }
  return Number.NEGATIVE_INFINITY;
}

/**
 * The sessions newest first (rule 1): by start time, a session with none
 * counting as oldest, ties broken by id so the order is deterministic.
 */
export function sessionsNewestFirst<T extends SessionStateLike>(sessions: readonly T[]): T[] {
  return [...sessions].sort((left, right) => {
    const leftStart = sessionStartMillis(left);
    const rightStart = sessionStartMillis(right);
    if (leftStart !== rightStart) {
      return rightStart > leftStart ? 1 : -1;
    }
    return right.id < left.id ? -1 : right.id > left.id ? 1 : 0;
  });
}

/** Whether a status names an execution that has not settled. */
export function isLiveStatus(status: string): boolean {
  return LIVE_STATUSES.has(status);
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
    case 'provisioning':
    case 'resuming':
    case 'stopping':
      return 'in_progress';
    case 'needs_input':
    case 'blocked':
    case 'waiting_for_input':
      return 'needs_input';
    default:
      return undefined;
  }
}

/** `chatStatusKind` mapped onto the given `ChatSessionStatus` enum. */
export function chatStatusFor<T>(status: string, values: ChatStatusEnum<T>): T | undefined {
  switch (chatStatusKind(status)) {
    case 'completed':
      return values.Completed;
    case 'failed':
      return values.Failed;
    case 'in_progress':
      return values.InProgress;
    case 'needs_input':
      return values.NeedsInput;
    default:
      return undefined;
  }
}

/** `Stopped` / `Interrupted` for a dormant status, else undefined. */
export function dormantStateLabel(status: string): string | undefined {
  return DORMANT_LABELS[status];
}

/** Whether a session can be resumed (rule 2). */
export function isSessionResumable(session: SessionStateLike): boolean {
  if (typeof session.resumable === 'boolean') {
    return session.resumable;
  }
  return dormantStateLabel(session.status) !== undefined;
}

/** The session a task's resume action targets (rule 3), if any. */
export function resumeTarget<T extends SessionStateLike>(sessions: readonly T[]): T | undefined {
  if (sessions.some(session => isLiveStatus(session.status))) {
    return undefined;
  }
  return sessionsNewestFirst(sessions).find(isSessionResumable);
}

/** The status a task shows (rule 4). */
export function taskGroupStatus(sessions: readonly SessionStateLike[]): string {
  const target = resumeTarget(sessions);
  if (target !== undefined) {
    return target.status;
  }
  let shown: SessionStateLike | undefined;
  for (const session of sessionsNewestFirst(sessions)) {
    if (shown === undefined || statusPriority(session.status) > statusPriority(shown.status)) {
      shown = session;
    }
  }
  return shown?.status ?? 'queued';
}

/** The description, tooltip and chat status of a task's item. */
export function presentTaskGroup(group: TaskGroupLike): TaskGroupPresentation {
  const status = taskGroupStatus(group.sessions);
  const kind = chatStatusKind(status);
  const stateLabel = dormantStateLabel(status);
  const target = resumeTarget(group.sessions);
  const count = `${group.sessions.length} session${group.sessions.length === 1 ? '' : 's'}`;
  const base = `${group.taskId} · ${count}`;
  const presentation: TaskGroupPresentation = {
    status,
    ...(kind !== undefined ? { kind } : {}),
    resumable: target !== undefined,
    ...(target !== undefined ? { resumeSessionId: target.id } : {}),
    description:
      (stateLabel ?? PAUSE_LABELS[status]) !== undefined
        ? `${stateLabel ?? PAUSE_LABELS[status]} · ${base}`
        : base,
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

/** The task id in a chat-session resource: a URI string or URI-like value. */
export function taskIdFromResource(resource: unknown): string | undefined {
  if (typeof resource === 'string') {
    const match = /^agent-harbor-chat:\/\/task\/+(.+)$/.exec(resource);
    return match?.[1] !== undefined ? decodeURIComponent(match[1]) : undefined;
  }
  if (
    !isRecord(resource) ||
    resource['scheme'] !== CHAT_SESSION_SCHEME ||
    resource['authority'] !== 'task' ||
    typeof resource['path'] !== 'string'
  ) {
    return undefined;
  }
  const encoded = resource['path'].replace(/^\/+/, '');
  return encoded.length > 0 ? decodeURIComponent(encoded) : undefined;
}

/**
 * The task id a resume command was invoked for. From the item's menu, the
 * extension host passes our own `ChatSessionItem` (`resource`), or, when it
 * cannot map the argument back to one, the raw `{ session, $mid }` context
 * (`session.resource`, `session.id`). The webview and the command line pass
 * a task id; anything else (the command palette) gives undefined.
 */
export function taskIdFromCommandTarget(target: unknown): string | undefined {
  if (typeof target === 'string') {
    return target.length > 0 ? target : undefined;
  }
  if (!isRecord(target)) {
    return undefined;
  }
  const direct = taskIdFromResource(target) ?? taskIdFromResource(target['resource']);
  if (direct !== undefined) {
    return direct;
  }
  const session = target['session'];
  if (isRecord(session)) {
    const fromResource = taskIdFromResource(session['resource']);
    if (fromResource !== undefined) {
      return fromResource;
    }
    const id = session['id'];
    if (typeof id === 'string' && id.length > 0) {
      return taskIdFromResource(id) ?? id;
    }
  }
  return undefined;
}

/**
 * Resume a task's resumable session through `POST
 * /api/v1/sessions/{id}/resume`. A task with no resume target is refused
 * without a request. A request the daemon has not answered within
 * `timeoutMs` is reported as unconfirmed: the server may not have finished it.
 */
export async function resumeTaskGroup(
  client: ResumeClient,
  group: TaskGroupLike,
  options: { timeoutMs?: number } = {},
): Promise<ResumeOutcome> {
  const target = resumeTarget(group.sessions);
  if (target === undefined) {
    const status = taskGroupStatus(group.sessions);
    const label = dormantStateLabel(status) ?? status;
    return {
      resumed: false,
      reason: `Agent Harbor task ${group.taskId} (${label}) is not resumable`,
    };
  }
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timedOut = new Promise<'timeout'>(resolve => {
    timer = setTimeout(() => resolve('timeout'), options.timeoutMs ?? RESUME_TIMEOUT_MS);
  });
  try {
    const result = await Promise.race([client.resumeSession(target.id), timedOut]);
    return { resumed: true, sessionId: target.id, confirmed: result !== 'timeout' };
  } finally {
    clearTimeout(timer);
  }
}

/** The message a resume outcome is reported with. */
export function resumeOutcomeMessage(outcome: ResumeOutcome): string {
  if (!outcome.resumed) {
    return outcome.reason;
  }
  // An unconfirmed resume promises nothing: the daemon runs the resume inside
  // the request, so it may stop partway once the client stops waiting.
  return outcome.confirmed
    ? `Agent Harbor is resuming session ${outcome.sessionId}.`
    : `Agent Harbor stopped waiting for the resume of session ${outcome.sessionId} after ${Math.round(RESUME_TIMEOUT_MS / 1000)}s; the server may not have finished it; refresh to see its state.`;
}
