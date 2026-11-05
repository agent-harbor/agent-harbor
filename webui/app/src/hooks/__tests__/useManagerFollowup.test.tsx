/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `useManagerFollowup`: the live agents of a task, read from its sessions.
 *
 * Regression (found by the task details parity test, WTA-AREQ7): the hook read
 * the task's sessions once, on mount. The page resolves the task id after it
 * mounts, so that read found no id and returned, and the live-agents row only
 * appeared after the first poll five seconds later. The hook must read as soon
 * as the id is known.
 *
 * The real hook runs in a real component; the REST client is the hook's own
 * injected `api` option (a fake with `getTaskSessions`), the one service the
 * hook uses. Polling is disabled so only the id change can trigger a read.
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useManagerFollowup } from '../useManagerFollowup';

afterEach(cleanup);

const SESSIONS = {
  task_id: 't1',
  total: 2,
  sessions: [
    { id: 'mgr', role: 'manager', status: 'running', started_at: '2026-01-01T00:00:00Z' },
    { id: 'impl', role: 'implementation', status: 'running', started_at: '2026-01-01T00:00:01Z' },
  ],
};

function mountHook(getTaskSessions: (id: string) => Promise<unknown>) {
  const [taskId, setTaskId] = createSignal<string | undefined>(undefined);
  let result!: ReturnType<typeof useManagerFollowup>;
  render(() => {
    result = useManagerFollowup({
      taskId,
      pollMsClosed: 0,
      pollMsOpen: 0,
      api: { getTaskSessions } as never,
    });
    return <div />;
  });
  return { result: () => result, setTaskId };
}

describe('useManagerFollowup', () => {
  it('reads_the_live_agents_as_soon_as_the_task_id_is_known_not_at_the_next_poll', async () => {
    const getTaskSessions = vi.fn(async () => SESSIONS);
    const { result, setTaskId } = mountHook(getTaskSessions);

    // No id yet: nothing to read, nothing read.
    await Promise.resolve();
    expect(getTaskSessions).not.toHaveBeenCalled();
    expect(result().activeAgents()).toEqual([]);

    setTaskId('t1');
    await waitFor(() => expect(getTaskSessions).toHaveBeenCalledWith('t1'));
    await waitFor(() => expect(result().activeAgents().length).toBeGreaterThan(0));
    expect(
      result()
        .activeAgents()
        .map(agent => agent.role),
    ).toContain('manager');
  });

  it('reads_again_when_the_task_id_changes', async () => {
    const getTaskSessions = vi.fn(async () => SESSIONS);
    const { setTaskId } = mountHook(getTaskSessions);
    setTaskId('t1');
    await waitFor(() => expect(getTaskSessions).toHaveBeenCalledTimes(1));
    setTaskId('t2');
    await waitFor(() => expect(getTaskSessions).toHaveBeenCalledWith('t2'));
  });

  it('a_failing_read_leaves_the_agents_as_they_were', async () => {
    const getTaskSessions = vi
      .fn()
      .mockResolvedValueOnce(SESSIONS)
      .mockRejectedValueOnce(new Error('offline'));
    const { result, setTaskId } = mountHook(getTaskSessions);
    setTaskId('t1');
    await waitFor(() => expect(result().activeAgents().length).toBeGreaterThan(0));
    const before = result().activeAgents().length;
    setTaskId('t2');
    await waitFor(() => expect(getTaskSessions).toHaveBeenCalledTimes(2));
    expect(result().activeAgents().length).toBe(before);
  });
});
