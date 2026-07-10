/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import { LoopStateMachine } from '../src/state-machine.js';
import type { LoopState } from '../src/types.js';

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
  it('records each session id once in memory and persisted loop state', async () => {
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
      expect(persisted.sessionIds).toEqual(['session-1']);
    } finally {
      await rm(tempRoot, { recursive: true, force: true });
    }
  });
});
