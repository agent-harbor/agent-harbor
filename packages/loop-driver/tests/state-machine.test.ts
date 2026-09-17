/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, statSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import { LoopStateMachine } from '../src/state-machine.js';
import type { LoopState } from '../src/types.js';

type TestLog = (message: string) => void;

async function withUniqueTestLog(
  testName: string,
  run: (log: TestLog) => Promise<void>,
): Promise<void> {
  const logDir = await mkdtemp(path.join(os.tmpdir(), `${testName}-`));
  const logPath = path.join(logDir, 'test.log');
  const log = (message: string) => appendFileSync(logPath, `${message}\n`, 'utf8');
  log(`test=${testName}`);

  try {
    await run(log);
    log('result=passed');
  } catch (error) {
    log(`result=failed error=${error instanceof Error ? error.stack : String(error)}`);
    const size = statSync(logPath).size;
    console.error(`test log: ${logPath} (${size} bytes)`);
    throw error;
  }
}

function initialState(): LoopState {
  return {
    loopId: 'loop-test',
    phase: 'implementation',
    strategy: 'CUSTOM',
    iteration: 1,
    currentMilestone: null,
    sessionIds: [],
    activeSessionId: null,
    phaseHistory: [],
    error: null,
    startedAt: new Date('2026-01-01T00:00:00.000Z'),
    endedAt: null,
  };
}

describe('LoopStateMachine session tracking', () => {
  it('records each session id once in memory and persisted loop state', () =>
    withUniqueTestLog('loop-state-machine-session-id', async log => {
      const tempRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-state-machine-'));
      try {
        const stateFilePath = path.join(tempRoot, 'loop-state.json');
        const machine = new LoopStateMachine({
          stateFilePath,
          enablePersistence: true,
        });

        await machine.initialize(initialState(), true);
        await machine.addSessionId('session-1');
        await machine.addSessionId('session-1');

        expect(machine.getState().sessionIds).toEqual(['session-1']);

        const persisted = JSON.parse(await readFile(stateFilePath, 'utf8'));
        log(`persisted=${JSON.stringify(persisted)}`);
        expect(persisted.sessionIds).toEqual(['session-1']);
      } finally {
        await rm(tempRoot, { recursive: true, force: true });
      }
    }));

  it('serializes concurrent durable writes in snapshot order', () =>
    withUniqueTestLog('loop-state-machine-persistence-order', async log => {
      const tempRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-state-machine-'));
      try {
        const stateFilePath = path.join(tempRoot, 'loop-state.json');
        const machine = new LoopStateMachine({
          stateFilePath,
          enablePersistence: true,
        });
        await machine.initialize(initialState(), true);

        type AtomicWriter = (filePath: string, content: string) => Promise<void>;
        const internals = machine as unknown as { writeStateAtomically: AtomicWriter };
        const writeStateAtomically = internals.writeStateAtomically.bind(machine);
        const writes: string[] = [];
        let releaseOlderWrite!: () => void;
        let markOlderWriteStarted!: () => void;
        const olderWriteBlocked = new Promise<void>(resolve => {
          releaseOlderWrite = resolve;
        });
        const olderWriteStarted = new Promise<void>(resolve => {
          markOlderWriteStarted = resolve;
        });

        internals.writeStateAtomically = async (filePath, content) => {
          const snapshot = JSON.parse(content) as { iteration: number };
          writes.push(`start:${snapshot.iteration}`);
          log(`write-start iteration=${snapshot.iteration}`);
          if (snapshot.iteration === 2) {
            markOlderWriteStarted();
            await olderWriteBlocked;
          }
          await writeStateAtomically(filePath, content);
          writes.push(`finish:${snapshot.iteration}`);
          log(`write-finish iteration=${snapshot.iteration}`);
        };

        const olderUpdate = machine.updateState({ iteration: 2 });
        await olderWriteStarted;
        const newerUpdate = machine.updateState({ iteration: 3 });

        // The newer in-memory value is visible immediately, while its durable
        // writer cannot overtake the deliberately blocked older snapshot.
        expect(machine.getState().iteration).toBe(3);
        await Promise.resolve();
        expect(writes).toEqual(['start:2']);

        releaseOlderWrite();
        await Promise.all([olderUpdate, newerUpdate]);

        const persisted = JSON.parse(await readFile(stateFilePath, 'utf8')) as {
          iteration: number;
        };
        log(`persisted=${JSON.stringify(persisted)}`);
        expect(writes).toEqual(['start:2', 'finish:2', 'start:3', 'finish:3']);
        expect(persisted.iteration).toBe(3);
      } finally {
        await rm(tempRoot, { recursive: true, force: true });
      }
    }));

  it('reports a failed write without poisoning later persistence', () =>
    withUniqueTestLog('loop-state-machine-persistence-error', async log => {
      const tempRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-state-machine-'));
      try {
        const stateFilePath = path.join(tempRoot, 'loop-state.json');
        const machine = new LoopStateMachine({
          stateFilePath,
          enablePersistence: true,
        });
        await machine.initialize(initialState(), true);

        type AtomicWriter = (filePath: string, content: string) => Promise<void>;
        const internals = machine as unknown as { writeStateAtomically: AtomicWriter };
        const writeStateAtomically = internals.writeStateAtomically.bind(machine);
        internals.writeStateAtomically = async (filePath, content) => {
          const snapshot = JSON.parse(content) as { iteration: number };
          log(`write-attempt iteration=${snapshot.iteration}`);
          if (snapshot.iteration === 2) {
            throw new Error('controlled persistence failure');
          }
          await writeStateAtomically(filePath, content);
        };

        await expect(machine.updateState({ iteration: 2 })).rejects.toThrow(
          'controlled persistence failure',
        );
        expect(machine.getState().iteration).toBe(2);

        await machine.updateState({ iteration: 3 });
        const persisted = JSON.parse(await readFile(stateFilePath, 'utf8')) as {
          iteration: number;
        };
        log(`persisted=${JSON.stringify(persisted)}`);
        expect(machine.getState().iteration).toBe(3);
        expect(persisted.iteration).toBe(3);
      } finally {
        await rm(tempRoot, { recursive: true, force: true });
      }
    }));
});
