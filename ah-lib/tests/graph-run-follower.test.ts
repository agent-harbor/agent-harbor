/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What `ah implement --graph` reports while its run goes on (GW5): the
 * campaign log lines and milestone log entries `RunFollower` derives from a
 * run's node instances, each exactly once however often the run is read, and
 * how a settled run's outcome is read.
 *
 * The views are written here in the shape `GET …/workflow-runs/{id}` returns
 * (`NodeInstanceRecord`s in materialization order). No server is involved
 * because the follower is pure; the same follower runs against the real
 * server's views in `e2e_gw_rigid_smart_behavioral_parity`.
 */

import { describe, expect, it } from 'vitest';
import type { NodeInstanceRecord, WorkflowRunView } from '@agent-harbor/sdk';
import { RunFollower, type FollowerEffect } from '../loops/graph/run-follower.js';

type Frame = NonNullable<NodeInstanceRecord['frames']>[number];

const ctx = { maxIterations: 2, names: { M0: 'Bootstrap' } };

function frames(iteration?: number, round?: number, seat?: string): Frame[] {
  const out: Frame[] = [{ loop: 'item', node: 'campaign', key: 'M0' }];
  if (iteration !== undefined) out.push({ loop: 'iteration', node: 'iterations', iteration });
  if (round !== undefined) out.push({ loop: 'iteration', node: 'review', iteration: round });
  if (seat !== undefined) out.push({ loop: 'item', node: 'reviewers-in-turn', key: seat });
  return out;
}

let seq = 0;
function node(
  nodeId: string,
  status: NodeInstanceRecord['status'],
  framesOf: Frame[],
  extra: Partial<NodeInstanceRecord> = {},
): NodeInstanceRecord {
  seq += 1;
  return {
    id: `inst-${nodeId}-${seq}`,
    runId: 'run_1',
    nodeId,
    kind: 'script',
    path: nodeId,
    frames: framesOf,
    round: 0,
    attempt: 1,
    status,
    revision: 1,
    createdAt: '2026-10-31T00:00:00Z',
    updatedAt: '2026-10-31T00:00:00Z',
    ...extra,
  };
}

function view(
  status: WorkflowRunView['run']['status'],
  nodes: NodeInstanceRecord[],
): WorkflowRunView {
  return {
    graphSchemaVersion: 2,
    run: { id: 'run_1', status } as WorkflowRunView['run'],
    nodes,
  };
}

const lines = (effects: FollowerEffect[]) =>
  effects.filter(e => e.kind !== 'announce').map(e => (e as { line: string }).line);

describe('RunFollower', () => {
  it('reports one iteration of the smart loop in the script loop’s words, once', () => {
    const follower = new RunFollower(ctx);
    const start = node('start', 'succeeded', frames(), {
      result: {
        marked: true,
        warning: '',
        recordWarning: 'could not record milestone_started for M0: down',
      },
    });
    const prepare = node('prepare', 'succeeded', frames(1), {
      result: { reviewers: [{ key: 'reviewer-1' }, { key: 'reviewer-2' }] },
    });
    const implement = node('implement', 'running', frames(1), {
      kind: 'session',
      sessionId: 's-impl',
    });
    const first = follower.observe(view('running', [start, prepare, implement]));
    expect(first).toEqual([
      { kind: 'log', line: '== M0: Bootstrap' },
      { kind: 'warn', line: '  !! could not record milestone_started for M0: down' },
      { kind: 'log', line: '  -> implement M0 (iteration 1)' },
      { kind: 'log', line: '     session s-impl' },
    ]);

    const reviewers = ['reviewer-1', 'reviewer-2'].map((seat, i) =>
      node('reviewer', 'succeeded', frames(1, 1, seat), {
        kind: 'session',
        sessionId: `s-rev-${i + 1}`,
        input: { reviewer: i + 1 },
      }),
    );
    const decide = node('decide', 'succeeded', frames(1, 1), {
      input: { round: 1 },
      result: {
        recordWarning: '',
        read: { action: 'CONTINUE', rationale: 'tests red' },
        exhausted: false,
        summary: { fixes: 1, blocking: 2, warnings: 0, unreadable: 0 },
      },
    });
    const close = node('close', 'succeeded', frames(1), {
      result: { gate: { ran: false, passed: false, report: '', refusal: '' }, closed: false },
    });
    const heartbeat = node('heartbeat', 'succeeded', frames(1), {
      kind: 'session',
      sessionId: 's-hb',
    });
    const advance = node('advance', 'succeeded', frames(1), {
      result: {
        heartbeat: true,
        decision: { action: 'widen-review', reviewers: 3, rationale: 'thin' },
        stop: false,
        steered: false,
        widened: true,
        guidance: '',
        reviewers: 3,
      },
    });
    const all = [
      start,
      prepare,
      { ...implement, status: 'succeeded' as const },
      ...reviewers,
      decide,
      close,
      heartbeat,
      advance,
    ];
    const second = follower.observe(view('running', all));
    expect(lines(second)).toEqual([
      '  review round 1: 2 reviewer(s), 1 at a time, in place (in-place)',
      '  -> review M0 (1/2)',
      '     session s-rev-1',
      '  -> review M0 (2/2)',
      '     session s-rev-2',
      '  reviewers: 1 fix(es) applied, 2 still blocking, 0 warning(s)',
      '  supervisor: CONTINUE — tests red',
      '  -> heartbeat after M0 iteration 1',
      '     session s-hb',
      '  manager: widen-review — thin',
      '  reviewers widened to 3 for the next iteration.',
    ]);
    expect(second.every(effect => effect.kind === 'log')).toBe(true);
    // Reading the same run again reports nothing twice.
    expect(follower.observe(view('running', all))).toEqual([]);
  });

  it('echoes the gate’s transcript and announces closure only when the gate passed', () => {
    const follower = new RunFollower(ctx);
    const refused = node('close', 'succeeded', frames(1), {
      result: {
        gate: {
          ran: true,
          passed: false,
          report: '',
          refusal: '`ah review milestone M0 p` exited 1',
        },
      },
    });
    const passed = node('close', 'succeeded', frames(2), {
      result: {
        recordWarning: 'could not record milestone_completed for M0: down',
        gate: {
          ran: true,
          passed: true,
          report: 'Reviewing milestone M0\n\n  [1/3] lint PASS\n',
          refusal: '',
        },
      },
    });
    const exhausted = node('decide', 'succeeded', frames(1, 3), {
      input: { round: 3 },
      result: {
        read: { action: 'NEW_REVIEW_ROUND' },
        exhausted: true,
        summary: { fixes: 0, blocking: 0, warnings: 0, unreadable: 2 },
      },
    });
    const effects = follower.observe(view('succeeded', [exhausted, refused, passed]));
    expect(effects).toEqual([
      {
        kind: 'log',
        line: '  reviewers: 0 fix(es) applied, 0 still blocking, 0 warning(s), 2 report(s) unreadable',
      },
      { kind: 'log', line: '  supervisor: NEW_REVIEW_ROUND' },
      {
        kind: 'warn',
        line: '  !! supervisor asked for 3 review rounds without deciding; re-implementing',
      },
      {
        kind: 'warn',
        line: '  !! `ah review milestone` refused: `ah review milestone M0 p` exited 1',
      },
      { kind: 'log', line: '  | Reviewing milestone M0' },
      { kind: 'log', line: '  |   [1/3] lint PASS' },
      { kind: 'announce', milestoneId: 'M0' },
      { kind: 'log', line: '  M0 closed through the integrity gate.' },
      { kind: 'warn', line: '  !! could not record milestone_completed for M0: down' },
    ]);
    expect(follower.outcome(view('succeeded', []))).toEqual({ kind: 'succeeded' });
  });

  it('reads a failed finish as the campaign’s own refusal, and any other end for what it is', () => {
    const follower = new RunFollower(ctx);
    const stop = node('advance', 'succeeded', frames(1), {
      result: {
        heartbeat: true,
        decision: { action: 'stop' },
        stop: true,
        guidance: '',
        reviewers: 2,
      },
    });
    expect(lines(follower.observe(view('running', [stop])))).toEqual([
      '  manager: stop',
      '  M0 stopped while still open.',
    ]);
    const finish = node('finish', 'failed', frames(), {
      error: { error: 'execution_failed', detail: 'exit 1' },
    });
    expect(follower.outcome(view('failed', [finish]))).toEqual({
      kind: 'unclosed',
      milestoneId: 'M0',
      message: 'Milestone M0 did not close after 2 iteration(s).',
    });
    const session = node('implement', 'failed', frames(1), {
      kind: 'session',
      path: 'campaign[M0].iterations[1].implement',
      error: { error: 'execution_failed', detail: 'the agent crashed' },
    });
    expect(follower.outcome(view('failed', [session]))).toEqual({
      kind: 'failed',
      message: 'the shipped graph failed (campaign[M0].iterations[1].implement: the agent crashed)',
    });
    const blocked = view('blocked', []);
    blocked.run.blockers = [
      { code: 'condition_unknown', detail: 'prompt unknown', nodeId: 'implement' },
    ];
    expect(follower.outcome(blocked)).toEqual({
      kind: 'blocked',
      message: 'the shipped graph is blocked: implement: condition_unknown: prompt unknown',
    });
  });
});
