/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// How the VS Code surfaces present a stopped or interrupted session, and the
// resume action they offer for one (operator decision 2026-11-12,
// specs/Session-Activity-States.md § How an execution ends, decision 5).

import { describe, expect, it, vi } from 'vitest';

import {
  chatStatusFor,
  chatStatusKind,
  isSessionResumable,
  presentTaskGroup,
  RESUME_TIMEOUT_MS,
  resumeOutcomeMessage,
  resumeTaskGroup,
  taskIdFromCommandTarget,
  type SessionStateLike,
} from '../session-state.js';
import { withTestLog } from './test-log.js';

function session(id: string, status: string, extra: Partial<SessionStateLike> = {}) {
  return { id, status, ...extra };
}

/** A stand-in for `vscode.ChatSessionStatus`, whose values are numbers. */
const CHAT_STATUS = { Failed: 0, Completed: 1, InProgress: 2, NeedsInput: 3 };

function stubClient() {
  return { resumeSession: vi.fn(async (_id: string): Promise<unknown> => undefined) };
}

describe('stopped and interrupted sessions in VS Code', () => {
  it('unit_vscode_stopped_session_shows_stopped_and_not_failed', () =>
    withTestLog('unit_vscode_stopped_session_shows_stopped_and_not_failed', async log => {
      const presented = presentTaskGroup({
        taskId: 'task-1',
        sessions: [session('s-1', 'stopped')],
      });
      await log.append(JSON.stringify(presented));

      expect(chatStatusKind('stopped')).toBeUndefined();
      expect(presented.kind).toBeUndefined();
      expect(presented.stateLabel).toBe('Stopped');
      expect(presented.description).toContain('Stopped');
      expect(presented.tooltip).toContain('Stopped');
      expect(presented.tooltip).not.toMatch(/fail/i);
    }));

  it('unit_vscode_interrupted_session_shows_interrupted_and_not_failed', () =>
    withTestLog('unit_vscode_interrupted_session_shows_interrupted_and_not_failed', async log => {
      const presented = presentTaskGroup({
        taskId: 'task-2',
        sessions: [session('s-2', 'interrupted')],
      });
      await log.append(JSON.stringify(presented));

      expect(chatStatusKind('interrupted')).toBeUndefined();
      expect(presented.kind).toBeUndefined();
      expect(presented.stateLabel).toBe('Interrupted');
      expect(presented.description).toContain('Interrupted');
      expect(presented.tooltip).toContain('Interrupted');
    }));

  it('unit_vscode_chat_status_mapping', () =>
    withTestLog('unit_vscode_chat_status_mapping', async log => {
      const statuses = [
        'failed',
        'cancelled',
        'completed',
        'running',
        'queued',
        'provisioning',
        'resuming',
        'stopping',
        'pausing',
        'paused',
        'needs_input',
        'stopped',
        'interrupted',
      ];
      const mapped = Object.fromEntries(
        statuses.map(status => [status, chatStatusFor(status, CHAT_STATUS) ?? null]),
      );
      await log.append(JSON.stringify(mapped));

      expect(mapped).toEqual({
        failed: CHAT_STATUS.Failed,
        cancelled: CHAT_STATUS.Failed,
        completed: CHAT_STATUS.Completed,
        running: CHAT_STATUS.InProgress,
        queued: CHAT_STATUS.InProgress,
        provisioning: CHAT_STATUS.InProgress,
        resuming: CHAT_STATUS.InProgress,
        stopping: CHAT_STATUS.InProgress,
        pausing: null,
        paused: null,
        needs_input: CHAT_STATUS.NeedsInput,
        stopped: null,
        interrupted: null,
      });
    }));

  it('unit_vscode_paused_task_has_no_chat_status_and_says_paused', () =>
    withTestLog('unit_vscode_paused_task_has_no_chat_status_and_says_paused', async log => {
      const paused = presentTaskGroup({ taskId: 'task-p', sessions: [session('s-p', 'paused')] });
      const pausing = presentTaskGroup({ taskId: 'task-q', sessions: [session('s-q', 'pausing')] });
      await log.append(JSON.stringify({ paused, pausing }));

      expect(paused.kind).toBeUndefined();
      expect(paused.description).toBe('Paused · task-p · 1 session');
      expect(paused.resumable).toBe(false);
      expect(paused.stateLabel).toBeUndefined();
      expect(pausing.kind).toBeUndefined();
      expect(pausing.description).toBe('Pausing · task-q · 1 session');
    }));

  it('unit_vscode_resumable_is_exactly_stopped_and_interrupted', () =>
    withTestLog('unit_vscode_resumable_is_exactly_stopped_and_interrupted', async log => {
      const statuses = ['stopped', 'interrupted', 'failed', 'cancelled', 'completed', 'running'];
      const resumable = Object.fromEntries(
        statuses.map(status => [status, isSessionResumable(session('s', status))]),
      );
      await log.append(JSON.stringify(resumable));

      expect(resumable).toEqual({
        stopped: true,
        interrupted: true,
        failed: false,
        cancelled: false,
        completed: false,
        running: false,
      });
    }));

  it('unit_vscode_explicit_resumable_flag_is_honoured', () =>
    withTestLog('unit_vscode_explicit_resumable_flag_is_honoured', async log => {
      const flagged = session('s-4', 'stopped', { resumable: false });
      const presented = presentTaskGroup({ taskId: 'task-4', sessions: [flagged] });
      await log.append(JSON.stringify(presented));

      expect(isSessionResumable(flagged)).toBe(false);
      expect(isSessionResumable(session('s-5', 'failed', { resumable: true }))).toBe(true);
      expect(presented.stateLabel).toBe('Stopped');
      expect(presented.resumable).toBe(false);
      expect(presented.tooltip).not.toMatch(/resumable/i);
    }));

  it('unit_vscode_failed_and_stopped_task_shows_stopped_resumable', () =>
    withTestLog('unit_vscode_failed_and_stopped_task_shows_stopped_resumable', async log => {
      // The failed session is the NEWER one, and listed first: neither its
      // order nor its age may put the failure beside "resumable".
      const presented = presentTaskGroup({
        taskId: 'task-mixed',
        sessions: [
          session('s-failed', 'failed', { createdAt: '2026-11-14T10:05:00Z' }),
          session('s-stopped', 'stopped', { createdAt: '2026-11-14T10:00:00Z' }),
        ],
      });
      await log.append(JSON.stringify(presented));

      expect(presented.status).toBe('stopped');
      expect(presented.kind).toBeUndefined();
      expect(presented.stateLabel).toBe('Stopped');
      expect(presented.resumable).toBe(true);
      expect(presented.resumeSessionId).toBe('s-stopped');
    }));

  it('unit_vscode_resume_posts_for_a_resumable_session', () =>
    withTestLog('unit_vscode_resume_posts_for_a_resumable_session', async log => {
      const client = stubClient();
      const outcome = await resumeTaskGroup(client, {
        taskId: 'task-6',
        sessions: [
          session('s-6a', 'completed', { createdAt: '2026-11-14T10:00:00Z' }),
          session('s-6b', 'interrupted', { createdAt: '2026-11-14T10:01:00Z' }),
        ],
      });
      await log.append(JSON.stringify({ outcome, calls: client.resumeSession.mock.calls }));

      expect(outcome).toEqual({ resumed: true, sessionId: 's-6b', confirmed: true });
      expect(client.resumeSession.mock.calls).toEqual([['s-6b']]);
    }));

  it('unit_vscode_resume_picks_the_newest_resumable_session_whatever_the_order', () =>
    withTestLog(
      'unit_vscode_resume_picks_the_newest_resumable_session_whatever_the_order',
      async log => {
        const client = stubClient();
        // Newest first in the list: a client that takes the LAST one as the
        // newest resumes the old execution.
        const sessions = [
          session('s-new', 'stopped', { startedAt: '2026-11-14T12:00:00Z' }),
          session('s-old', 'interrupted', { startedAt: '2026-11-14T09:00:00Z' }),
        ];
        const presented = presentTaskGroup({ taskId: 'task-order', sessions });
        const outcome = await resumeTaskGroup(client, { taskId: 'task-order', sessions });
        await log.append(JSON.stringify({ presented, outcome }));

        expect(presented.status).toBe('stopped');
        expect(presented.resumeSessionId).toBe('s-new');
        expect(client.resumeSession.mock.calls).toEqual([['s-new']]);
      },
    ));

  it('unit_vscode_resume_refuses_beside_a_live_sibling', () =>
    withTestLog('unit_vscode_resume_refuses_beside_a_live_sibling', async log => {
      const client = stubClient();
      const outcomes = [];
      for (const live of ['resuming', 'provisioning', 'stopping', 'pausing', 'paused']) {
        const group = {
          taskId: `task-${live}`,
          sessions: [session('s-stopped', 'stopped'), session(`s-${live}`, live)],
        };
        expect(presentTaskGroup(group).resumable).toBe(false);
        outcomes.push(await resumeTaskGroup(client, group));
      }
      await log.append(JSON.stringify(outcomes));

      for (const outcome of outcomes) {
        expect(outcome.resumed).toBe(false);
      }
      expect(client.resumeSession).not.toHaveBeenCalled();
    }));

  it('unit_vscode_resume_refuses_a_non_resumable_session', () =>
    withTestLog('unit_vscode_resume_refuses_a_non_resumable_session', async log => {
      const client = stubClient();
      const outcomes = [];
      for (const status of ['failed', 'cancelled', 'completed', 'running']) {
        outcomes.push(
          await resumeTaskGroup(client, {
            taskId: `task-${status}`,
            sessions: [session(`s-${status}`, status)],
          }),
        );
      }
      outcomes.push(
        await resumeTaskGroup(client, {
          taskId: 'task-flag',
          sessions: [session('s-flag', 'stopped', { resumable: false })],
        }),
      );
      await log.append(JSON.stringify(outcomes));

      for (const outcome of outcomes) {
        expect(outcome.resumed).toBe(false);
        expect(resumeOutcomeMessage(outcome)).toMatch(/not resumable/);
      }
      expect(client.resumeSession).not.toHaveBeenCalled();
    }));

  it('unit_vscode_resume_timeout_reports_an_unconfirmed_request', () =>
    withTestLog('unit_vscode_resume_timeout_reports_an_unconfirmed_request', async log => {
      // The daemon answers only after forking and launching the session.
      const client = { resumeSession: vi.fn(() => new Promise<unknown>(() => {})) };
      const outcome = await resumeTaskGroup(
        client,
        { taskId: 'task-slow', sessions: [session('s-slow', 'stopped')] },
        { timeoutMs: 5 },
      );
      await log.append(JSON.stringify(outcome));

      expect(RESUME_TIMEOUT_MS).toBeGreaterThanOrEqual(60_000);
      expect(outcome).toEqual({ resumed: true, sessionId: 's-slow', confirmed: false });
      expect(resumeOutcomeMessage(outcome)).toMatch(
        /stopped waiting for the resume of session s-slow after 90s; the server may not have finished it; refresh to see its state/,
      );
      expect(resumeOutcomeMessage(outcome)).not.toMatch(/requested/);
    }));

  it('unit_vscode_resume_command_target_parsing', () =>
    withTestLog('unit_vscode_resume_command_target_parsing', async log => {
      const uriLike = { scheme: 'agent-harbor-chat', authority: 'task', path: '/task%2F7' };
      const parsed = {
        taskId: taskIdFromCommandTarget('task-7'),
        item: taskIdFromCommandTarget({ resource: uriLike, label: 'x' }),
        uri: taskIdFromCommandTarget(uriLike),
        rawContextResource: taskIdFromCommandTarget({ session: { resource: uriLike }, $mid: 25 }),
        rawContextUriString: taskIdFromCommandTarget({
          session: { resource: 'agent-harbor-chat://task/task%2F7' },
          $mid: 25,
        }),
        rawContextId: taskIdFromCommandTarget({ session: { id: 'task-8' }, $mid: 25 }),
        foreignScheme: taskIdFromCommandTarget({
          resource: { scheme: 'other', authority: 'task', path: '/x' },
        }),
        palette: taskIdFromCommandTarget(undefined),
        empty: taskIdFromCommandTarget(''),
      };
      await log.append(JSON.stringify(parsed));

      expect(parsed).toEqual({
        taskId: 'task-7',
        item: 'task/7',
        uri: 'task/7',
        rawContextResource: 'task/7',
        rawContextUriString: 'task/7',
        rawContextId: 'task-8',
        foreignScheme: undefined,
        palette: undefined,
        empty: undefined,
      });
    }));
});
