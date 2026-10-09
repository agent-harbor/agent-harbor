/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * A scripted `ah review step` for the review loop's tests.
 *
 * The review loop (`ah-lib/loops/review-fan-out.ts`) composes the machinery
 * one step at a time through `loops/review-steps.ts`. These tests are about
 * the LOOP — which steps it runs, in what order, how many reviewers at once,
 * when it nudges, what it keeps — so the steps are scripted here and the loop
 * is real. What each step does is pinned on the Rust side
 * (`crates/ah-cli/src/review/`) and end to end by
 * `tests/e2e-tests/review-conformance`, which runs the real steps.
 *
 * Mocked in a test with
 * `vi.mock('../loops/review-steps.js', () => import('./review-steps-double.js'))`,
 * and configured through {@link world}.
 */

import type { ReviewerPlan } from '../loops/review-fan-out.js';
import type { ReviewStepContext, StepResult } from '../loops/review-steps.js';

/** One step the loop ran. */
export interface StepCall {
  op: string;
  flags: string[];
  /** The invocation's flags the step was given. */
  commonFlags: string[];
  input: unknown;
  startedAt: number;
  endedAt: number;
}

/** What the scripted run looks like. */
export interface WorldConfig {
  reviewers: string[];
  repoRoot: string;
  runDir: string;
  usesMultiplexer: boolean;
  maxDefaultConcurrent: number | null;
  /** How long a reviewer's launch takes. */
  launchDelayMs: number;
  /** Per-op overrides; return `undefined` to fall back to the default. */
  handlers: Partial<
    Record<string, (call: StepCall) => Promise<StepResult | undefined> | StepResult | undefined>
  >;
}

/** The scripted world, reset by each test. */
export const world = {
  config: undefined as WorldConfig | undefined,
  calls: [] as StepCall[],
  /** Reviewer launches running right now, and the most there ever were. */
  activeLaunches: 0,
  peakLaunches: 0,

  reset(config: Partial<WorldConfig> & Pick<WorldConfig, 'repoRoot' | 'runDir'>): void {
    this.config = {
      reviewers: ['security', 'architecture'],
      usesMultiplexer: false,
      maxDefaultConcurrent: null,
      launchDelayMs: 40,
      handlers: {},
      ...config,
    };
    this.calls = [];
    this.activeLaunches = 0;
    this.peakLaunches = 0;
  },

  /** The steps that ran, by op, in order. */
  ops(): string[] {
    return this.calls.map(call => call.op);
  },

  callsOf(op: string): StepCall[] {
    return this.calls.filter(call => call.op === op);
  },
};

function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms));
}

/** A plan as `prepare --shape=prepared` hands one over. */
export function scriptedPlan(reviewer: string, runDir: string, execPath?: string): ReviewerPlan {
  const workspace = execPath ?? `${runDir}/ws-${reviewer}`;
  return {
    reviewer,
    workspace: {
      execPath: workspace,
      cleanupToken: `token-${reviewer}`,
      workingCopy: 'worktree',
      provider: 'git',
      taskBranch: null,
      baseCommit: null,
    },
    promptFile: `${workspace}/prompts/${reviewer}.prompt.md`,
    archivedPromptFile: `${runDir}/prompts/${reviewer}.prompt.md`,
    outputFile: `${workspace}/ah-review-${reviewer}.json`,
    archivedOutputFile: `${runDir}/reports/ah-review-${reviewer}.json`,
    remotePatchFile: null,
    statusFile: `${runDir}/ah-review-${reviewer}.status`,
    agent: 'claude',
    args: ['claude', '--non-interactive'],
    command: '',
    recordingEnv: [],
    credentialProjection: null,
  };
}

async function defaultStep(call: StepCall): Promise<StepResult> {
  const config = world.config!;
  const input = (call.input ?? {}) as Record<string, unknown>;
  switch (call.op) {
    case 'begin':
      return {
        ok: true,
        empty: false,
        runId: 'scripted-run',
        runDir: config.runDir,
        repoRoot: config.repoRoot,
        reviewers: config.reviewers,
        scopeLabel: 'codebase',
        summary: 'Codebase review over all tracked files',
        launcher: { subcommand: 'claude', maxDefaultConcurrent: config.maxDefaultConcurrent },
        remoteSandbox: false,
        usesMultiplexer: config.usesMultiplexer,
        slow: { thresholdMs: 60 * 60 * 1000, pollMs: 60 * 1000 },
      };
    case 'start':
      return { ok: true, daemonPid: 4242 };
    case 'prepare':
      return {
        ok: true,
        plans: (input.reviewers as string[]).map(reviewer => scriptedPlan(reviewer, config.runDir)),
      };
    case 'launch': {
      world.activeLaunches += 1;
      world.peakLaunches = Math.max(world.peakLaunches, world.activeLaunches);
      await sleep(config.launchDelayMs);
      world.activeLaunches -= 1;
      return {
        ok: true,
        success: true,
        statusCode: 0,
        displayCode: '0',
        sessionTerminated: false,
        reportExists: true,
      };
    }
    case 'check':
      return { ok: true, valid: true };
    case 'accept':
      return { ok: true, passing: true, verdict: 'pass', blockingIssues: 0 };
    case 'merge':
      return {
        ok: true,
        outcome: { kind: 'nothingToMerge' },
        failureMessage: null,
        originalHead: null,
      };
    case 'harvest':
      return {
        ok: true,
        verdicts: ((input.plans as Array<{ reviewer: string }>) ?? []).map(plan => ({
          id: plan.reviewer,
          outcome: 'succeeded',
          narrative: null,
        })),
      };
    case 'finish':
      return { ok: true, outcome: 'succeeded', disposition: 'released' };
    default:
      return { ok: true };
  }
}

/** The double for `tryStep`: records the call, then answers it. */
export async function tryStep(
  context: ReviewStepContext,
  op: string,
  flags: string[] = [],
  input?: unknown,
): Promise<StepResult> {
  const call: StepCall = {
    op,
    flags,
    commonFlags: context.commonFlags,
    input,
    startedAt: Date.now(),
    endedAt: 0,
  };
  world.calls.push(call);
  const override = world.config?.handlers[op];
  const answered = override ? await override(call) : undefined;
  const result = answered ?? (await defaultStep(call));
  call.endedAt = Date.now();
  return result;
}

/** A step that ran and failed. */
export class ReviewStepError extends Error {
  constructor(
    readonly op: string,
    message: string,
  ) {
    super(message);
    this.name = 'ReviewStepError';
  }
}

/** The double for `runStep`. */
export async function runStep(
  context: ReviewStepContext,
  op: string,
  flags: string[] = [],
  input?: unknown,
): Promise<StepResult> {
  const result = await tryStep(context, op, flags, input);
  if (!result.ok) throw new ReviewStepError(op, result.error ?? `${op} failed`);
  return result;
}
