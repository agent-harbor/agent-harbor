/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the iterative-planning execution-mode dispatcher (IP-M6).
 *
 * The tests use temporary directories + fake spawners rather than a live
 * REST server. The dispatch logic is what's exercised here; the wiring to
 * REST/SSE is covered by the integration tests under crates/ah-rest-server.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M6 verification
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';

import {
  IterativePlanningDispatcher,
  loadOuterAgentPrompt,
  loadSubAgentPrompt,
  substitutePlaceholders,
  hasPlaceholders,
  looksLikePromptBody,
  CRITICAL_PHASE_FAILURE_EXIT_CODE,
  type IterativePlanningBundle,
  type IterativePlanningEvent,
  type IterativePlanningPhase,
  type IterativePlanningSubAgentRole,
  type IterativePlanningTaskSpawner,
  type IterativePlanningSubSessionSpawner,
  type IterativePlanningEventSink,
  type SpawnSubSessionResult,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Test fixtures
// ---------------------------------------------------------------------------

const OUTER_AGENT_BODY = `# Outer agent

Goal: {{GOAL}}
Output: {{OUTPUT_PATH}}
Mode: {{ITERATION_MODE}}
Max: {{MAX_ITERATIONS}}
Repo: {{REPO_ROOT}}
Specs spec: {{MILESTONES_SPEC_PATH}}
Related: {{RELATED_SPECS}}
`;

const DISCOVERY_BODY = `# Discovery sub-agent

Goal: {{GOAL}}
Repo: {{REPO_ROOT}}
`;

const STRUCTURAL_REVIEW_BODY = `# Structural reviewer

File: {{MILESTONE_FILE_PATH}}
Iteration: {{ITERATION_NUMBER}}
`;

const TECHNICAL_REVIEW_BODY = `# Technical reviewer

File: {{MILESTONE_FILE_PATH}}
Iteration: {{ITERATION_NUMBER}}
`;

/** Writes the four iterative-planning templates into a temporary repo and
 *  returns the resolved bundle that points at them. */
async function setupFixtureRepo(tmpDir: string): Promise<{
  repoRoot: string;
  bundle: IterativePlanningBundle;
}> {
  const repoRoot = tmpDir;
  const workflowsDir = path.join(repoRoot, 'ah-lib', 'workflows', 'iterative-planning');
  await mkdir(workflowsDir, { recursive: true });

  await writeFile(path.join(workflowsDir, 'outer-agent.md'), OUTER_AGENT_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'discovery.md'), DISCOVERY_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'structural-review.md'), STRUCTURAL_REVIEW_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'technical-review.md'), TECHNICAL_REVIEW_BODY, 'utf8');

  const bundle: IterativePlanningBundle = {
    outputPath: 'specs/Public/Demo.milestones.org',
    iteration: 'auto',
    maxIterations: 5,
    noFinalReview: false,
    outerAgentPrompt: 'ah-lib/workflows/iterative-planning/outer-agent.md',
    subAgentPrompts: {
      discovery: 'ah-lib/workflows/iterative-planning/discovery.md',
      structuralReview: 'ah-lib/workflows/iterative-planning/structural-review.md',
      technicalReview: 'ah-lib/workflows/iterative-planning/technical-review.md',
    },
    relatedSpecs: ['specs/Public/Foo.md', 'specs/Public/Bar.md'],
    milestonesSpecPath: 'ah-lib/specs/Milestones-Files.md',
  };

  return { repoRoot, bundle };
}

// ---------------------------------------------------------------------------
// Fake spawners + event sink
// ---------------------------------------------------------------------------

interface CapturedSpawn {
  prompt: string;
  goal: string;
  bundle: IterativePlanningBundle;
  labels?: Record<string, string>;
}

class FakeTaskSpawner implements IterativePlanningTaskSpawner {
  readonly captured: CapturedSpawn[] = [];

  constructor(private readonly taskId = 'task-fixture-1') {}

  async spawn(request: {
    prompt: string;
    goal: string;
    bundle: IterativePlanningBundle;
    labels?: Record<string, string>;
  }): Promise<{ taskId: string; sessionId?: string }> {
    const captured: CapturedSpawn = {
      prompt: request.prompt,
      goal: request.goal,
      bundle: request.bundle,
    };
    if (request.labels !== undefined) {
      captured.labels = request.labels;
    }
    this.captured.push(captured);
    return { taskId: this.taskId, sessionId: `${this.taskId}-orchestrator` };
  }
}

interface CapturedSubSession {
  taskId: string;
  role: IterativePlanningSubAgentRole;
  prompt: string;
  phase: IterativePlanningPhase;
  iteration: number;
}

class FakeSubSessionSpawner implements IterativePlanningSubSessionSpawner {
  readonly captured: CapturedSubSession[] = [];
  /** Override result per call. Defaults to `completed`. */
  results: SpawnSubSessionResult[] = [];

  async spawn(request: {
    taskId: string;
    role: IterativePlanningSubAgentRole;
    prompt: string;
    phase: IterativePlanningPhase;
    iteration: number;
  }): Promise<SpawnSubSessionResult> {
    this.captured.push({
      taskId: request.taskId,
      role: request.role,
      prompt: request.prompt,
      phase: request.phase,
      iteration: request.iteration,
    });
    const idx = this.captured.length - 1;
    const override = this.results[idx];
    if (override) return override;
    return { sessionId: `sub-${idx + 1}`, status: 'completed' };
  }
}

class CapturingEventSink implements IterativePlanningEventSink {
  readonly events: IterativePlanningEvent[] = [];
  emit(event: IterativePlanningEvent): void {
    this.events.push(event);
  }
}

// ---------------------------------------------------------------------------
// Unit tests: template loader + substitution
// ---------------------------------------------------------------------------

describe('substitutePlaceholders', () => {
  it('substitutes every {{NAME}} marker for which a value is supplied', () => {
    const out = substitutePlaceholders('Hello {{NAME}}, mode={{MODE}}', {
      GOAL: 'unused',
      ITERATION_MODE: 'auto',
    } as Record<string, string>);
    // Unknown placeholders are left in place.
    expect(out).toBe('Hello {{NAME}}, mode={{MODE}}');
  });

  it('honours optional whitespace inside braces', () => {
    const out = substitutePlaceholders('A={{ GOAL }}, B={{OUTPUT_PATH}}', {
      GOAL: 'plan-x',
      OUTPUT_PATH: 'path/to/file',
    });
    expect(out).toBe('A=plan-x, B=path/to/file');
  });

  it('hasPlaceholders detects unresolved placeholders', () => {
    expect(hasPlaceholders('Goal={{GOAL}}')).toBe(true);
    expect(hasPlaceholders('no placeholders here')).toBe(false);
  });

  it('looksLikePromptBody distinguishes paths from prompt bodies', () => {
    expect(looksLikePromptBody('ah-lib/workflows/x.md')).toBe(false);
    expect(looksLikePromptBody('# A pre-substituted prompt\n\nWith multiple lines.')).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// IP-M6 verification: test_loop_driver_loads_outer_agent_prompt
// ---------------------------------------------------------------------------

describe('test_loop_driver_loads_outer_agent_prompt', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'ip-loader-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('loads the outer-agent prompt from disk and substitutes bundle placeholders', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);

    const prompt = await loadOuterAgentPrompt(bundle, {
      repoRoot,
      values: {
        GOAL: 'Plan iterative-planning IP-M6',
        OUTPUT_PATH: bundle.outputPath,
        ITERATION_MODE: bundle.iteration,
        MAX_ITERATIONS: '5',
        REPO_ROOT: repoRoot,
        MILESTONES_SPEC_PATH: bundle.milestonesSpecPath,
        RELATED_SPECS: bundle.relatedSpecs?.join(', '),
      },
    });

    expect(prompt).toContain('Goal: Plan iterative-planning IP-M6');
    expect(prompt).toContain('Output: specs/Public/Demo.milestones.org');
    expect(prompt).toContain('Mode: auto');
    expect(prompt).toContain('Max: 5');
    expect(prompt).toContain('Repo: ' + repoRoot);
    expect(prompt).toContain('Specs spec: ah-lib/specs/Milestones-Files.md');
    expect(prompt).toContain('Related: specs/Public/Foo.md, specs/Public/Bar.md');
    // No unresolved markers should remain.
    expect(hasPlaceholders(prompt)).toBe(false);
  });

  it('returns a pre-substituted prompt verbatim when the bundle carries the body inline', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const preSubstituted = '# Already filled\n\nGoal: hello world\nMode: 1\n';

    const preBundle: IterativePlanningBundle = {
      ...bundle,
      outerAgentPrompt: preSubstituted,
    };

    const prompt = await loadOuterAgentPrompt(preBundle, {
      repoRoot,
      values: { GOAL: 'should-not-replace-anything' },
    });

    // No placeholders to substitute → returned as-is.
    expect(prompt).toBe(preSubstituted);
  });

  it('dispatcher.start() substitutes placeholders and forwards the prompt to the task spawner', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-A');
    const subSessionSpawner = new FakeSubSessionSpawner();
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'Build the IP-M6 dispatcher',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    const result = await dispatcher.start();
    expect(result.taskId).toBe('task-A');
    expect(taskSpawner.captured).toHaveLength(1);

    const spawned = taskSpawner.captured[0];
    expect(spawned).toBeDefined();
    expect(spawned!.prompt).toContain('Goal: Build the IP-M6 dispatcher');
    expect(spawned!.prompt).toContain('Mode: auto');
    expect(spawned!.prompt).toContain('Max: 5');
    expect(spawned!.labels).toEqual({
      'loop-driver': 'true',
      'execution-mode': 'iterative-planning',
    });

    // Initial Discovery phase event should be on the stream already.
    expect(eventSink.events.some(e => e.type === 'iterative_planning_phase')).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// IP-M6 verification: test_loop_driver_routes_subagent_roles
// ---------------------------------------------------------------------------

describe('test_loop_driver_routes_subagent_roles', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'ip-roles-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('loadSubAgentPrompt routes each role to the right template file', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);

    const discovery = await loadSubAgentPrompt(bundle, 'discovery', { repoRoot });
    expect(discovery).toContain('# Discovery sub-agent');

    const structural = await loadSubAgentPrompt(bundle, 'structural-review', {
      repoRoot,
      values: { MILESTONE_FILE_PATH: 'specs/X.org', ITERATION_NUMBER: '2' },
    });
    expect(structural).toContain('# Structural reviewer');
    expect(structural).toContain('File: specs/X.org');
    expect(structural).toContain('Iteration: 2');

    const technical = await loadSubAgentPrompt(bundle, 'technical-review', {
      repoRoot,
      values: { MILESTONE_FILE_PATH: 'specs/X.org', ITERATION_NUMBER: '3' },
    });
    expect(technical).toContain('# Technical reviewer');
    expect(technical).toContain('Iteration: 3');
  });

  it('dispatcher.routeSubSession() picks the correct template per role and forwards it to the sub-session spawner', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-B');
    const subSessionSpawner = new FakeSubSessionSpawner();
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'demo goal',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    await dispatcher.start();

    await dispatcher.routeSubSession({ role: 'discovery' });
    await dispatcher.routeSubSession({ role: 'structural-review', iteration: 1 });
    await dispatcher.routeSubSession({ role: 'technical-review', iteration: 1 });

    expect(subSessionSpawner.captured).toHaveLength(3);
    expect(subSessionSpawner.captured[0]!.role).toBe('discovery');
    expect(subSessionSpawner.captured[0]!.prompt).toContain('# Discovery sub-agent');
    expect(subSessionSpawner.captured[0]!.phase).toBe('Discovery');

    expect(subSessionSpawner.captured[1]!.role).toBe('structural-review');
    expect(subSessionSpawner.captured[1]!.prompt).toContain('# Structural reviewer');
    expect(subSessionSpawner.captured[1]!.phase).toBe('Review');
    expect(subSessionSpawner.captured[1]!.iteration).toBe(1);

    expect(subSessionSpawner.captured[2]!.role).toBe('technical-review');
    expect(subSessionSpawner.captured[2]!.prompt).toContain('# Technical reviewer');
    expect(subSessionSpawner.captured[2]!.phase).toBe('Review');
  });
});

// ---------------------------------------------------------------------------
// IP-M6 verification: e2e_loop_driver_iterative_planning_phase_events
// ---------------------------------------------------------------------------

describe('e2e_loop_driver_iterative_planning_phase_events', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'ip-e2e-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('produces phase events for Discovery, Draft, Review, Fix, FinalReview, Report', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-e2e');
    const subSessionSpawner = new FakeSubSessionSpawner();
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'tiny e2e goal',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    // Drive the orchestrator's phase progression manually. The dispatcher
    // surfaces Discovery / Review / FinalReview internally; Draft / Fix /
    // Report are orchestrator-side and are recorded via `recordPhase` (the
    // real orchestrator posts these as events to the task stream, which
    // the driver forwards back through `recordPhase`).

    // Phase A — Discovery (dispatcher emits this from start())
    await dispatcher.start();

    // Orchestrator runs the discovery sub-agent.
    await dispatcher.routeSubSession({ role: 'discovery' });

    // Phase B — Draft
    dispatcher.recordPhase('Draft', { iteration: 0 });

    // Phase C — Review (iteration 1, two reviewers in parallel)
    await dispatcher.routeSubSession({ role: 'structural-review', iteration: 1 });
    await dispatcher.routeSubSession({ role: 'technical-review', iteration: 1 });

    // Phase D — Fix
    dispatcher.recordPhase('Fix', { iteration: 1 });

    // Phase E — FinalReview
    await dispatcher.routeSubSession({
      role: 'structural-review',
      phase: 'FinalReview',
      iteration: 2,
    });

    // Phase F — Report (terminal)
    dispatcher.recordPhase('Report', { iteration: 0 });

    const phases = eventSink.events
      .filter(e => e.type === 'iterative_planning_phase')
      .map(e => e.phase);

    expect(phases).toContain('Discovery');
    expect(phases).toContain('Draft');
    expect(phases).toContain('Review');
    expect(phases).toContain('Fix');
    expect(phases).toContain('FinalReview');
    expect(phases).toContain('Report');

    const result = dispatcher.result();
    expect(result.status).toBe('completed');
    expect(result.exitCode).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// IP-M6 verification: test_loop_driver_critical_phase_failure_fails_task
// ---------------------------------------------------------------------------

describe('test_loop_driver_critical_phase_failure_fails_task', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'ip-fail-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('a discovery sub-session failure fails the task with exit code 3', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-fail');
    const subSessionSpawner = new FakeSubSessionSpawner();
    subSessionSpawner.results = [
      { sessionId: 'sub-discovery-1', status: 'failed', error: 'LLM provider unreachable' },
    ];
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'critical failure scenario',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    await dispatcher.start();
    const result = await dispatcher.routeSubSession({ role: 'discovery' });
    expect(result.status).toBe('failed');

    const dispatcherResult = dispatcher.result();
    expect(dispatcherResult.status).toBe('failed');
    expect(dispatcherResult.exitCode).toBe(CRITICAL_PHASE_FAILURE_EXIT_CODE);
    expect(dispatcherResult.error).toContain('LLM provider unreachable');

    const failureEvents = eventSink.events.filter(
      e => e.type === 'iterative_planning_subsession_failure',
    );
    expect(failureEvents).toHaveLength(1);
    expect(failureEvents[0]!.failedTask).toBe(true);
    expect(failureEvents[0]!.phase).toBe('Discovery');
  });

  it('a review sub-session failure is reported as an event but does NOT fail the task', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-soft-fail');
    const subSessionSpawner = new FakeSubSessionSpawner();
    // First call (discovery) succeeds; second call (structural-review) fails.
    subSessionSpawner.results = [
      { sessionId: 'sub-discovery-1', status: 'completed' },
      { sessionId: 'sub-struct-1', status: 'failed', error: 'reviewer timeout' },
    ];
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'soft failure scenario',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    await dispatcher.start();
    await dispatcher.routeSubSession({ role: 'discovery' });
    dispatcher.recordPhase('Draft', { iteration: 0 });
    const reviewResult = await dispatcher.routeSubSession({
      role: 'structural-review',
      iteration: 1,
    });

    expect(reviewResult.status).toBe('failed');

    const finalResult = dispatcher.result();
    // Review-phase failure does NOT mark the task as failed — the
    // orchestrator decides whether to retry (per IP-M8).
    expect(finalResult.status).toBe('completed');
    expect(finalResult.exitCode).toBe(0);

    const failureEvents = eventSink.events.filter(
      e => e.type === 'iterative_planning_subsession_failure',
    );
    expect(failureEvents).toHaveLength(1);
    expect(failureEvents[0]!.failedTask).toBe(false);
    expect(failureEvents[0]!.phase).toBe('Review');
  });

  it('a spawner that throws is treated as a critical-phase failure when in Discovery', async () => {
    const { repoRoot, bundle } = await setupFixtureRepo(tmpDir);
    const taskSpawner = new FakeTaskSpawner('task-throw');
    const subSessionSpawner: IterativePlanningSubSessionSpawner = {
      spawn: () => Promise.reject(new Error('REST backend rejected sub-session request')),
    };
    const eventSink = new CapturingEventSink();

    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: 'thrown error scenario',
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });

    await dispatcher.start();
    await expect(dispatcher.routeSubSession({ role: 'discovery' })).rejects.toThrow(
      'REST backend rejected sub-session request',
    );

    const finalResult = dispatcher.result();
    expect(finalResult.status).toBe('failed');
    expect(finalResult.exitCode).toBe(CRITICAL_PHASE_FAILURE_EXIT_CODE);

    const failureEvents = eventSink.events.filter(
      e => e.type === 'iterative_planning_subsession_failure',
    );
    expect(failureEvents).toHaveLength(1);
    expect(failureEvents[0]!.phase).toBe('Discovery');
  });
});
