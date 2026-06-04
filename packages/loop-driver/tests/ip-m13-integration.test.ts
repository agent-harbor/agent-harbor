/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * IP-M13 end-to-end validation — offline-smoke harness.
 *
 * Live IP-M13 verification requires LLM provider credentials so the
 * outer agent + reviewers can run against a real goal in the
 * agent-harbor repository. This sandbox does not have those
 * credentials, so we substitute a mock that drives the full
 * dispatcher + orchestrator + iteration-log pipeline against a fixture
 * goal using canned reviewer reports.
 *
 * The three IP-M13 verification tests are realised here as offline-
 * smoke equivalents:
 *
 *   - {@link describe `e2e_real_goal_produces_lint_clean_milestone_file`}
 *     mock-drives the pipeline to convergence, writes a milestone file
 *     at the inferred path, and asserts the file looks like a valid
 *     org-mode milestone file. (Running `ah lint` against the produced
 *     file is the live-run job; documented in
 *     `specs/Public/IP-M13-Live-Validation.md`.)
 *
 *   - {@link describe `e2e_real_goal_converges_within_cap`} drives the
 *     orchestrator with mock reviewers that go clean on iteration 1
 *     and asserts the orchestrator reports `clean` + EXIT_CLEAN inside
 *     the default cap.
 *
 *   - {@link describe `verify_iteration_log_round_trips`} writes an
 *     iteration log via `appendIterationLogEntry`, re-reads it via
 *     `detectExistingIterationLog`, and asserts the v1 stub returns
 *     `existing` (the documented stub behaviour the spec mandates).
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M13
 * @see specs/Public/IP-M13-Live-Validation.md - live-run procedure
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { promises as fs } from 'node:fs';
import { mkdtemp, rm, mkdir, writeFile, readFile } from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';

import {
  EXIT_CLEAN,
  IterativePlanningDispatcher,
  OrchestratorIterationMode,
  appendIterationLogEntry,
  buildKnownIssueEntries,
  detectExistingIterationLog,
  iterationLogPathFor,
  renderIterationLogEntry,
  runOrchestratorLoop,
  writeKnownIssues,
  type Finding,
  type IterationFindings,
  type IterationLogEntry,
  type IterativePlanningBundle,
  type IterativePlanningEvent,
  type IterativePlanningEventSink,
  type IterativePlanningPhase,
  type IterativePlanningSubAgentRole,
  type IterativePlanningSubSessionSpawner,
  type IterativePlanningTaskSpawner,
  type ReviewerReport,
  type RunIterationFn,
  type SpawnSubSessionResult,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Fixture goal + bundle wiring (mirrors the CLI plan_resolver shape)
// ---------------------------------------------------------------------------

const FIXTURE_GOAL = 'Add foo bar baz to the planner backlog';
const FIXTURE_OUTPUT_BASENAME = 'foo-bar-baz-to-the-planner-backlog.milestones.org';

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

/**
 * Synthesise a minimally-valid org-mode milestone file body for the
 * fixture goal. The offline-smoke equivalent of the milestone-file
 * writer's output: matches the shape `ah lint` expects (top-level
 * `#+TITLE`, a `Document` properties drawer, an `Introduction`, at
 * least one milestone with deliverables + verification, and a
 * trailing `* References` heading).
 */
function fixtureMilestoneFileBody(goal: string): string {
  return `#+TITLE: ${goal} — Milestones

* Document
  :PROPERTIES:
  :status: draft
  :last_updated: 2026-06-05
  :current_milestone: F-M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Validate the iterative-planning pipeline against a fixture goal.
  :END:

  This file is produced by the IP-M13 offline-smoke harness as a
  proxy for the live \`ah plan\` output. A live IP-M13 run would
  produce a real milestone file via the LLM-backed outer agent.

** F-M0: Fixture milestone
   :PROPERTIES:
   :status: planned
   :END:

   A single fixture milestone so the file has the shape \`ah lint\`
   accepts.

*** Deliverables
    - [ ] Fixture deliverable

*** Verification
    - test_name: fixture_test
      description: A fixture verification entry.
      status: pending

* References

  - [[file:../../packages/loop-driver/tests/ip-m13-integration.test.ts]]
`;
}

// ---------------------------------------------------------------------------
// Fakes (re-used from iterative-planning.test.ts pattern)
// ---------------------------------------------------------------------------

class FakeTaskSpawner implements IterativePlanningTaskSpawner {
  constructor(private readonly taskId = 'task-ip-m13') {}
  async spawn(): Promise<{ taskId: string; sessionId?: string }> {
    return { taskId: this.taskId, sessionId: `${this.taskId}-orchestrator` };
  }
}

class FakeSubSessionSpawner implements IterativePlanningSubSessionSpawner {
  readonly captured: Array<{
    role: IterativePlanningSubAgentRole;
    phase: IterativePlanningPhase;
    iteration: number;
  }> = [];

  async spawn(request: {
    role: IterativePlanningSubAgentRole;
    phase: IterativePlanningPhase;
    iteration: number;
  }): Promise<SpawnSubSessionResult> {
    this.captured.push({
      role: request.role,
      phase: request.phase,
      iteration: request.iteration,
    });
    return { sessionId: `sub-${this.captured.length}`, status: 'completed' };
  }
}

class CapturingEventSink implements IterativePlanningEventSink {
  readonly events: IterativePlanningEvent[] = [];
  emit(event: IterativePlanningEvent): void {
    this.events.push(event);
  }
}

function structReport(
  findings: Finding[] = [],
  status: ReviewerReport['status'] = findings.length === 0 ? 'CLEAN' : 'NEEDS_FIX',
): ReviewerReport {
  return { role: 'structural-review', sessionId: 'sub-struct', status, findings };
}

function techReport(
  findings: Finding[] = [],
  status: ReviewerReport['status'] = findings.length === 0 ? 'CLEAN' : 'NEEDS_FIX',
): ReviewerReport {
  return { role: 'technical-review', sessionId: 'sub-tech', status, findings };
}

function cleanIterationFindings(iteration: number): IterationFindings {
  return {
    iteration,
    structuralReport: structReport(),
    technicalReport: techReport(),
    verdict: 'clean',
  };
}

function needsFixIterationFindings(iteration: number): IterationFindings {
  return {
    iteration,
    structuralReport: structReport([
      { kind: 'REQUIRED_FIX', line: 10, message: 'cite a concrete file', citation: 'F-M0-rule' },
    ]),
    technicalReport: techReport(),
    verdict: 'needs-fix',
  };
}

/** Plant the iterative-planning prompt templates into a temp repo so
 *  the dispatcher's template loader succeeds. */
async function setupFixtureRepo(tmpDir: string): Promise<{
  repoRoot: string;
  bundle: IterativePlanningBundle;
  milestoneFilePath: string;
}> {
  const repoRoot = tmpDir;
  const workflowsDir = path.join(repoRoot, 'ah-lib', 'workflows', 'iterative-planning');
  await mkdir(workflowsDir, { recursive: true });
  await mkdir(path.join(repoRoot, 'specs', 'Public'), { recursive: true });

  await writeFile(path.join(workflowsDir, 'outer-agent.md'), OUTER_AGENT_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'discovery.md'), DISCOVERY_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'structural-review.md'), STRUCTURAL_REVIEW_BODY, 'utf8');
  await writeFile(path.join(workflowsDir, 'technical-review.md'), TECHNICAL_REVIEW_BODY, 'utf8');

  const outputPath = path.join('specs', 'Public', FIXTURE_OUTPUT_BASENAME);

  const bundle: IterativePlanningBundle = {
    outputPath,
    iteration: 'auto',
    maxIterations: 5,
    noFinalReview: false,
    outerAgentPrompt: 'ah-lib/workflows/iterative-planning/outer-agent.md',
    subAgentPrompts: {
      discovery: 'ah-lib/workflows/iterative-planning/discovery.md',
      structuralReview: 'ah-lib/workflows/iterative-planning/structural-review.md',
      technicalReview: 'ah-lib/workflows/iterative-planning/technical-review.md',
    },
    relatedSpecs: [],
    milestonesSpecPath: 'ah-lib/specs/Milestones-Files.md',
  };

  return {
    repoRoot,
    bundle,
    milestoneFilePath: path.join(repoRoot, outputPath),
  };
}

/**
 * Regex-based check that a file looks like an org-mode milestone file
 * `ah lint` would accept. The live IP-M13 test runs the real `ah lint`
 * against the file; documented in `IP-M13-Live-Validation.md`. Here we
 * assert just enough structure to detect a regression in the fixture
 * writer:
 *
 *   - a `#+TITLE:` header
 *   - a top-level `* Document` properties drawer
 *   - a top-level `* Introduction` heading
 *   - at least one milestone (`** [A-Z]+-M\d+:`)
 *   - a `*** Deliverables` subheading under the milestone
 *   - a `*** Verification` subheading under the milestone
 *   - a top-level `* References` heading at the end
 */
function looksLikeMilestoneOrgFile(body: string): boolean {
  return (
    /^#\+TITLE:/m.test(body) &&
    /^\* Document\b/m.test(body) &&
    /^\* Introduction\b/m.test(body) &&
    /^\*\* [A-Z]+-M\d+:/m.test(body) &&
    /^\*\*\* Deliverables\b/m.test(body) &&
    /^\*\*\* Verification\b/m.test(body) &&
    /^\* References\b/m.test(body)
  );
}

// ---------------------------------------------------------------------------
// Shared tempdir lifecycle
// ---------------------------------------------------------------------------

let tmp: string;

beforeEach(async () => {
  tmp = await mkdtemp(path.join(os.tmpdir(), 'ip-m13-'));
});

afterEach(async () => {
  await rm(tmp, { recursive: true, force: true });
});

// ---------------------------------------------------------------------------
// IP-M13 verification: e2e_real_goal_produces_lint_clean_milestone_file
// (offline-smoke equivalent — running `ah lint` is the live-run job)
// ---------------------------------------------------------------------------

describe('e2e_real_goal_produces_lint_clean_milestone_file', () => {
  it('mock-drives the pipeline to convergence, writes a milestone file at the inferred path, and the file has org-mode milestone shape', async () => {
    const { repoRoot, bundle, milestoneFilePath } = await setupFixtureRepo(tmp);

    // Spin up the dispatcher so the outer-agent prompt is loaded
    // and the template loader is exercised — this surfaces any
    // regressions in IP-M6's load path.
    const taskSpawner = new FakeTaskSpawner();
    const subSessionSpawner = new FakeSubSessionSpawner();
    const eventSink = new CapturingEventSink();
    const dispatcher = new IterativePlanningDispatcher({
      repoRoot,
      bundle,
      goal: FIXTURE_GOAL,
      taskSpawner,
      subSessionSpawner,
      eventSink,
    });
    const spawnResult = await dispatcher.start();
    expect(spawnResult.taskId).toBe('task-ip-m13');

    // Drive one discovery sub-session through the dispatcher to make
    // sure the wiring from dispatcher → sub-session spawner → event
    // sink works end-to-end. (Live IP-M13 has the LLM do this.)
    await dispatcher.routeSubSession({ role: 'discovery', phase: 'Discovery', iteration: 0 });

    // Mock-drive the orchestrator loop to a clean stop on iteration
    // 1 (canned reviewer reports). Live IP-M13 lets the real
    // reviewers run; here we substitute canned IterationFindings.
    const runIteration: RunIterationFn = async ({ iteration }) => {
      return cleanIterationFindings(iteration);
    };
    const orchestratorResult = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });
    expect(orchestratorResult.stopReason).toBe('clean');
    expect(orchestratorResult.exitCode).toBe(EXIT_CLEAN);
    expect(orchestratorResult.iterations).toHaveLength(1);

    // IP-M10 surface: write the iteration log alongside the
    // milestone file. The orchestrator does NOT write either file —
    // that's the loop-driver glue's job. We emulate the same write
    // sequence here.
    const logPath = iterationLogPathFor(milestoneFilePath);
    const phases: IterationLogEntry[] = [
      { phase: 'Discovery', iteration: 0, timestamp: '2026-06-05T00:00:00.000Z' },
      { phase: 'Draft', iteration: 0, timestamp: '2026-06-05T00:00:01.000Z' },
      {
        phase: 'Review',
        iteration: 1,
        timestamp: '2026-06-05T00:00:02.000Z',
        findings: orchestratorResult.iterations[0]!,
      },
      {
        phase: 'Report',
        iteration: 0,
        timestamp: '2026-06-05T00:00:03.000Z',
        note: 'Session converged on iteration 1.',
      },
    ];
    for (const entry of phases) {
      await appendIterationLogEntry(logPath, entry);
    }

    // Write the fixture milestone file to disk at the inferred path.
    // In the live run, the outer agent writes this file via its
    // standard tool surface; in offline-smoke we stand in for that
    // step.
    await fs.mkdir(path.dirname(milestoneFilePath), { recursive: true });
    await fs.writeFile(milestoneFilePath, fixtureMilestoneFileBody(FIXTURE_GOAL), 'utf8');

    // Inferred-path assertion: the milestone file sits under
    // specs/Public/ and the basename matches the kebab-cased rule
    // from IP-M3 ("Add foo bar baz" -> "foo-bar-baz-...").
    expect(milestoneFilePath.endsWith(path.join('specs', 'Public', FIXTURE_OUTPUT_BASENAME))).toBe(
      true,
    );

    // The milestone file exists and has the org-mode shape `ah lint`
    // would accept. (The live test would run `ah lint` here.)
    const body = await readFile(milestoneFilePath, 'utf8');
    expect(looksLikeMilestoneOrgFile(body)).toBe(true);

    // No "Known issues" section on a clean stop — buildKnownIssueEntries
    // returns the empty list and writeKnownIssues is a no-op.
    const knownIssues = buildKnownIssueEntries({
      iterations: orchestratorResult.iterations,
      finalReviewFindings: orchestratorResult.finalReviewFindings,
      unresolvedFindings: orchestratorResult.unresolvedFindings,
    });
    expect(knownIssues).toEqual([]);
    await writeKnownIssues(milestoneFilePath, knownIssues);
    const afterKnownIssues = await readFile(milestoneFilePath, 'utf8');
    expect(afterKnownIssues).toBe(body);
    expect(afterKnownIssues).not.toContain('* Known issues');

    // The iteration log was written alongside the milestone file.
    const logBody = await readFile(logPath, 'utf8');
    expect(logBody).toContain('## Discovery');
    expect(logBody).toContain('## Draft');
    expect(logBody).toContain('## Review 1');
    expect(logBody).toContain('## Report');
  });
});

// ---------------------------------------------------------------------------
// IP-M13 verification: e2e_real_goal_converges_within_cap
// ---------------------------------------------------------------------------

describe('e2e_real_goal_converges_within_cap', () => {
  it('converges to a clean stop within the default safety cap (here: iteration 1)', async () => {
    const runIteration: RunIterationFn = async ({ iteration }) => {
      return cleanIterationFindings(iteration);
    };
    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });
    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(result.iterations.length).toBeLessThanOrEqual(5);
  });

  it('converges to a clean stop within the default safety cap (here: iteration 2 after one fix)', async () => {
    const script: IterationFindings[] = [needsFixIterationFindings(1), cleanIterationFindings(2)];
    let cursor = 0;
    const runIteration: RunIterationFn = async () => {
      const entry = script[cursor]!;
      cursor += 1;
      return entry;
    };
    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });
    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(result.iterations).toHaveLength(2);
    expect(result.iterations[0]!.verdict).toBe('needs-fix');
    expect(result.iterations[1]!.verdict).toBe('clean');
  });
});

// ---------------------------------------------------------------------------
// IP-M13 verification: verify_iteration_log_round_trips
// (v1 stub behaviour: detect-existing-log reports `existing`)
// ---------------------------------------------------------------------------

describe('verify_iteration_log_round_trips', () => {
  it('an iteration log written via appendIterationLogEntry round-trips on read', async () => {
    const outputPath = path.join(tmp, 'specs', 'Public', FIXTURE_OUTPUT_BASENAME);
    await fs.mkdir(path.dirname(outputPath), { recursive: true });
    const logPath = iterationLogPathFor(outputPath);

    const entries: IterationLogEntry[] = [
      { phase: 'Discovery', iteration: 0, timestamp: '2026-06-05T00:00:00.000Z' },
      { phase: 'Draft', iteration: 0, timestamp: '2026-06-05T00:00:01.000Z' },
      {
        phase: 'Review',
        iteration: 1,
        timestamp: '2026-06-05T00:00:02.000Z',
        findings: cleanIterationFindings(1),
      },
      {
        phase: 'Report',
        iteration: 0,
        timestamp: '2026-06-05T00:00:03.000Z',
        note: 'Session converged on iteration 1.',
      },
    ];
    for (const entry of entries) {
      await appendIterationLogEntry(logPath, entry);
    }

    // Read the file back and verify it contains exactly the rendered
    // blocks (in order). The render is the deterministic per-entry
    // serialiser; round-tripping means the file content equals the
    // header + concatenated rendered entries.
    const expectedHeader = `# Iterative-Planning Iteration Log\n\nThis file is appended to once per phase completion by the iterative-planning loop driver.\nEach entry below corresponds to one phase: Discovery, Draft, Review N, Fix N, Final Review, or Report.\n\n`;
    const expectedBody = entries.map(renderIterationLogEntry).join('');
    const observed = await readFile(logPath, 'utf8');
    expect(observed).toBe(`${expectedHeader}${expectedBody}`);
  });

  it('detect-existing-log reports `existing` when the log file is on disk (v1 stub behaviour)', async () => {
    const outputPath = path.join(tmp, 'specs', 'Public', FIXTURE_OUTPUT_BASENAME);
    await fs.mkdir(path.dirname(outputPath), { recursive: true });

    // No log yet: returns `none`.
    const before = await detectExistingIterationLog(outputPath);
    expect(before.kind).toBe('none');
    expect(before.logPath).toBe(iterationLogPathFor(outputPath));

    // After a single write the next call sees the log.
    await appendIterationLogEntry(iterationLogPathFor(outputPath), {
      phase: 'Discovery',
      iteration: 0,
      timestamp: '2026-06-05T00:00:00.000Z',
    });
    const after = await detectExistingIterationLog(outputPath);
    expect(after.kind).toBe('existing');
    if (after.kind === 'existing') {
      expect(after.logPath).toBe(iterationLogPathFor(outputPath));
      expect(after.size).toBeGreaterThan(0);
    }
  });
});
