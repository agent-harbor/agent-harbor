/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, afterEach } from 'vitest';
import { mkdtemp, readdir, readFile, rm } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import { LoopDriver } from '../src/driver.js';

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
