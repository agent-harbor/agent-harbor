/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// How the chat-sessions surface presents a stopped or interrupted session,
// and the resume action it offers for one (operator decision 2026-11-12,
// specs/Session-Activity-States.md § How an execution ends, decision 5).

import { describe, expect, it, vi } from 'vitest';

import {
  chatStatusKind,
  isSessionResumable,
  presentTaskGroup,
  resumeTaskGroup,
  type SessionStateLike,
} from '../session-state.js';
import { withTestLog } from './test-log.js';

function session(id: string, status: string, extra: Partial<SessionStateLike> = {}) {
  return { id, status, ...extra };
}

describe('stopped and interrupted sessions in VS Code chat sessions', () => {
  it('unit_vscode_stopped_session_shows_stopped_and_not_failed', () =>
    withTestLog('unit_vscode_stopped_session_shows_stopped_and_not_failed', async log => {
      const presented = presentTaskGroup({
        taskId: 'task-1',
        status: 'stopped',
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
        status: 'interrupted',
        sessions: [session('s-2', 'interrupted')],
      });
      await log.append(JSON.stringify(presented));

      expect(chatStatusKind('interrupted')).toBeUndefined();
      expect(presented.kind).toBeUndefined();
      expect(presented.stateLabel).toBe('Interrupted');
      expect(presented.description).toContain('Interrupted');
      expect(presented.tooltip).toContain('Interrupted');
    }));

  it('unit_vscode_outcomes_keep_their_chat_status', () =>
    withTestLog('unit_vscode_outcomes_keep_their_chat_status', async log => {
      const kinds = {
        failed: chatStatusKind('failed'),
        cancelled: chatStatusKind('cancelled'),
        completed: chatStatusKind('completed'),
        running: chatStatusKind('running'),
        needs_input: chatStatusKind('needs_input'),
      };
      await log.append(JSON.stringify(kinds));

      expect(kinds).toEqual({
        failed: 'failed',
        cancelled: 'failed',
        completed: 'completed',
        running: 'in_progress',
        needs_input: 'needs_input',
      });
      const failed = presentTaskGroup({
        taskId: 'task-3',
        status: 'failed',
        sessions: [session('s-3', 'failed')],
      });
      expect(failed.stateLabel).toBeUndefined();
      expect(failed.resumable).toBe(false);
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
      const deleted = session('s-4', 'stopped', { resumable: false });
      const presented = presentTaskGroup({
        taskId: 'task-4',
        status: 'stopped',
        sessions: [deleted],
      });
      await log.append(JSON.stringify(presented));

      expect(isSessionResumable(deleted)).toBe(false);
      expect(isSessionResumable(session('s-5', 'failed', { resumable: true }))).toBe(true);
      expect(presented.stateLabel).toBe('Stopped');
      expect(presented.resumable).toBe(false);
      expect(presented.tooltip).not.toMatch(/resumable/i);
    }));

  it('unit_vscode_resume_posts_for_a_resumable_session', () =>
    withTestLog('unit_vscode_resume_posts_for_a_resumable_session', async log => {
      const client = { resumeSession: vi.fn(async (_id: string) => undefined) };
      const outcome = await resumeTaskGroup(client, {
        taskId: 'task-6',
        status: 'interrupted',
        sessions: [session('s-6a', 'completed'), session('s-6b', 'interrupted')],
      });
      await log.append(JSON.stringify({ outcome, calls: client.resumeSession.mock.calls }));

      expect(outcome).toEqual({ resumed: true, sessionId: 's-6b' });
      expect(client.resumeSession.mock.calls).toEqual([['s-6b']]);
    }));

  it('unit_vscode_resume_refuses_a_non_resumable_session', () =>
    withTestLog('unit_vscode_resume_refuses_a_non_resumable_session', async log => {
      const client = { resumeSession: vi.fn(async (_id: string) => undefined) };
      const outcomes = [];
      for (const status of ['failed', 'cancelled', 'completed', 'running']) {
        outcomes.push(
          await resumeTaskGroup(client, {
            taskId: `task-${status}`,
            status,
            sessions: [session(`s-${status}`, status)],
          }),
        );
      }
      outcomes.push(
        await resumeTaskGroup(client, {
          taskId: 'task-flag',
          status: 'stopped',
          sessions: [session('s-flag', 'stopped', { resumable: false })],
        }),
      );
      await log.append(JSON.stringify(outcomes));

      for (const outcome of outcomes) {
        expect(outcome.resumed).toBe(false);
        expect(outcome.resumed === false && outcome.reason).toMatch(/not resumable/);
      }
      expect(client.resumeSession).not.toHaveBeenCalled();
    }));
});
