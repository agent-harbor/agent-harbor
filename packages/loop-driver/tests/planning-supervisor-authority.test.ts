/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Regression coverage for supervisor authority over milestone-file state.
 */

import { appendFileSync, statSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import { describe, expect, it, vi } from 'vitest';

import { setMilestoneStatusInFile } from '@agent-harbor/milestones-file';
import { LoopDriver } from '../src/driver.js';
import { LoopStateMachine } from '../src/state-machine.js';
import { PlanningStrategy } from '../src/strategies/planning.js';
import {
  LoopConfigSchema,
  type CreateTaskRequest,
  type LoopEvent,
  type LoopPhase,
  type LoopState,
  type StrategyExecutionContext,
  type SupervisorDecision,
} from '../src/types.js';

vi.mock('../src/session-events.js', () => ({
  collectSessionEventsWithStatusFallback: vi.fn(
    async ({
      sessionId,
      getSession,
    }: {
      sessionId: string;
      getSession(id: string): Promise<unknown>;
    }) => {
      const session = (await getSession(sessionId)) as { status?: string; events?: unknown[] };
      return {
        events: session.events ?? [],
        finalStatus: session.status ?? 'completed',
      };
    },
  ),
}));

interface TaskCall {
  role: string;
  milestone: string | null;
  iteration: number;
  prompt: string;
}

interface TransitionCall {
  to: LoopPhase;
  reason: string;
  decision?: SupervisorDecision;
}

interface PlanningHarness {
  context: StrategyExecutionContext;
  statusFilePath: string;
  taskCalls: TaskCall[];
  transitions: TransitionCall[];
  decisions: SupervisorDecision[];
  cleanup(): Promise<void>;
}

interface PlanningHarnessOptions {
  coordinatorOutputs?: unknown[];
  reviewerOutputs?: unknown[];
  roleStatuses?: Partial<
    Record<'implementation' | 'coordinator' | 'reviewer' | 'supervisor', string[]>
  >;
  roleEvents?: Partial<
    Record<'implementation' | 'coordinator' | 'reviewer' | 'supervisor', unknown[][]>
  >;
  markCompleteOnImplementation?: boolean;
  initialCompletedMilestones?: string[];
  writeInitialStatusFile?: boolean;
  statusFileTitle?: string;
  maxIterations?: number;
  cancelAfterRole?: TaskCall['role'];
}

type TestLog = (message: string) => void;

const MISSING_SUPERVISOR_ARTIFACT = Symbol('missing-supervisor-artifact');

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

function milestoneFile(ids: string[], title = 'Supervisor Authority Fixture'): string {
  const milestones = ids
    .map(
      (id, index) => `** ${id}: Milestone ${index + 1}
   :PROPERTIES:
   :status: planned
   :custom_note: preserve-${id}
   :END:

   Human-authored =${id}= prose must survive driver updates.

*** Deliverables
    - [ ] Deliver ${id}

*** Verification
    - test_name: verify_${id.toLowerCase()}
      description: Verify ${id}
      status: pending
`,
    )
    .join('\n');

  return `#+TITLE: ${title}

* Document
  :PROPERTIES:
  :next_steps: Execute milestones under supervisor control
  :last_updated: 2026-09-08
  :current_milestone: ${ids[0]}
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Prove supervisor decisions control planning flow
  :related_specs:
  :END:

  Deterministic PlanningStrategy regression fixture.

* Milestones

${milestones}`;
}

function milestoneFromPrompt(prompt: string): string | null {
  return (
    prompt.match(/^## Current Milestone: (\S+)/m)?.[1] ??
    prompt.match(/\bmilestone ([A-Za-z0-9._-]+)(?=[:\s])/i)?.[1] ??
    null
  );
}

async function createPlanningHarness(
  log: TestLog,
  scriptedSupervisorOutputs: unknown[],
  milestoneIds: string[] = ['M1'],
  persistedPhase?: LoopPhase,
  options: PlanningHarnessOptions = {},
): Promise<PlanningHarness> {
  const workspace = await mkdtemp(path.join(os.tmpdir(), 'planning-supervisor-authority-'));
  const statusFilePath = path.join(workspace, 'plan.milestones.org');
  if (options.writeInitialStatusFile !== false) {
    await writeFile(statusFilePath, milestoneFile(milestoneIds, options.statusFileTitle), 'utf8');
  }
  for (const completedMilestone of options.initialCompletedMilestones ?? []) {
    await setMilestoneStatusInFile(statusFilePath, completedMilestone, 'completed');
  }
  if (persistedPhase && !['startup', 'planning', 'completed', 'failed'].includes(persistedPhase)) {
    await setMilestoneStatusInFile(statusFilePath, milestoneIds[0]!, 'completed');
  }
  if (persistedPhase === 'review' || persistedPhase === 'supervision') {
    const outputDir = path.join(workspace, '.ah', 'loop-state', 'agent-outputs');
    await mkdir(outputDir, { recursive: true });
    const coordinatorOutput = options.coordinatorOutputs?.[0] ?? {
      selectedReviewers: ['code-quality'],
      reasoning: 'Persisted reviewer selection',
    };
    await writeFile(
      path.join(outputDir, `${milestoneIds[0]!.toLowerCase()}_coordinator_output.json`),
      typeof coordinatorOutput === 'string' ? coordinatorOutput : JSON.stringify(coordinatorOutput),
      'utf8',
    );
    if (persistedPhase === 'supervision') {
      const reviewerOutput = options.reviewerOutputs?.[0] ?? {
        reviewerType: 'code-quality',
        fixesApplied: [],
        blockingIssues: [],
        warnings: [],
      };
      await writeFile(
        path.join(outputDir, `${milestoneIds[0]!.toLowerCase()}_reviewer_code_quality_output.json`),
        typeof reviewerOutput === 'string' ? reviewerOutput : JSON.stringify(reviewerOutput),
        'utf8',
      );
    }
  }

  const config = LoopConfigSchema.parse({
    apiBaseUrl: 'http://127.0.0.1:9/api/v1',
    workspace,
    prompt: 'Execute the supervisor authority fixture',
    statusFilePath,
    forceStrategy: 'PLANNING',
    maxIterations: options.maxIterations ?? 8,
  });
  const state: LoopState = {
    loopId: 'planning-supervisor-authority',
    phase: persistedPhase ?? 'startup',
    strategy: 'PLANNING',
    iteration: 0,
    currentMilestone:
      persistedPhase && !['startup', 'planning', 'completed', 'failed'].includes(persistedPhase)
        ? milestoneIds[0]!
        : null,
    sessionIds: [],
    activeSessionId: null,
    phaseHistory: [],
    error: null,
    startedAt: new Date(),
    endedAt: null,
  };
  const stateMachine = new LoopStateMachine();
  await stateMachine.initialize(state, true);

  const taskCalls: TaskCall[] = [];
  const transitions: TransitionCall[] = [];
  const decisions: SupervisorDecision[] = [];
  let sessionCounter = 0;
  let supervisorOutputIndex = 0;
  let coordinatorOutputIndex = 0;
  let reviewerOutputIndex = 0;
  const roleStatusIndexes = new Map<string, number>();
  const sessionStatuses = new Map<string, string>();
  const sessionEvents = new Map<string, unknown[]>();

  const apiClient: StrategyExecutionContext['apiClient'] = {
    async createTask(request: CreateTaskRequest) {
      const role = request.labels?.['role'] ?? 'unknown';
      const milestone = milestoneFromPrompt(request.prompt);
      const iteration = Number(request.labels?.['iteration'] ?? '-1');
      taskCalls.push({ role, milestone, iteration, prompt: request.prompt });
      log(`task role=${role} milestone=${milestone ?? '-'} iteration=${iteration}`);
      log(`prompt role=${role}\n${request.prompt}`);

      if (
        role === 'implementation' &&
        milestone &&
        options.markCompleteOnImplementation !== false
      ) {
        await setMilestoneStatusInFile(statusFilePath, milestone, 'completed');
        log(`agent-marked-complete milestone=${milestone}`);
      } else if (role === 'coordinator' && milestone) {
        const output = options.coordinatorOutputs?.[coordinatorOutputIndex++] ?? {
          selectedReviewers: ['code-quality'],
          reasoning: 'Exercise the real review phase',
        };
        await writeFile(
          path.join(
            workspace,
            '.ah',
            'loop-state',
            'agent-outputs',
            `${milestone.toLowerCase()}_coordinator_output.json`,
          ),
          typeof output === 'string' ? output : JSON.stringify(output),
          'utf8',
        );
      } else if (role === 'reviewer' && milestone) {
        const output = options.reviewerOutputs?.[reviewerOutputIndex++] ?? {
          reviewerType: 'code-quality',
          fixesApplied: [],
          blockingIssues: [],
          warnings: [],
        };
        await writeFile(
          path.join(
            workspace,
            '.ah',
            'loop-state',
            'agent-outputs',
            `${milestone.toLowerCase()}_reviewer_code_quality_output.json`,
          ),
          typeof output === 'string' ? output : JSON.stringify(output),
          'utf8',
        );
      } else if (role === 'supervisor' && milestone) {
        const output = scriptedSupervisorOutputs[supervisorOutputIndex++];
        if (output === undefined) {
          throw new Error(`Missing scripted supervisor output for ${milestone}`);
        }
        if (output !== MISSING_SUPERVISOR_ARTIFACT) {
          await writeFile(
            path.join(
              workspace,
              '.ah',
              'loop-state',
              'agent-outputs',
              `${milestone.toLowerCase()}_supervisor_decision.json`,
            ),
            typeof output === 'string' ? output : JSON.stringify(output),
            'utf8',
          );
        }
      }

      sessionCounter += 1;
      const sessionId = `session-${sessionCounter}`;
      const statusIndex = roleStatusIndexes.get(role) ?? 0;
      const configuredStatuses =
        options.roleStatuses?.[role as keyof NonNullable<PlanningHarnessOptions['roleStatuses']>];
      sessionStatuses.set(sessionId, configuredStatuses?.[statusIndex] ?? 'completed');
      const configuredEvents =
        options.roleEvents?.[role as keyof NonNullable<PlanningHarnessOptions['roleEvents']>];
      sessionEvents.set(sessionId, configuredEvents?.[statusIndex] ?? []);
      roleStatusIndexes.set(role, statusIndex + 1);
      return { task_id: `task-${sessionCounter}`, session_ids: [sessionId] };
    },
    async spawnSubSession() {
      throw new Error('Unexpected task-bound sub-session');
    },
    async getSession(id: string) {
      return {
        id,
        status: sessionStatuses.get(id) ?? 'completed',
        events: sessionEvents.get(id) ?? [],
      };
    },
    async cancelSession() {},
    async sendMessage() {
      return { status: 'completed' };
    },
    getSessionEventsUrl(id: string) {
      return `http://127.0.0.1:9/api/v1/sessions/${id}/events`;
    },
  };

  const context: StrategyExecutionContext = {
    config,
    decision: { strategy: 'PLANNING', reasoning: 'Deterministic regression harness' },
    state,
    apiClient,
    recorder: null,
    async transitionTo(to, reason, decision) {
      await stateMachine.transition(to, reason, { decision });
      transitions.push({ to, reason, ...(decision ? { decision } : {}) });
      log(`transition to=${to} decision=${decision ?? '-'} reason=${reason}`);
    },
    emit(event: LoopEvent) {
      if (event.type === 'decision') {
        decisions.push(event.decision);
        log(`decision=${event.decision} reasoning=${event.reasoning}`);
      }
    },
    log,
    async incrementIteration() {
      state.iteration += 1;
      await stateMachine.updateState({ iteration: state.iteration });
      log(`iteration=${state.iteration}`);
    },
    async setCurrentMilestone(milestoneId) {
      state.currentMilestone = milestoneId;
      await stateMachine.updateState({ currentMilestone: milestoneId });
    },
    async addSessionId(sessionId) {
      await stateMachine.addSessionId(sessionId);
    },
    async setActiveSessionId(sessionId) {
      await stateMachine.setActiveSessionId(sessionId);
    },
    async setError(error) {
      state.error = error;
      await stateMachine.updateState({ error });
    },
    async setStrategy(strategy) {
      state.strategy = strategy;
      await stateMachine.updateState({ strategy });
    },
    isCancelled: () =>
      options.cancelAfterRole !== undefined &&
      taskCalls.some(call => call.role === options.cancelAfterRole),
    pauseCheckpoint: async () => true,
    checkAndDeliverFeedback: async () => [],
  };

  return {
    context,
    statusFilePath,
    taskCalls,
    transitions,
    decisions,
    cleanup: () => rm(workspace, { recursive: true, force: true }),
  };
}

function roles(calls: TaskCall[]): string[] {
  return calls.filter(call => call.role !== 'synthesizer').map(call => call.role);
}

async function exerciseProductionRestart(
  log: TestLog,
  directive: 'CONTINUE_DEVELOPMENT' | 'NEW_REVIEW_ROUND',
): Promise<{ persistedState: LoopState; resumedRoles: string[]; finalState: LoopState }> {
  const workspace = await mkdtemp(path.join(os.tmpdir(), 'planning-restart-workspace-'));
  const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'planning-restart-dump-'));
  const statusFilePath = path.join(workspace, 'plan.milestones.org');
  if (directive === 'NEW_REVIEW_ROUND') {
    await writeFile(statusFilePath, milestoneFile(['M1']), 'utf8');
  }

  const taskCalls: TaskCall[] = [];
  const supervisorOutputs = [
    { decision: directive, reasoning: 'Persist this exact next action' },
    { decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Recovered action accepted' },
  ];
  let supervisorOutputIndex = 0;
  let sessionCounter = 0;

  const apiClient: StrategyExecutionContext['apiClient'] = {
    async createTask(request: CreateTaskRequest) {
      const role = request.labels?.['role'] ?? 'unknown';
      const milestone = milestoneFromPrompt(request.prompt);
      const iteration = Number(request.labels?.['iteration'] ?? '-1');
      taskCalls.push({ role, milestone, iteration, prompt: request.prompt });
      log(`restart-task role=${role} milestone=${milestone ?? '-'} iteration=${iteration}`);
      log(`restart-prompt role=${role}\n${request.prompt}`);

      if (role === 'implementation' && milestone) {
        await setMilestoneStatusInFile(statusFilePath, milestone, 'completed');
      } else if (role === 'coordinator' && milestone) {
        const outputPath = path.join(
          workspace,
          '.ah',
          'loop-state',
          'agent-outputs',
          `${milestone.toLowerCase()}_coordinator_output.json`,
        );
        await writeFile(
          outputPath,
          JSON.stringify({
            selectedReviewers: directive === 'NEW_REVIEW_ROUND' ? [] : ['code-quality'],
            reasoning: 'Restart fixture coordinator',
          }),
          'utf8',
        );
      } else if (role === 'reviewer' && milestone) {
        const outputPath = path.join(
          workspace,
          '.ah',
          'loop-state',
          'agent-outputs',
          `${milestone.toLowerCase()}_reviewer_code_quality_output.json`,
        );
        await writeFile(
          outputPath,
          JSON.stringify({
            reviewerType: 'code-quality',
            fixesApplied: [],
            blockingIssues: [],
            warnings: [],
          }),
          'utf8',
        );
      } else if (role === 'supervisor' && milestone) {
        const output = supervisorOutputs[supervisorOutputIndex++];
        if (!output) {
          throw new Error('Missing restart supervisor output');
        }
        const outputPath = path.join(
          workspace,
          '.ah',
          'loop-state',
          'agent-outputs',
          `${milestone.toLowerCase()}_supervisor_decision.json`,
        );
        await writeFile(outputPath, JSON.stringify(output), 'utf8');
      }

      sessionCounter += 1;
      return {
        task_id: `restart-task-${sessionCounter}`,
        session_ids: [`restart-session-${sessionCounter}`],
      };
    },
    async spawnSubSession() {
      throw new Error('Unexpected restart sub-session');
    },
    async getSession(id: string) {
      return { id, status: 'completed' };
    },
    async cancelSession() {},
    async sendMessage() {
      return { status: 'completed' };
    },
    getSessionEventsUrl(id: string) {
      return `http://127.0.0.1:9/api/v1/sessions/${id}/events`;
    },
  };

  const config = LoopConfigSchema.parse({
    apiBaseUrl: 'http://127.0.0.1:9/api/v1',
    workspace,
    prompt: 'Exercise production loop-driver recovery',
    statusFilePath,
    dumpDir: dumpRoot,
    forceStrategy: 'PLANNING',
    maxIterations: 6,
  });
  const driver = new LoopDriver(config);
  const attachApi = (target: LoopDriver) => {
    (target as unknown as { apiClient: StrategyExecutionContext['apiClient'] }).apiClient =
      apiClient;
  };
  attachApi(driver);
  const consoleLog = vi
    .spyOn(console, 'log')
    .mockImplementation((...args: unknown[]) => log(args.map(String).join(' ')));

  try {
    await driver.init();
    // Recovery metadata must exist before the simulated abrupt exit. From
    // this point onward, the test relies only on the state machine's normal
    // transition persistence, exactly as a separate recovery process does.
    await driver.persistState();
    const internals = driver as unknown as {
      createStrategyContext(decision: {
        strategy: 'PLANNING';
        reasoning: string;
      }): StrategyExecutionContext;
    };
    const context = internals.createStrategyContext({
      strategy: 'PLANNING',
      reasoning: 'Restart boundary regression',
    });
    const persistedTransition = context.transitionTo;
    let simulateCrash = false;
    context.transitionTo = async (phase, reason, decision) => {
      if (simulateCrash) {
        throw new Error('simulated abrupt loop-driver exit');
      }
      await persistedTransition(phase, reason, decision);
      if (decision === directive) {
        simulateCrash = true;
        throw new Error('simulated abrupt loop-driver exit');
      }
    };

    await expect(new PlanningStrategy().execute(context)).rejects.toThrow(
      'simulated abrupt loop-driver exit',
    );

    const dumpDir = driver.getDumpDir();
    expect(dumpDir).not.toBeNull();
    const persistedState = JSON.parse(
      await readFile(path.join(dumpDir!, 'loop-state.json'), 'utf8'),
    ) as LoopState;
    expect(persistedState.phase).toBe(
      directive === 'CONTINUE_DEVELOPMENT' ? 'implementation' : 'review',
    );
    expect(persistedState.currentMilestone).toBe('M1');
    expect(persistedState.iteration).toBe(1);

    const callsBeforeRecovery = taskCalls.length;
    const recovered = await LoopDriver.recover(dumpDir!);
    expect(recovered).not.toBeNull();
    attachApi(recovered!);
    const result = await recovered!.run();
    expect(result.success).toBe(true);

    return {
      persistedState,
      resumedRoles: roles(taskCalls.slice(callsBeforeRecovery)),
      finalState: result.state,
    };
  } finally {
    consoleLog.mockRestore();
    await rm(workspace, { recursive: true, force: true });
    await rm(dumpRoot, { recursive: true, force: true });
  }
}

async function exerciseProductionIdlePhaseRecovery(
  log: TestLog,
  phase: 'startup' | 'planning',
): Promise<{ state: LoopState; taskCount: number }> {
  const workspace = await mkdtemp(path.join(os.tmpdir(), 'planning-idle-recovery-workspace-'));
  const dumpRoot = await mkdtemp(path.join(os.tmpdir(), 'planning-idle-recovery-dump-'));
  const statusFilePath = path.join(workspace, 'plan.milestones.org');
  await writeFile(statusFilePath, milestoneFile(['M1']), 'utf8');
  await setMilestoneStatusInFile(statusFilePath, 'M1', 'completed');

  let taskCount = 0;
  const apiClient: StrategyExecutionContext['apiClient'] = {
    async createTask() {
      taskCount += 1;
      throw new Error('Already-complete recovery must not create a task');
    },
    async spawnSubSession() {
      throw new Error('Already-complete recovery must not spawn a sub-session');
    },
    async getSession(id: string) {
      return { id, status: 'completed' };
    },
    async cancelSession() {},
    async sendMessage() {
      return { status: 'completed' };
    },
    getSessionEventsUrl(id: string) {
      return `http://127.0.0.1:9/api/v1/sessions/${id}/events`;
    },
  };
  const config = LoopConfigSchema.parse({
    apiBaseUrl: 'http://127.0.0.1:9/api/v1',
    workspace,
    prompt: 'Recover an already-complete planning run',
    statusFilePath,
    dumpDir: dumpRoot,
    forceStrategy: 'PLANNING',
    maxIterations: 2,
  });
  const driver = new LoopDriver(config);
  const attachApi = (target: LoopDriver) => {
    (target as unknown as { apiClient: StrategyExecutionContext['apiClient'] }).apiClient =
      apiClient;
  };
  attachApi(driver);
  const consoleLog = vi
    .spyOn(console, 'log')
    .mockImplementation((...args: unknown[]) => log(args.map(String).join(' ')));

  try {
    await driver.init();
    if (phase === 'planning') {
      const internals = driver as unknown as {
        createStrategyContext(decision: {
          strategy: 'PLANNING';
          reasoning: string;
        }): StrategyExecutionContext;
      };
      await internals
        .createStrategyContext({
          strategy: 'PLANNING',
          reasoning: 'Persist the planning phase before recovery',
        })
        .transitionTo('planning', 'Persist planning phase for restart regression');
    }
    await driver.persistState();

    const dumpDir = driver.getDumpDir();
    expect(dumpDir).not.toBeNull();
    const recovered = await LoopDriver.recover(dumpDir!);
    expect(recovered).not.toBeNull();
    attachApi(recovered!);
    const result = await recovered!.run();
    expect(result.success).toBe(true);

    return { state: result.state, taskCount };
  } finally {
    consoleLog.mockRestore();
    await rm(workspace, { recursive: true, force: true });
    await rm(dumpRoot, { recursive: true, force: true });
  }
}

describe('PlanningStrategy supervisor authority', () => {
  it('planning_supervisor_continue_overrides_complete_status', () =>
    withUniqueTestLog('planning-supervisor-continue', async log => {
      const harness = await createPlanningHarness(
        log,
        [
          { decision: 'CONTINUE_DEVELOPMENT', reasoning: 'Acceptance rejected' },
          { decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Acceptance granted' },
        ],
        ['M1'],
        undefined,
        {
          roleStatuses: { reviewer: ['failed', 'completed'] },
        },
      );
      try {
        const result = await new PlanningStrategy().execute(harness.context);
        const supervisorPrompts = harness.taskCalls
          .filter(call => call.role === 'supervisor')
          .map(call => call.prompt);

        expect(result.success).toBe(true);
        expect(harness.taskCalls.filter(call => call.role === 'implementation')).toEqual([
          expect.objectContaining({ milestone: 'M1' }),
          expect.objectContaining({ milestone: 'M1' }),
        ]);
        expect(roles(harness.taskCalls)).toEqual([
          'implementation',
          'coordinator',
          'reviewer',
          'supervisor',
          'implementation',
          'coordinator',
          'reviewer',
          'supervisor',
        ]);
        expect(harness.decisions).toEqual(['CONTINUE_DEVELOPMENT', 'DEVELOPMENT_COMPLETE']);
        expect(supervisorPrompts[0]).toContain('### code-quality');
        expect(supervisorPrompts[0]).toContain(
          '- Invalid code-quality review: reviewer session ended with status: failed',
        );
        expect(harness.transitions.filter(transition => transition.to === 'completed')).toEqual([
          expect.objectContaining({ decision: 'DEVELOPMENT_COMPLETE' }),
        ]);
      } finally {
        await harness.cleanup();
      }
    }));

  it('planning_supervisor_new_review_round_skips_implementation', () =>
    withUniqueTestLog('planning-supervisor-new-review', async log => {
      const harness = await createPlanningHarness(
        log,
        [
          { decision: 'NEW_REVIEW_ROUND', reasoning: 'Re-review the integrated state' },
          { decision: 'NEW_REVIEW_ROUND', reasoning: 'Repeat the review round' },
          { decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Re-review accepted' },
        ],
        ['M1'],
        undefined,
        {
          coordinatorOutputs: [{ selectedReviewers: [], reasoning: 'No initial reviewers' }],
          reviewerOutputs: [
            '{ malformed reviewer output',
            {
              reviewerType: 'security',
              fixesApplied: [],
              blockingIssues: [],
              warnings: [],
            },
          ],
        },
      );
      try {
        const result = await new PlanningStrategy().execute(harness.context);
        const supervisorPrompts = harness.taskCalls
          .filter(call => call.role === 'supervisor')
          .map(call => call.prompt);

        expect(result.success).toBe(true);
        expect(roles(harness.taskCalls)).toEqual([
          'implementation',
          'coordinator',
          'supervisor',
          'reviewer',
          'supervisor',
          'reviewer',
          'supervisor',
        ]);
        expect(harness.taskCalls.filter(call => call.role === 'implementation')).toHaveLength(1);
        expect(harness.taskCalls.filter(call => call.role === 'coordinator')).toHaveLength(1);
        expect(harness.taskCalls.filter(call => call.role === 'reviewer')).toHaveLength(2);
        expect(harness.decisions).toEqual([
          'NEW_REVIEW_ROUND',
          'NEW_REVIEW_ROUND',
          'DEVELOPMENT_COMPLETE',
        ]);
        expect(supervisorPrompts[2]).toContain('### code-quality');
        expect(supervisorPrompts[2]).not.toContain('### security');
        expect(supervisorPrompts[2]).toContain(
          '- Invalid code-quality review: reviewerType mismatch: expected code-quality, received security',
        );
        expect(
          harness.transitions.filter(
            transition => transition.to === 'review' && transition.decision === 'NEW_REVIEW_ROUND',
          ),
        ).toHaveLength(2);
        expect(harness.transitions.filter(transition => transition.to === 'completed')).toEqual([
          expect.objectContaining({ decision: 'DEVELOPMENT_COMPLETE' }),
        ]);
      } finally {
        await harness.cleanup();
      }
    }));

  it('planning_supervisor_completion_requires_valid_acceptance', () =>
    withUniqueTestLog('planning-supervisor-valid-acceptance', async log => {
      const harness = await createPlanningHarness(
        log,
        [
          { decision: 'UNRECOGNIZED_COMPLETE', reasoning: 'Must not enter the typed switch' },
          '{ malformed decision JSON',
          'Decision: DEVELOPMENT_COMPLETE\nReasoning: prose is not authoritative',
          {
            decision: 'MILESTONE_COMPLETE',
            reasoning: 'Invalid status updates invalidate the envelope',
            statusUpdates: { deliverablesCompleted: ['not-an-index'] },
          },
          {
            decision: 'MILESTONE_COMPLETE',
            reasoning: 'Unknown fields invalidate the exact envelope',
            unexpected: true,
          },
          { decision: 'MILESTONE_COMPLETE' },
          {
            decision: 'MILESTONE_COMPLETE',
            reasoning: 'M1 accepted with documented status updates',
            statusUpdates: {
              deliverablesCompleted: [0],
              verificationStatus: { verify_m1: 'passing' },
              notes: 'The zero-based first deliverable is verified.',
            },
          },
          { decision: 'MILESTONE_COMPLETE', reasoning: 'Final milestone accepted' },
        ],
        ['M1', 'M2'],
      );
      try {
        const result = await new PlanningStrategy().execute(harness.context);
        const implementationMilestones = harness.taskCalls
          .filter(call => call.role === 'implementation')
          .map(call => call.milestone);
        const supervisorPrompts = harness.taskCalls
          .filter(call => call.role === 'supervisor')
          .map(call => call.prompt);

        expect(result.success).toBe(true);
        expect(result.completedMilestones).toEqual(['M1', 'M2']);
        expect(implementationMilestones).toEqual(['M1', 'M1', 'M1', 'M1', 'M1', 'M1', 'M1', 'M2']);
        expect(harness.decisions).toEqual([
          'CONTINUE_DEVELOPMENT',
          'CONTINUE_DEVELOPMENT',
          'CONTINUE_DEVELOPMENT',
          'CONTINUE_DEVELOPMENT',
          'CONTINUE_DEVELOPMENT',
          'CONTINUE_DEVELOPMENT',
          'MILESTONE_COMPLETE',
          'MILESTONE_COMPLETE',
        ]);
        expect(supervisorPrompts[0]).toContain('"deliverablesCompleted": [0]');
        expect(supervisorPrompts[0]).toContain('"verificationStatus"');
        expect(supervisorPrompts[0]).toContain('"notes"');
        expect(harness.transitions).toContainEqual(
          expect.objectContaining({ to: 'implementation', decision: 'MILESTONE_COMPLETE' }),
        );
        expect(harness.transitions.filter(transition => transition.to === 'completed')).toEqual([
          expect.objectContaining({ decision: 'MILESTONE_COMPLETE' }),
        ]);

        const finalMilestoneFile = await readFile(harness.statusFilePath, 'utf8');
        expect(finalMilestoneFile).toContain(':current_milestone: M2');
        expect(finalMilestoneFile).toContain(':custom_note: preserve-M1');
        expect(finalMilestoneFile).toContain(
          'Human-authored =M1= prose must survive driver updates.',
        );

        const unmanagedBytes = (content: string) =>
          content.replace(/^\s*:status:.*$/gm, '').replace(/^\s*:current_milestone:.*$/gm, '');
        expect(unmanagedBytes(finalMilestoneFile)).toBe(
          unmanagedBytes(milestoneFile(['M1', 'M2'])),
        );
      } finally {
        await harness.cleanup();
      }

      const missingArtifact = await createPlanningHarness(
        log,
        [
          MISSING_SUPERVISOR_ARTIFACT,
          { decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Written artifact accepted' },
        ],
        ['M1'],
        undefined,
        {
          roleEvents: {
            supervisor: [
              [
                JSON.stringify({
                  decision: 'DEVELOPMENT_COMPLETE',
                  reasoning: 'Transcript JSON must not replace the required artifact',
                }),
              ],
              [],
            ],
          },
        },
      );
      try {
        const result = await new PlanningStrategy().execute(missingArtifact.context);
        expect(result.success).toBe(true);
        expect(
          missingArtifact.taskCalls.filter(call => call.role === 'implementation'),
        ).toHaveLength(2);
        expect(missingArtifact.decisions).toEqual(['CONTINUE_DEVELOPMENT', 'DEVELOPMENT_COMPLETE']);
      } finally {
        await missingArtifact.cleanup();
      }

      const initiallyComplete = await createPlanningHarness(log, [], ['M1', 'M2'], undefined, {
        initialCompletedMilestones: ['M1', 'M2'],
      });
      try {
        const result = await new PlanningStrategy().execute(initiallyComplete.context);
        expect(result.success).toBe(true);
        expect(result.completedMilestones).toEqual([]);
        expect(initiallyComplete.taskCalls).toEqual([]);
        expect(initiallyComplete.transitions.map(transition => transition.to)).toEqual([
          'planning',
          'implementation',
          'completed',
        ]);
      } finally {
        await initiallyComplete.cleanup();
      }

      const strategy = new PlanningStrategy();
      for (const options of [
        { writeInitialStatusFile: false },
        { statusFileTitle: 'Synthesized Single-Task Plan' },
      ] satisfies PlanningHarnessOptions[]) {
        const singleTask = await createPlanningHarness(
          log,
          [
            'Decision: DEVELOPMENT_COMPLETE\nReasoning: free-form completion is rejected',
            { decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Structured acceptance' },
          ],
          ['M1'],
          undefined,
          options,
        );
        try {
          const result = await strategy.execute(singleTask.context);
          expect(result.success).toBe(true);
          expect(singleTask.taskCalls.filter(call => call.role === 'implementation')).toHaveLength(
            2,
          );
          expect(singleTask.decisions).toEqual(['CONTINUE_DEVELOPMENT', 'DEVELOPMENT_COMPLETE']);
        } finally {
          await singleTask.cleanup();
        }
      }

      for (const terminalPhase of ['completed', 'failed'] as const) {
        const terminal = await createPlanningHarness(log, [], ['M1'], terminalPhase);
        try {
          const result = await new PlanningStrategy().execute(terminal.context);
          expect(result.success).toBe(terminalPhase === 'completed');
          expect(terminal.taskCalls).toEqual([]);
          expect(terminal.transitions).toEqual([]);
        } finally {
          await terminal.cleanup();
        }
      }
    }));

  it('planning_supervisor_persisted_phase_resumes_authoritative_action', () =>
    withUniqueTestLog('planning-supervisor-persisted-phase', async log => {
      for (const [persistedPhase, expectedRoles] of [
        ['implementation', ['implementation', 'coordinator', 'reviewer', 'supervisor']],
        ['coordination', ['coordinator', 'reviewer', 'supervisor']],
        ['review', ['reviewer', 'supervisor']],
        ['supervision', ['supervisor']],
        ['paused', ['implementation', 'coordinator', 'reviewer', 'supervisor']],
      ] as const) {
        const harness = await createPlanningHarness(
          log,
          [{ decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Recovered action accepted' }],
          ['M1'],
          persistedPhase,
        );
        try {
          const result = await new PlanningStrategy().execute(harness.context);

          expect(result.success).toBe(true);
          expect(roles(harness.taskCalls)).toEqual(expectedRoles);
          expect(harness.transitions.filter(transition => transition.to === 'completed')).toEqual([
            expect.objectContaining({ decision: 'DEVELOPMENT_COMPLETE' }),
          ]);
        } finally {
          await harness.cleanup();
        }
      }

      const coordinatorRetry = await createPlanningHarness(
        log,
        [{ decision: 'DEVELOPMENT_COMPLETE', reasoning: 'Coordinator retry accepted' }],
        ['M1'],
        undefined,
        { roleStatuses: { coordinator: ['failed', 'completed'] } },
      );
      try {
        const result = await new PlanningStrategy().execute(coordinatorRetry.context);
        expect(result.success).toBe(true);
        expect(roles(coordinatorRetry.taskCalls)).toEqual([
          'implementation',
          'coordinator',
          'coordinator',
          'reviewer',
          'supervisor',
        ]);
      } finally {
        await coordinatorRetry.cleanup();
      }

      const cancelled = await createPlanningHarness(log, [], ['M1'], undefined, {
        cancelAfterRole: 'implementation',
      });
      try {
        const result = await new PlanningStrategy().execute(cancelled.context);
        expect(result.success).toBe(false);
        expect(roles(cancelled.taskCalls)).toEqual(['implementation']);
        expect(cancelled.transitions.at(-1)).toEqual(
          expect.objectContaining({ to: 'failed', reason: 'Loop cancelled after implementation' }),
        );
      } finally {
        await cancelled.cleanup();
      }

      const exhausted = await createPlanningHarness(
        log,
        [
          { decision: 'UNKNOWN', reasoning: 'Invalid first decision' },
          { decision: 'UNKNOWN', reasoning: 'Invalid second decision' },
        ],
        ['M1'],
        undefined,
        { maxIterations: 2 },
      );
      try {
        const result = await new PlanningStrategy().execute(exhausted.context);
        expect(result.success).toBe(false);
        expect(result.decision).toBe('CONTINUE_DEVELOPMENT');
        expect(exhausted.transitions.at(-1)).toEqual(
          expect.objectContaining({ to: 'failed', reason: 'Max iterations reached' }),
        );
      } finally {
        await exhausted.cleanup();
      }

      const continued = await exerciseProductionRestart(log, 'CONTINUE_DEVELOPMENT');
      expect(continued.persistedState.currentMilestone).toBe('M1');
      expect(continued.resumedRoles).toEqual([
        'implementation',
        'coordinator',
        'reviewer',
        'supervisor',
      ]);
      expect(continued.finalState.phase).toBe('completed');

      const rereviewed = await exerciseProductionRestart(log, 'NEW_REVIEW_ROUND');
      expect(rereviewed.persistedState.currentMilestone).toBe('M1');
      expect(rereviewed.resumedRoles).toEqual(['reviewer', 'supervisor']);
      expect(rereviewed.finalState.phase).toBe('completed');

      for (const phase of ['startup', 'planning'] as const) {
        const idleRecovery = await exerciseProductionIdlePhaseRecovery(log, phase);
        expect(idleRecovery.taskCount).toBe(0);
        expect(idleRecovery.state.phase).toBe('completed');
      }
    }));
});
