/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The step script of the shipped implement graphs (GW5), step by step, against
 * real files: real milestone plans, real report and decision files, the real
 * prompt templates under `ah-lib/`, and the COMMITTED bundle run by `node` the
 * way a script node runs it — with an environment built from nothing but a
 * `PATH`.
 *
 * The stand-ins are the step's two reaches outside its files — the closure
 * gate (`ah review milestone`) and the milestone log (`ah milestone record`):
 * `runStep` takes them as parameters, and most cases pass recorders so they
 * can say whether, and with what, each RAN. That is justified because what the
 * gate checks is covered against the real `ah` binary
 * (`tests/unified-e2e/tests/plan_implement_e2e.rs`), `ah milestone record` is
 * the server's own writer (`crates/ah-cli` tests), and the graph run in
 * `e2e_gw_rigid_smart_behavioral_parity` runs both for real through these very
 * steps. The default tools (`runGate`, `recordEntry`) are exercised here
 * against real executables standing in for a passing and a refusing `ah`.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import {
  recordEntry,
  runGate,
  runStep,
  type EntryType,
  type GateOutcome,
  type StepTemplates,
} from '../loops/graph/implement-steps.js';
import {
  MAX_REVIEW_ROUNDS,
  MILESTONE_TEMPLATES,
  REVIEW_HARNESS_ASSET,
  REVIEW_LENSES,
  WIDEN_REVIEW_CEILING,
} from '../loops/milestone-loop-core.js';
import { guidanceSection } from '../loops/refinement.js';
import { readAhLibAsset, renderReviewHarness, renderWorkflowTemplate } from '../loops/utils.js';

const AH_LIB = path.resolve(__dirname, '..');
const BUNDLE = path.join(AH_LIB, 'workflows', 'graphs', 'implement', 'implement-steps.mjs');

const PLAN = `#+TITLE: Fixture

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [X] Initialize the repository
    - [ ] Wire the build

*** Verification
    - test_name: test_bootstrap
      description: it builds
      status: pending
`;

let tmp: string;
let plan: string;
let log: string;
let previousLibDir: string | undefined;

function templates(): StepTemplates {
  return {
    implementation: readAhLibAsset('workflows', ...MILESTONE_TEMPLATES.implementation.split('/')),
    coordination: readAhLibAsset('workflows', ...MILESTONE_TEMPLATES.coordination.split('/')),
    review: readAhLibAsset('workflows', ...MILESTONE_TEMPLATES.review.split('/')),
    supervision: readAhLibAsset('workflows', ...MILESTONE_TEMPLATES.supervision.split('/')),
    heartbeat: readAhLibAsset('workflows', ...MILESTONE_TEMPLATES.heartbeat.split('/')),
    harness: readAhLibAsset(...REVIEW_HARNESS_ASSET),
  };
}

const milestone = { id: 'M0', name: 'Bootstrap', status: 'planned' };
const campaign = { loop: 'smart', agent: 'claude', milestoneStrategy: 'single' };

/** A milestone-log recorder: every entry a step asked to record, in order. */
function entryRecorder(warning = '') {
  const entries: Array<{
    binary: string;
    type: EntryType;
    id: string;
    payload: Record<string, unknown>;
  }> = [];
  const record = (
    binary: string,
    type: EntryType,
    id: string,
    payload: Record<string, unknown>,
  ) => {
    entries.push({ binary, type, id, payload });
    return warning;
  };
  return { entries, record };
}

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-graph-steps-'));
  plan = path.join(tmp, 'plan.milestones.org');
  fs.writeFileSync(plan, PLAN);
  log = path.join(tmp, 'test.log');
  previousLibDir = process.env.AH_LIB_DIR;
  process.env.AH_LIB_DIR = AH_LIB;
});

afterEach(() => {
  if (previousLibDir === undefined) delete process.env.AH_LIB_DIR;
  else process.env.AH_LIB_DIR = previousLibDir;
  fs.rmSync(tmp, { recursive: true, force: true });
});

function write(file: string, value: unknown): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, typeof value === 'string' ? value : JSON.stringify(value));
}

describe('prepare', () => {
  it("renders every phase's prompt byte-for-byte as the script loop renders it", async () => {
    const workDir = path.join(tmp, '.ah', 'implement');
    const out = await runStep({
      step: 'prepare',
      file: plan,
      workDir,
      milestone,
      iteration: 2,
      guidance: 'focus on the parser',
      reviewers: 3,
      templates: templates(),
    });
    const dir = `${workDir}/M0/iteration-2`;
    // The script loop's own rendering, through the functions it calls.
    expect(out['implementation']).toBe(
      renderWorkflowTemplate('milestone-execution/implementation.md', {
        MILESTONE_ID: 'M0',
        MILESTONE_NAME: 'Bootstrap',
        MILESTONE_FILE: plan,
        GUIDANCE: guidanceSection('focus on the parser'),
      }),
    );
    expect(out['coordination']).toBe(
      renderWorkflowTemplate('milestone-execution/coordination.md', {
        MILESTONE_ID: 'M0',
        MILESTONE_FILE: plan,
      }),
    );
    const reviewers = out['reviewers'] as Array<{ key: string; number: number; prompt: string }>;
    expect(reviewers.map(r => [r.key, r.number])).toEqual([
      ['reviewer-1', 1],
      ['reviewer-2', 2],
      ['reviewer-3', 3],
    ]);
    reviewers.forEach((reviewer, i) => {
      expect(reviewer.prompt).toBe(
        renderReviewHarness(
          `${dir}/review-${i + 1}.json`,
          renderWorkflowTemplate('milestone-execution/review.md', {
            MILESTONE_ID: 'M0',
            MILESTONE_FILE: plan,
            REVIEW_LENS: REVIEW_LENSES[i % REVIEW_LENSES.length],
            WORKSPACE: '',
          }),
        ),
      );
    });
    expect(out['supervisor']).toBe(
      renderWorkflowTemplate('milestone-execution/supervision.md', {
        MILESTONE_ID: 'M0',
        REVIEW_PATHS: [1, 2, 3].map(n => `- \`${dir}/review-${n}.json\``).join('\n'),
        MERGE_REPORT:
          'The reviewers worked in this checkout, so anything they fixed is already here.',
        OUTPUT_PATH: `${dir}/supervisor.json`,
      }),
    );
    expect(out['reviewFiles']).toEqual([1, 2, 3].map(n => path.resolve(`${dir}/review-${n}.json`)));
    expect(out['supervisorFile']).toBe(path.join(workDir, 'M0', 'iteration-2', 'supervisor.json'));
    expect(out['heartbeatFile']).toBe(path.join(workDir, 'M0', 'iteration-2', 'heartbeat.json'));
  });

  it('refuses a template that would leave a placeholder behind', async () => {
    await expect(
      runStep({
        step: 'prepare',
        file: plan,
        workDir: tmp,
        milestone,
        iteration: 1,
        guidance: '',
        reviewers: 1,
        templates: { ...templates(), coordination: 'Coordinate {{MILESTONE_ID}} by {{DEADLINE}}' },
      }),
    ).rejects.toThrow(/DEADLINE/);
  });
});

describe('decide', () => {
  let log = entryRecorder();
  beforeEach(() => {
    log = entryRecorder();
  });
  const decide = (round: number) =>
    runStep(
      {
        step: 'decide',
        milestone,
        iteration: 2,
        supervisorFile: path.join(tmp, 'supervisor.json'),
        reviewFiles: [path.join(tmp, 'review-1.json'), path.join(tmp, 'review-2.json')],
        round,
        ahBinary: '/bin/ah',
      },
      { record: log.record },
    );

  it('reads the decision, keeps the raw one, and counts the reports', async () => {
    write(path.join(tmp, 'supervisor.json'), { action: 'complete', rationale: 'all green' });
    write(path.join(tmp, 'review-1.json'), {
      fixes_applied: [{ description: 'a' }, { description: 'b' }],
      blocking_issues: [{ description: 'c' }],
      warnings: [],
    });
    write(path.join(tmp, 'review-2.json'), 'not json');
    const out = await decide(1);
    expect(out['read']).toEqual({ action: 'COMPLETE', rationale: 'all green' });
    expect(out['decision']).toEqual({ action: 'COMPLETE', rationale: 'all green' });
    expect(out['action']).toBe('COMPLETE');
    expect(out['again']).toBe(false);
    expect(out['nextRound']).toBe(2);
    expect(out['summary']).toEqual({ fixes: 2, blocking: 1, warnings: 0, unreadable: 1 });
    // Logged as the script loop logs it.
    expect(log.entries).toEqual([
      {
        binary: '/bin/ah',
        type: 'supervisor_decision',
        id: 'M0',
        payload: { iteration: 2, reviewRound: 1, action: 'COMPLETE', rationale: 'all green' },
      },
    ]);
    expect(out['recordWarning']).toBe('');
  });

  it('reads a missing or unrecognised decision as CONTINUE, never as COMPLETE', async () => {
    expect((await decide(1))['action']).toBe('CONTINUE');
    write(path.join(tmp, 'supervisor.json'), { action: 'SHIP_IT' });
    expect((await decide(1))['decision']).toEqual({ action: 'CONTINUE' });
  });

  it('allows another review round until the cap, then re-implements', async () => {
    write(path.join(tmp, 'supervisor.json'), { action: 'NEW_REVIEW_ROUND', rationale: 'thin' });
    for (let round = 1; round < MAX_REVIEW_ROUNDS; round++) {
      const out = await decide(round);
      expect(out['again']).toBe(true);
      expect(out['exhausted']).toBe(false);
      expect(out['action']).toBe('NEW_REVIEW_ROUND');
    }
    const last = await decide(MAX_REVIEW_ROUNDS);
    expect(last['again']).toBe(false);
    expect(last['exhausted']).toBe(true);
    // The supervisor's own words are still recorded; what the loop acts on is
    // CONTINUE.
    expect(last['read']).toEqual({ action: 'NEW_REVIEW_ROUND', rationale: 'thin' });
    expect(last['decision']).toEqual({ action: 'CONTINUE' });
    // Every round's decision is logged, the capped one in the supervisor's words.
    expect(log.entries.map(e => [e.payload['reviewRound'], e.payload['action']])).toEqual(
      Array.from({ length: MAX_REVIEW_ROUNDS }, (_, i) => [i + 1, 'NEW_REVIEW_ROUND']),
    );
  });
});

describe('close', () => {
  function recorder(outcome: GateOutcome) {
    const calls: string[][] = [];
    const gate = (binary: string, id: string, file: string): GateOutcome => {
      calls.push([binary, id, file]);
      return outcome;
    };
    return { calls, gate };
  }
  const base = {
    step: 'close' as const,
    file: '/plan.org',
    milestone,
    campaign,
    ahBinary: '/bin/ah',
    maxIterations: 3,
  };

  it('runs the gate only when the supervisor recommended COMPLETE, and logs a closure', async () => {
    const passing = recorder({ ran: true, passed: true, report: 'ok', refusal: '' });
    const log = entryRecorder();
    for (const action of ['CONTINUE', 'NEW_REVIEW_ROUND']) {
      const out = await runStep(
        { ...base, action, iteration: 1 },
        { gate: passing.gate, record: log.record },
      );
      expect(out['closed']).toBe(false);
      expect(out['done']).toBe(false);
      expect((out['gate'] as GateOutcome).ran).toBe(false);
    }
    expect(passing.calls).toEqual([]);
    expect(log.entries).toEqual([]);
    const out = await runStep(
      { ...base, action: 'COMPLETE', iteration: 1 },
      { gate: passing.gate, record: log.record },
    );
    expect(passing.calls).toEqual([['/bin/ah', 'M0', '/plan.org']]);
    expect(out).toMatchObject({ closed: true, done: true, nextIteration: 2, recordWarning: '' });
    expect(log.entries).toEqual([
      {
        binary: '/bin/ah',
        type: 'milestone_completed',
        id: 'M0',
        payload: { loop: 'smart', iterations: 1 },
      },
    ]);
  });

  it('keeps working after a refusal, and is done on the last iteration either way', async () => {
    const refusing = recorder({ ran: true, passed: false, report: '', refusal: 'exited 1' });
    const log = entryRecorder();
    const tools = { gate: refusing.gate, record: log.record };
    const early = await runStep({ ...base, action: 'COMPLETE', iteration: 2 }, tools);
    expect(early).toMatchObject({ closed: false, done: false, nextIteration: 3 });
    const last = await runStep({ ...base, action: 'CONTINUE', iteration: 3 }, tools);
    expect(last).toMatchObject({ closed: false, done: true });
    expect(log.entries).toEqual([]);
  });

  it('runs the real gate binary: exit 0 passes with its transcript, non-zero refuses', () => {
    const bin = path.join(tmp, 'bin');
    fs.mkdirSync(bin);
    const passing = path.join(bin, 'ah-pass');
    write(passing, '#!/bin/sh\necho "Reviewing milestone $3 (integrity + completion gate)..."\n');
    fs.chmodSync(passing, 0o755);
    const refusing = path.join(bin, 'ah-refuse');
    write(refusing, '#!/bin/sh\necho "lint FAIL"\necho "not closed" >&2\nexit 3\n');
    fs.chmodSync(refusing, 0o755);
    const pass = runGate(passing, 'M0', plan);
    expect(pass).toEqual({
      ran: true,
      passed: true,
      report: 'Reviewing milestone M0 (integrity + completion gate)...\n',
      refusal: '',
    });
    const refuse = runGate(refusing, 'M0', plan);
    expect(refuse).toEqual({
      ran: true,
      passed: false,
      report: '',
      refusal: `\`ah review milestone M0 ${plan}\` exited 3`,
    });
    const missing = runGate(path.join(bin, 'nope'), 'M0', plan);
    expect(missing.passed).toBe(false);
    expect(missing.refusal).toMatch(/failed to run/);
  });
});

describe('start and finish', () => {
  const start = (file: string, status = 'planned', log = entryRecorder()) =>
    runStep(
      { step: 'start', file, milestone: { ...milestone, status }, campaign, ahBinary: '/bin/ah' },
      { record: log.record },
    );

  it('marks the milestone in_progress through the milestone-file writer, then logs it', async () => {
    const log = entryRecorder();
    expect(await start(plan, 'planned', log)).toEqual({
      marked: true,
      warning: '',
      recordWarning: '',
    });
    const parsed = await parseStatusFileFromPath(plan, { requireProseSections: false });
    expect(parsed.milestones[0]?.status).toBe('in_progress');
    expect(log.entries).toEqual([
      {
        binary: '/bin/ah',
        type: 'milestone_started',
        id: 'M0',
        payload: { loop: 'smart', agent: 'claude', milestoneStrategy: 'single' },
      },
    ]);
    // Already in progress: nothing is written, and the start is still logged.
    const before = fs.readFileSync(plan, 'utf8');
    const again = entryRecorder();
    expect(await start(plan, 'in_progress', again)).toEqual({
      marked: false,
      warning: '',
      recordWarning: '',
    });
    expect(fs.readFileSync(plan, 'utf8')).toBe(before);
    expect(again.entries.map(e => e.type)).toEqual(['milestone_started']);
  });

  it('reports a failed write or log entry instead of failing the campaign', async () => {
    const out = await start(
      path.join(tmp, 'missing.org'),
      'planned',
      entryRecorder('could not record it'),
    );
    expect(out['marked']).toBe(false);
    expect(String(out['warning'])).toMatch(/^could not mark M0 in_progress: /);
    expect(out['recordWarning']).toBe('could not record it');
  });

  it('logs through a real `ah milestone record`, and reports one that refuses', () => {
    const bin = path.join(tmp, 'bin');
    fs.mkdirSync(bin);
    const argsFile = path.join(tmp, 'args.txt');
    const recording = path.join(bin, 'ah-record');
    write(recording, `#!/bin/sh\nprintf '%s\\n' "$@" > '${argsFile}'\n`);
    fs.chmodSync(recording, 0o755);
    expect(recordEntry(recording, 'milestone_started', 'M0', { loop: 'rigid' })).toBe('');
    expect(fs.readFileSync(argsFile, 'utf8').trim().split('\n')).toEqual([
      'milestone',
      'record',
      'M0',
      '--type',
      'milestone_started',
      '--payload',
      '{"loop":"rigid"}',
    ]);
    const refusing = path.join(bin, 'ah-refuse');
    write(refusing, '#!/bin/sh\nexit 2\n');
    fs.chmodSync(refusing, 0o755);
    expect(recordEntry(refusing, 'milestone_completed', 'M0', {})).toBe(
      'could not record milestone_completed for M0: `ah milestone record` exited 2',
    );
    expect(recordEntry(path.join(bin, 'nope'), 'milestone_completed', 'M0', {})).toMatch(
      /^could not record milestone_completed for M0: /,
    );
  });

  it('fails the campaign with the script loop words when the milestone stayed open', async () => {
    expect(await runStep({ step: 'finish', milestone, closed: true, maxIterations: 5 })).toEqual({
      closed: true,
    });
    await expect(
      runStep({ step: 'finish', milestone, closed: false, maxIterations: 5 }),
    ).rejects.toThrow('Milestone M0 did not close after 5 iteration(s).');
  });
});

describe('the smart Manager', () => {
  it('is prompted with the plan’s outstanding work, as the script loop prompts it', async () => {
    const workDir = path.join(tmp, 'work');
    const out = await runStep({
      step: 'heartbeat-prompt',
      file: plan,
      workDir,
      milestone,
      iteration: 2,
      maxIterations: 5,
      decision: { action: 'CONTINUE', rationale: 'tests still red' },
      template: templates().heartbeat,
    });
    expect(out['prompt']).toBe(
      renderWorkflowTemplate('milestone-execution/manager-heartbeat.md', {
        MILESTONE_ID: 'M0',
        MILESTONE_FILE: plan,
        ITERATION: '2',
        MAX_ITERATIONS: '5',
        SUPERVISOR_ACTION: 'CONTINUE',
        SUPERVISOR_RATIONALE: ' — tests still red',
        OUTSTANDING_DELIVERABLES: '- Wire the build',
        OUTSTANDING_VERIFICATION: '- test_bootstrap (pending)',
        OUTPUT_PATH: `${workDir}/M0/iteration-2/heartbeat.json`,
      }),
    );
  });

  const advance = (
    extra: Partial<{ closed: boolean; iteration: number; reviewers: number }> = {},
  ) =>
    runStep({
      step: 'advance',
      closed: false,
      heartbeatFile: path.join(tmp, 'heartbeat.json'),
      iteration: 1,
      maxIterations: 4,
      guidance: 'original',
      reviewers: 2,
      ...extra,
    });

  it('reads no decision when the iteration closed the milestone', async () => {
    write(path.join(tmp, 'heartbeat.json'), { action: 'stop' });
    expect(await advance({ closed: true })).toMatchObject({
      heartbeat: false,
      stop: false,
      done: true,
    });
  });

  it('steers, widens within the ceiling, never shrinks, and stops without closing', async () => {
    write(path.join(tmp, 'heartbeat.json'), { action: 'steer', guidance: '  try the cache  ' });
    expect(await advance()).toMatchObject({
      steered: true,
      guidance: 'try the cache',
      done: false,
    });
    write(path.join(tmp, 'heartbeat.json'), { action: 'widen-review', reviewers: 99 });
    expect(await advance()).toMatchObject({ widened: true, reviewers: WIDEN_REVIEW_CEILING });
    write(path.join(tmp, 'heartbeat.json'), { action: 'widen-review', reviewers: 1 });
    expect(await advance({ reviewers: 2 })).toMatchObject({ widened: true, reviewers: 3 });
    expect(await advance({ reviewers: WIDEN_REVIEW_CEILING })).toMatchObject({
      widened: false,
      reviewers: WIDEN_REVIEW_CEILING,
    });
    write(path.join(tmp, 'heartbeat.json'), { action: 'stop', rationale: 'hopeless' });
    expect(await advance()).toMatchObject({
      stop: true,
      done: true,
      guidance: 'original',
      reviewers: 2,
    });
    // A missing or garbled decision keeps the loop's shape.
    fs.rmSync(path.join(tmp, 'heartbeat.json'));
    expect(await advance()).toMatchObject({ decision: { action: 'continue' }, stop: false });
    expect(await advance({ iteration: 4 })).toMatchObject({ stop: false, done: true });
  });
});

describe('the committed bundle', () => {
  /** Run the bundle the way a script node runs it: an environment built from nothing. */
  function runBundle(input: unknown): { status: number | null; output: unknown; stderr: string } {
    const inputFile = path.join(tmp, 'in.json');
    const outputFile = path.join(tmp, 'out.json');
    fs.writeFileSync(inputFile, JSON.stringify(input));
    fs.rmSync(outputFile, { force: true });
    const child = spawnSync(process.execPath, [BUNDLE], {
      cwd: tmp,
      env: {
        PATH: path.dirname(process.execPath),
        HOME: tmp,
        AH_OPERATION_INPUT: inputFile,
        AH_OPERATION_OUTPUT: outputFile,
      },
      encoding: 'utf8',
    });
    fs.appendFileSync(log, `${child.stdout}\n${child.stderr}\n`);
    const output = fs.existsSync(outputFile)
      ? JSON.parse(fs.readFileSync(outputFile, 'utf8'))
      : null;
    return { status: child.status, output, stderr: child.stderr };
  }

  it('runs standalone and answers what the source answers', async () => {
    const input = {
      step: 'prepare' as const,
      file: plan,
      workDir: path.join(tmp, 'work'),
      milestone,
      iteration: 1,
      guidance: '',
      reviewers: 2,
      templates: templates(),
    };
    const run = runBundle(input);
    expect(run.status, `test log: ${log}`).toBe(0);
    expect(run.output).toEqual(await runStep(input));
    // The milestone log through a stand-in `ah` that refuses: the step still
    // marks the milestone, and reports the entry it could not record.
    const refusing = path.join(tmp, 'ah-refuse');
    write(refusing, '#!/bin/sh\nexit 4\n');
    fs.chmodSync(refusing, 0o755);
    const started = runBundle({
      step: 'start',
      file: plan,
      milestone,
      campaign,
      ahBinary: refusing,
    });
    expect(started.output).toEqual({
      marked: true,
      warning: '',
      recordWarning: 'could not record milestone_started for M0: `ah milestone record` exited 4',
    });
    expect(fs.readFileSync(plan, 'utf8')).toContain(':status: in_progress');
  });

  it('fails a step that throws, with its message on stderr and no result', () => {
    const run = runBundle({ step: 'finish', milestone, closed: false, maxIterations: 2 });
    expect(run.status).toBe(1);
    expect(run.output).toBeNull();
    expect(run.stderr).toContain('Milestone M0 did not close after 2 iteration(s).');
  });
});
