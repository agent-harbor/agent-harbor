/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, statSync } from 'node:fs';
import { describe, it, expect, afterEach, vi } from 'vitest';
import { mkdtemp, readdir, readFile, rm } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import { LoopDriver } from '../src/driver.js';
import type { StrategyExecutionContext } from '../src/types.js';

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

describe('LoopDriver dump persistence', () => {
  const tempRoots: string[] = [];

  afterEach(async () => {
    await Promise.all(tempRoots.map(root => rm(root, { recursive: true, force: true })));
    tempRoots.length = 0;
  });

  it('preserves terminal loop-state.json for REST and WebUI task monitoring', async () => {
    const workspace = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-workspace-'));
    const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-dump-'));
    tempRoots.push(workspace, dumpRoot);

    const driver = new LoopDriver({
      apiBaseUrl: 'http://127.0.0.1:9/api/v1',
      workspace,
      prompt: 'Write a short specification',
      dumpDir: dumpRoot,
      forceStrategy: 'SPEC_WRITING',
      maxIterations: 1,
    });

    const result = await driver.run();

    expect(result.success).toBe(true);
    expect(result.dumpDir).toBeTruthy();

    const dumpEntries = await readdir(dumpRoot, { withFileTypes: true });
    const dumpDirName = dumpEntries.find(entry => entry.isDirectory())?.name;
    expect(dumpDirName).toBeTruthy();

    const statePath = path.join(dumpRoot, dumpDirName!, 'loop-state.json');
    const state = JSON.parse(await readFile(statePath, 'utf8'));
    const startupDecisionPath = path.join(dumpRoot, dumpDirName!, 'startup-decision.json');
    const startupDecision = JSON.parse(await readFile(startupDecisionPath, 'utf8'));

    expect(state.phase).toBe('completed');
    expect(state.strategy).toBe('SPEC_WRITING');
    expect(startupDecision.strategy).toBe('SPEC_WRITING');
    expect(startupDecision.reasoning).toContain('Strategy forced by caller');
  });

  it('persists active session and session id together for task monitoring', async () => {
    const workspace = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-workspace-'));
    const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-dump-'));
    tempRoots.push(workspace, dumpRoot);

    const driver = new LoopDriver({
      apiBaseUrl: 'http://127.0.0.1:9/api/v1',
      workspace,
      prompt: 'Run a long issue-fixing campaign',
      dumpDir: dumpRoot,
      forceStrategy: 'CUSTOM',
      maxIterations: 1,
    });
    const driverInternals = driver as unknown as {
      init(): Promise<void>;
      createStrategyContext(decision: unknown): {
        setActiveSessionId(sessionId: string | null): Promise<void>;
        addSessionId(sessionId: string): Promise<void>;
      };
    };

    await driverInternals.init();
    const context = driverInternals.createStrategyContext({
      strategy: 'CUSTOM',
      reasoning: 'test',
      customLoopConfig: { loopType: 'curated_backlog', maxIterations: 1 },
    });

    await context.setActiveSessionId('session-live');
    await context.addSessionId('session-live');

    const dumpDir = driver.getDumpDir();
    expect(dumpDir).toBeTruthy();
    const statePath = path.join(dumpDir!, 'loop-state.json');
    const state = JSON.parse(await readFile(statePath, 'utf8'));

    expect(state.activeSessionId).toBe('session-live');
    expect(state.sessionIds).toEqual(['session-live']);
  });

  it('exposes live transition state and awaits every mutating context helper', () =>
    withUniqueTestLog('loop-driver-live-strategy-context', async log => {
      const workspace = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-workspace-'));
      const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-dump-'));
      tempRoots.push(workspace, dumpRoot);

      const driver = new LoopDriver({
        apiBaseUrl: 'http://127.0.0.1:9/api/v1',
        workspace,
        prompt: 'Exercise the production strategy context',
        dumpDir: dumpRoot,
        forceStrategy: 'PLANNING',
        maxIterations: 1,
      });
      const internals = driver as unknown as {
        init(): Promise<void>;
        createStrategyContext(decision: unknown): StrategyExecutionContext;
      };
      const consoleLog = vi
        .spyOn(console, 'log')
        .mockImplementation((...args: unknown[]) => log(args.map(String).join(' ')));

      try {
        await internals.init();
        await driver.persistState();
        const dumpDir = driver.getDumpDir();
        expect(dumpDir).toBeTruthy();

        // Recovery deliberately separates the driver's public state object
        // from the state machine's internal object, reproducing the stale
        // capture that a long-running process encounters after restart.
        const recovered = await LoopDriver.recover(dumpDir!);
        expect(recovered).not.toBeNull();
        const recoveredInternals = recovered as unknown as {
          createStrategyContext(decision: unknown): StrategyExecutionContext;
        };
        const context = recoveredInternals.createStrategyContext({
          strategy: 'PLANNING',
          reasoning: 'live context regression',
        });
        const stateBeforeTransition = context.state;

        await context.transitionTo('planning', 'Persist a visible phase transition');
        expect(stateBeforeTransition.phase).toBe('startup');
        expect(context.state.phase).toBe('planning');

        await context.setCurrentMilestone('M7');
        await context.incrementIteration();
        await context.setError('checkpoint error');
        await context.setStrategy('SMART');

        expect(context.state).toMatchObject({
          phase: 'planning',
          currentMilestone: 'M7',
          iteration: 1,
          error: 'checkpoint error',
          strategy: 'SMART',
        });
        expect(recovered!.getState()).toMatchObject({
          phase: 'planning',
          currentMilestone: 'M7',
          iteration: 1,
          error: 'checkpoint error',
          strategy: 'SMART',
        });

        const persisted = JSON.parse(
          await readFile(path.join(dumpDir!, 'loop-state.json'), 'utf8'),
        );
        log(`persisted=${JSON.stringify(persisted)}`);
        expect(persisted).toMatchObject({
          phase: 'planning',
          currentMilestone: 'M7',
          iteration: 1,
          error: 'checkpoint error',
          strategy: 'SMART',
        });
      } finally {
        consoleLog.mockRestore();
      }
    }));

  it('keeps recovered driver state coherent after rejected durable mutations', () =>
    withUniqueTestLog('loop-driver-rejected-durable-mutation', async log => {
      const workspace = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-workspace-'));
      const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-dump-'));
      tempRoots.push(workspace, dumpRoot);

      const driver = new LoopDriver({
        apiBaseUrl: 'http://127.0.0.1:9/api/v1',
        workspace,
        prompt: 'Exercise rejected production context persistence',
        dumpDir: dumpRoot,
        forceStrategy: 'PLANNING',
        maxIterations: 1,
      });
      const internals = driver as unknown as {
        init(): Promise<void>;
        createStrategyContext(decision: unknown): StrategyExecutionContext;
      };
      const consoleLog = vi
        .spyOn(console, 'log')
        .mockImplementation((...args: unknown[]) => log(args.map(String).join(' ')));

      try {
        await internals.init();
        await driver.persistState();
        const dumpDir = driver.getDumpDir();
        expect(dumpDir).toBeTruthy();

        const recovered = await LoopDriver.recover(dumpDir!);
        expect(recovered).not.toBeNull();
        type AtomicWriter = (filePath: string, content: string) => Promise<void>;
        const recoveredInternals = recovered as unknown as {
          createStrategyContext(decision: unknown): StrategyExecutionContext;
          stateMachine: { writeStateAtomically: AtomicWriter };
        };
        const context = recoveredInternals.createStrategyContext({
          strategy: 'PLANNING',
          reasoning: 'rejected persistence regression',
        });
        await context.transitionTo('planning', 'Establish the pre-failure phase');

        const stateMachine = recoveredInternals.stateMachine;
        const writeStateAtomically = stateMachine.writeStateAtomically.bind(stateMachine);
        let failNextWrite = true;
        stateMachine.writeStateAtomically = async (filePath, content) => {
          const snapshot = JSON.parse(content) as {
            phase: string;
            iteration: number;
            currentMilestone: string | null;
          };
          log(`write phase=${snapshot.phase} iteration=${snapshot.iteration}`);
          if (failNextWrite) {
            failNextWrite = false;
            throw new Error('controlled driver persistence failure');
          }
          await writeStateAtomically(filePath, content);
        };

        await expect(context.setCurrentMilestone('M-write-failed')).rejects.toThrow(
          'controlled driver persistence failure',
        );
        expect(context.state.currentMilestone).toBe('M-write-failed');
        expect(recovered!.getState().currentMilestone).toBe('M-write-failed');

        let persisted = JSON.parse(
          await readFile(path.join(dumpDir!, 'loop-state.json'), 'utf8'),
        ) as { phase: string; iteration: number; currentMilestone: string | null };
        expect(persisted).toMatchObject({
          phase: 'planning',
          iteration: 0,
          currentMilestone: null,
        });

        // The failed queue entry must not poison the next immutable snapshot.
        await context.incrementIteration();
        persisted = JSON.parse(await readFile(path.join(dumpDir!, 'loop-state.json'), 'utf8')) as {
          phase: string;
          iteration: number;
          currentMilestone: string | null;
        };
        expect(persisted).toMatchObject({
          phase: 'planning',
          iteration: 1,
          currentMilestone: 'M-write-failed',
        });

        failNextWrite = true;
        await expect(
          context.transitionTo('implementation', 'Transition whose durable write rejects'),
        ).rejects.toThrow('controlled driver persistence failure');
        expect(context.state.phase).toBe('implementation');
        expect(recovered!.getState().phase).toBe('implementation');
        expect(context.state.phaseHistory.at(-1)).toMatchObject({
          from: 'planning',
          to: 'implementation',
          reason: 'Transition whose durable write rejects',
        });

        await context.setError('subsequent snapshot persisted');
        persisted = JSON.parse(await readFile(path.join(dumpDir!, 'loop-state.json'), 'utf8')) as {
          phase: string;
          iteration: number;
          currentMilestone: string | null;
          error: string | null;
          phaseHistory: unknown[];
        };
        log(`persisted=${JSON.stringify(persisted)}`);
        expect(persisted).toMatchObject({
          phase: 'implementation',
          iteration: 1,
          currentMilestone: 'M-write-failed',
          error: 'subsequent snapshot persisted',
        });
        expect(persisted.phaseHistory).toHaveLength(2);
        expect(JSON.parse(JSON.stringify(context.state))).toEqual(persisted);
        expect(JSON.parse(JSON.stringify(recovered!.getState()))).toEqual(persisted);
      } finally {
        consoleLog.mockRestore();
      }
    }));

  it('clears active session bookkeeping after a strategy throws', async () => {
    const workspace = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-workspace-'));
    const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'loop-driver-dump-'));
    tempRoots.push(workspace, dumpRoot);

    const driver = new LoopDriver({
      apiBaseUrl: 'http://127.0.0.1:9/api/v1',
      workspace,
      prompt: 'Run a planning campaign',
      dumpDir: dumpRoot,
      statusFilePath: path.join(workspace, 'missing.milestones.org'),
      forceStrategy: 'PLANNING',
      maxIterations: 1,
    });
    const internals = driver as unknown as {
      init(): Promise<void>;
      executeStrategy(decision: unknown): Promise<void>;
      createStrategyContext(decision: unknown): {
        setActiveSessionId(sessionId: string | null): Promise<void>;
      };
    };
    const decision = { strategy: 'PLANNING', reasoning: 'exercise failure cleanup' };

    await internals.init();
    await internals.createStrategyContext(decision).setActiveSessionId('stale-session');
    await internals.executeStrategy(decision);

    expect(driver.getState().phase).toBe('failed');
    expect(driver.getState().activeSessionId).toBeNull();
  });
});
