/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const trace: string[] = [];
let durableStatus = 'completed';
let streamEvents: Array<Record<string, unknown>> = [{ type: 'turn_complete', final: true }];
let readCount = 0;
let cancelCount = 0;
let holdStreamOpen = false;
let holdStatusReadOpen = false;
let releaseHeldStream: (() => void) | undefined;
let streamFailure: Error | undefined;
let statusReadFailure: Error | undefined;
let cancelFailure: Error | undefined;
let activeLog: string | undefined;

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    subscribeEvents: async function* (_sessionId: string, signal?: AbortSignal) {
      for (const event of streamEvents) {
        trace.push(`sse ${JSON.stringify(event)}`);
        if (activeLog) fs.appendFileSync(activeLog, `sse ${JSON.stringify(event)}\n`);
        yield event;
      }
      if (streamFailure) throw streamFailure;
      if (holdStreamOpen) {
        await new Promise<void>((resolve, reject) => {
          releaseHeldStream = resolve;
          const rejectForAbort = () => reject(signal?.reason ?? new Error('aborted'));
          if (signal?.aborted) rejectForAbort();
          else signal?.addEventListener('abort', rejectForAbort, { once: true });
        });
      }
    },
    readSession: async (sessionId: string, signal?: AbortSignal) => {
      readCount += 1;
      trace.push(`rest session=${sessionId} status=${durableStatus}`);
      if (activeLog)
        fs.appendFileSync(activeLog, `rest session=${sessionId} status=${durableStatus}\n`);
      if (statusReadFailure) throw statusReadFailure;
      if (holdStatusReadOpen && signal !== undefined) {
        await new Promise<void>((_resolve, reject) => {
          const rejectForAbort = () => reject(signal?.reason ?? new Error('aborted'));
          if (signal?.aborted) rejectForAbort();
          else signal?.addEventListener('abort', rejectForAbort, { once: true });
        });
      }
      return { status: durableStatus };
    },
    cancelSession: async () => {
      cancelCount += 1;
      if (cancelFailure) throw cancelFailure;
    },
  },
}));

const { SessionFailedError, SessionTimeoutError, waitForSession } = await import(
  '../loops/utils.js'
);

function uniqueLog(testName: string): string {
  const directory = path.resolve(process.cwd(), 'target/test-logs/ah-lib/session-completion');
  fs.mkdirSync(directory, { recursive: true });
  const file = path.join(directory, `${testName}-${process.pid}-${randomUUID()}.log`);
  fs.writeFileSync(file, `test=${testName}\n`);
  return file;
}

function reportFailure(log: string): void {
  const size = fs.statSync(log).size;
  process.stderr.write(`test log: ${log} (${size} bytes)\n`);
}

async function withRetainedLog(testName: string, body: () => Promise<void>): Promise<void> {
  const log = uniqueLog(testName);
  activeLog = log;
  trace.push(`begin test=${testName}`);
  fs.appendFileSync(log, `begin test=${testName}\n`);
  try {
    await body();
    fs.appendFileSync(log, `result=pass reads=${readCount}\n`);
  } catch (error) {
    fs.appendFileSync(log, `result=fail error=${String(error)}\n`);
    reportFailure(log);
    throw error;
  } finally {
    activeLog = undefined;
  }
}

afterEach(() => {
  trace.length = 0;
  durableStatus = 'completed';
  streamEvents = [{ type: 'turn_complete', final: true }];
  readCount = 0;
  cancelCount = 0;
  holdStreamOpen = false;
  holdStatusReadOpen = false;
  releaseHeldStream = undefined;
  streamFailure = undefined;
  statusReadFailure = undefined;
  cancelFailure = undefined;
  activeLog = undefined;
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('spawned-session completion', () => {
  it('waits for the durable status after a final turn notification', async () => {
    await withRetainedLog('final-turn-before-session-status', async () => {
      streamEvents = [
        { type: 'turn_complete', final: true },
        { type: 'status', status: 'completed' },
      ];
      await waitForSession('session-1');
      // The final turn is still not the boundary -- the wait runs on past it to
      // the terminal status frame. That frame is no longer the boundary either:
      // `durableTerminalStatus` confirms it against the session ROW, because an
      // agent-sourced terminal frame is broadcast without the row being written.
      // The row here already says `completed`, so exactly one read settles it
      // and the poll loop never runs a second time.
      expect(readCount).toBe(1);
      expect(trace.some(entry => entry.includes('turn_complete'))).toBe(true);
      expect(trace.some(entry => entry.includes('status'))).toBe(true);
    });
  });

  it('reconciles durable completion when the SSE stream closes', async () => {
    await withRetainedLog('closed-stream-with-completed-session', async () => {
      streamEvents = [{ type: 'session_completed' }];
      await waitForSession('session-2');
      expect(readCount).toBe(1);
      expect(trace).toContain('rest session=session-2 status=completed');
    });
  });

  it('does not treat a disconnected final turn as success', async () => {
    await withRetainedLog('disconnected-final-turn-is-not-success', async () => {
      durableStatus = 'running';
      streamEvents = [{ type: 'turn_complete', final: true }];
      await expect(waitForSession('session-3')).rejects.toBeInstanceOf(SessionFailedError);
      expect(readCount).toBe(1);
    });
  });

  it('reports a stopped session as a failure', async () => {
    await withRetainedLog('stopped-session-is-failure', async () => {
      streamEvents = [{ type: 'status', status: 'stopped' }];
      await expect(waitForSession('session-4')).rejects.toMatchObject({ sessionId: 'session-4' });
      expect(readCount).toBe(0);
    });
  });

  it('lets a quiet unbounded session cross the former deadline without a timer', async () => {
    await withRetainedLog('unbounded-session-crosses-former-deadline', async () => {
      vi.useFakeTimers();
      streamEvents = [];
      holdStreamOpen = true;
      const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
      const waiting = waitForSession('session-unbounded');

      await vi.advanceTimersByTimeAsync(600_001);
      expect(setTimeoutSpy).not.toHaveBeenCalled();
      expect(cancelCount).toBe(0);

      releaseHeldStream?.();
      await waiting;
      expect(readCount).toBe(1);
    });
  });

  it('aborts the stream and cancels the session at an explicit deadline', async () => {
    await withRetainedLog('explicit-session-timeout', async () => {
      vi.useFakeTimers();
      durableStatus = 'running';
      streamEvents = [];
      holdStreamOpen = true;
      const waiting = waitForSession('session-timeout', 600_000);
      const rejection = expect(waiting).rejects.toBeInstanceOf(SessionTimeoutError);

      await vi.advanceTimersByTimeAsync(600_000);
      await rejection;
      expect(cancelCount).toBe(1);
      expect(readCount).toBe(1);
    });
  });

  it('lets durable completion win a race with an explicit deadline', async () => {
    await withRetainedLog('durable-completion-wins-timeout-race', async () => {
      vi.useFakeTimers();
      streamEvents = [];
      holdStreamOpen = true;
      const waiting = waitForSession('session-timeout-race', 600_000);

      await vi.advanceTimersByTimeAsync(600_000);

      await expect(waiting).resolves.toBeUndefined();
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('lets durable failure win a race with an explicit deadline', async () => {
    await withRetainedLog('durable-failure-wins-timeout-race', async () => {
      vi.useFakeTimers();
      durableStatus = 'failed';
      streamEvents = [];
      holdStreamOpen = true;
      const waiting = waitForSession('session-timeout-failure-race', 600_000);
      const rejection = expect(waiting).rejects.toBeInstanceOf(SessionFailedError);

      await vi.advanceTimersByTimeAsync(600_000);

      await rejection;
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('keeps an explicit deadline active during durable status reconciliation', async () => {
    await withRetainedLog('explicit-timeout-during-status-reconciliation', async () => {
      vi.useFakeTimers();
      durableStatus = 'running';
      streamEvents = [];
      holdStatusReadOpen = true;
      const waiting = waitForSession('session-status-timeout', 600_000);
      const rejection = expect(waiting).rejects.toBeInstanceOf(SessionTimeoutError);

      await vi.advanceTimersByTimeAsync(600_000);
      await rejection;
      expect(readCount).toBe(2);
      expect(cancelCount).toBe(1);
    });
  });

  it('reconciles transport failure against durable terminal status', async () => {
    await withRetainedLog('transport-failure-terminal-race', async () => {
      streamEvents = [];
      streamFailure = new Error('SSE transport failed');

      await expect(waitForSession('session-transport-race')).resolves.toBeUndefined();
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('preserves transport failure when durable status remains active', async () => {
    await withRetainedLog('transport-failure-active-session', async () => {
      durableStatus = 'running';
      streamEvents = [];
      streamFailure = new Error('SSE transport failed');

      await expect(waitForSession('session-transport-active')).rejects.toBe(streamFailure);
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('does not let cancellation failure mask an explicit timeout', async () => {
    await withRetainedLog('timeout-preserved-across-cancellation-failure', async () => {
      vi.useFakeTimers();
      durableStatus = 'running';
      streamEvents = [];
      holdStreamOpen = true;
      cancelFailure = new Error('cancellation unavailable');
      const waiting = waitForSession('session-timeout-cancellation-failure', 600_000);
      const rejection = expect(waiting).rejects.toBeInstanceOf(SessionTimeoutError);

      await vi.advanceTimersByTimeAsync(600_000);

      await rejection;
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(1);
    });
  });

  it('does not let REST failure mask an explicit timeout or trigger blind cancellation', async () => {
    await withRetainedLog('timeout-preserved-across-rest-failure', async () => {
      vi.useFakeTimers();
      streamEvents = [];
      holdStreamOpen = true;
      statusReadFailure = new Error('REST unavailable');
      const waiting = waitForSession('session-timeout-rest-failure', 600_000);
      const rejection = expect(waiting).rejects.toBeInstanceOf(SessionTimeoutError);

      await vi.advanceTimersByTimeAsync(600_000);

      await rejection;
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('does not let REST failure mask an event transport failure', async () => {
    await withRetainedLog('transport-preserved-across-rest-failure', async () => {
      streamEvents = [];
      streamFailure = new Error('SSE transport failed');
      statusReadFailure = new Error('REST unavailable');

      await expect(waitForSession('session-transport-rest-failure')).rejects.toBe(streamFailure);
      expect(readCount).toBe(1);
      expect(cancelCount).toBe(0);
    });
  });

  it('clears an explicit deadline when terminal completion wins the race', async () => {
    await withRetainedLog('completion-clears-session-timeout', async () => {
      vi.useFakeTimers();
      streamEvents = [{ type: 'status', status: 'completed' }];
      const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');

      await waitForSession('session-completed-before-timeout', 600_000);

      expect(clearTimeoutSpy).toHaveBeenCalledTimes(1);
      expect(cancelCount).toBe(0);
      await vi.advanceTimersByTimeAsync(600_000);
      expect(cancelCount).toBe(0);
    });
  });
});
