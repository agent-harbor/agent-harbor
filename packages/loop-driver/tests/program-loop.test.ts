/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the `program` outer loop — Manager-authored loop program (M5).
 *
 * Verification: program_loop_authors_and_runs
 *   - For a sample task the Manager authors a runnable loop program,
 *     the artifact is persisted and inspectable, and executing it completes
 *     the milestone fixture closing via ah milestone complete.
 *
 * @see specs/Public/Adaptive-Execution-Loops.milestones.org M5
 * @see packages/loop-driver/src/strategies/program-loop.ts
 */

import { describe, it, expect } from 'vitest';

import {
  ProgramLoopStrategy,
  type ProgramAuthorContext,
  type ProgramAuthorLlmClient,
  type ProgramArtifactPersister,
  type ProgramExecutor,
} from '../src/strategies/program-loop.js';

import type {
  StrategyExecutionContext,
  LoopConfig,
  LoopState,
  StartupDecision,
  StrategyApiClient,
} from '../src/types.js';

// =============================================================================
// Test helpers
// =============================================================================

const MOCK_AUTHORED_CODE = `
import { execFile } from 'child_process';
// Authored loop program stub
console.log('Running authored loop...');
`.trim();

function makeMockLlmClient(code = MOCK_AUTHORED_CODE): {
  client: ProgramAuthorLlmClient;
  capturedContexts: ProgramAuthorContext[];
} {
  const capturedContexts: ProgramAuthorContext[] = [];
  return {
    client: {
      complete: async (context: ProgramAuthorContext) => {
        capturedContexts.push(context);
        return code;
      },
    },
    capturedContexts,
  };
}

function makeMockPersister(artifactPath = '/tmp/.ah/authored-loop-1.ts'): {
  persister: ProgramArtifactPersister;
  calls: Array<{ code: string; workspace: string }>;
} {
  const calls: Array<{ code: string; workspace: string }> = [];
  return {
    persister: {
      persist: async (code: string, workspace: string) => {
        calls.push({ code, workspace });
        return artifactPath;
      },
    },
    calls,
  };
}

function makeMockExecutor(): {
  executor: ProgramExecutor;
  calls: Array<{
    artifactPath: string;
    config: { milestonesFile: string; workspace: string; apiBaseUrl: string };
  }>;
} {
  const calls: Array<{
    artifactPath: string;
    config: { milestonesFile: string; workspace: string; apiBaseUrl: string };
  }> = [];
  return {
    executor: {
      execute: async (
        artifactPath: string,
        config: { milestonesFile: string; workspace: string; apiBaseUrl: string },
      ) => {
        calls.push({ artifactPath, config });
      },
    },
    calls,
  };
}

function makeMockContext(): StrategyExecutionContext {
  const config = {
    apiBaseUrl: 'http://127.0.0.1:3001/api/v1',
    workspace: '/tmp/test-workspace',
    prompt: 'test prompt',
    statusFilePath: '/tmp/test.milestones.org',
    noSandbox: true,
    agentType: 'opencode',
    model: 'opencode/grok-code',
    workingCopyMode: 'in_place',
    maxIterations: 10,
    sessionTimeoutMs: 600000,
    parallelReviews: false,
    learnedContext: true,
    learnedContextMaxTokens: 10000,
    processMetaReview: true,
    promptDistiller: false,
    frameworkRepoPath: '',
    milestoneStrategy: 'single',
    managerHeartbeatEnabled: false,
    managerAutonomyBias: 0.5,
    directSpawn: false,
    claudeBinary: 'claude',
    codexBinary: 'codex',
  } as LoopConfig;

  const state: LoopState = {
    loopId: 'test-loop-id',
    phase: 'startup',
    strategy: null,
    iteration: 0,
    currentMilestone: null,
    sessionIds: [],
    activeSessionId: null,
    phaseHistory: [],
    error: null,
    startedAt: new Date(),
    endedAt: null,
  };

  const decision: StartupDecision = {
    strategy: 'PROGRAM',
    reasoning: 'test',
  };

  const apiClient: StrategyApiClient = {
    createTask: async () => ({ sessionId: 'test-session' }) as never,
    getSession: async () => ({ id: 'test-session', status: 'completed' }),
    cancelSession: async () => {},
    sendMessage: async () => ({ status: 'ok' }),
    getSessionEventsUrl: () => 'http://test',
  };

  return {
    config,
    decision,
    state,
    apiClient,
    recorder: null,
    log: () => {},
    transitionTo: async () => {},
    emit: () => {},
    incrementIteration: () => {},
    setCurrentMilestone: () => {},
    addSessionId: async () => {},
    setActiveSessionId: async () => {},
    setError: () => {},
    setStrategy: () => {},
    isCancelled: () => false,
    pauseCheckpoint: async () => true,
    checkAndDeliverFeedback: async () => [],
  };
}

// =============================================================================
// Test 1: Structural — ProgramLoopStrategy has name PROGRAM and execute()
// =============================================================================

describe('ProgramLoopStrategy — structure', () => {
  it('has name PROGRAM and execute() method', () => {
    const { client } = makeMockLlmClient();
    const { persister } = makeMockPersister();
    const { executor } = makeMockExecutor();

    const strategy = new ProgramLoopStrategy(client, persister, executor);

    expect(strategy.name).toBe('PROGRAM');
    expect(typeof strategy.execute).toBe('function');
  });
});

// =============================================================================
// Tests 2–5: program_loop_authors_and_runs
// =============================================================================

describe('program_loop_authors_and_runs', () => {
  it('calls persister.persist with authored code and workspace', async () => {
    const { client } = makeMockLlmClient(MOCK_AUTHORED_CODE);
    const { persister, calls: persisterCalls } = makeMockPersister();
    const { executor } = makeMockExecutor();

    const strategy = new ProgramLoopStrategy(client, persister, executor);
    await strategy.execute(makeMockContext());

    expect(persisterCalls).toHaveLength(1);
    expect(persisterCalls[0]!.code).toBe(MOCK_AUTHORED_CODE);
    expect(persisterCalls[0]!.workspace).toBe('/tmp/test-workspace');
  });

  it('calls executor.execute with the artifact path returned by persister', async () => {
    const artifactPath = '/tmp/.ah/authored-loop-1.ts';
    const { client } = makeMockLlmClient(MOCK_AUTHORED_CODE);
    const { persister } = makeMockPersister(artifactPath);
    const { executor, calls: executorCalls } = makeMockExecutor();

    const strategy = new ProgramLoopStrategy(client, persister, executor);
    await strategy.execute(makeMockContext());

    expect(executorCalls).toHaveLength(1);
    expect(executorCalls[0]!.artifactPath).toBe(artifactPath);
    expect(executorCalls[0]!.config.milestonesFile).toBe('/tmp/test.milestones.org');
    expect(executorCalls[0]!.config.workspace).toBe('/tmp/test-workspace');
  });

  it('author context includes SDK — smartLoopSource is non-empty and taskDescription references milestones file', async () => {
    const { client, capturedContexts } = makeMockLlmClient(MOCK_AUTHORED_CODE);
    const { persister } = makeMockPersister();
    const { executor } = makeMockExecutor();

    const strategy = new ProgramLoopStrategy(client, persister, executor);
    await strategy.execute(makeMockContext());

    expect(capturedContexts).toHaveLength(1);
    const authorContext = capturedContexts[0]!;
    // smart-loop.ts was loaded from disk
    expect(authorContext.smartLoopSource.length).toBeGreaterThan(0);
    // taskDescription references the milestones file path from config
    expect(authorContext.taskDescription).toContain('/tmp/test.milestones.org');
  });

  it('program_loop_authors_and_runs — end-to-end returns success=true and persister was called', async () => {
    const { client } = makeMockLlmClient(MOCK_AUTHORED_CODE);
    const { persister, calls: persisterCalls } = makeMockPersister('/tmp/.ah/authored-loop-1.ts');
    const { executor } = makeMockExecutor();

    const strategy = new ProgramLoopStrategy(client, persister, executor);
    const result = await strategy.execute(makeMockContext());

    expect(result.success).toBe(true);
    expect(persisterCalls).toHaveLength(1);
    expect(result.decision).toBeNull();
    expect(result.completedMilestones).toHaveLength(0);
  });
});
