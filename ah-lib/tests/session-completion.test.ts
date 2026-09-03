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
let activeLog: string | undefined;

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    subscribeEvents: async function* () {
      for (const event of streamEvents) {
        trace.push(`sse ${JSON.stringify(event)}`);
        if (activeLog) fs.appendFileSync(activeLog, `sse ${JSON.stringify(event)}\n`);
        yield event;
      }
    },
    readSession: async (sessionId: string) => {
      readCount += 1;
      trace.push(`rest session=${sessionId} status=${durableStatus}`);
      if (activeLog)
        fs.appendFileSync(activeLog, `rest session=${sessionId} status=${durableStatus}\n`);
      return { status: durableStatus };
    },
  },
}));

const { SessionFailedError, waitForSession } = await import('../loops/utils.js');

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
  activeLog = undefined;
});

describe('spawned-session completion', () => {
  it('waits for the durable status after a final turn notification', async () => {
    await withRetainedLog('final-turn-before-session-status', async () => {
      streamEvents = [
        { type: 'turn_complete', final: true },
        { type: 'status', status: 'completed' },
      ];
      await waitForSession('session-1');
      expect(readCount).toBe(0);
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
});
