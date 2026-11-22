/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What `ah implement --graph` refuses before it starts anything (GW5): a mode
 * with no shipped graph, and every knob a shipped graph does not express —
 * which the retained script adapter honours and a graph run would otherwise
 * silently ignore. Also the run's input and the gate binary it names.
 *
 * Real campaign contexts, built by the script loops' own
 * `implementContextFromArgs` from a real plan file; nothing is stubbed.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  fixedLoopMode,
  refuseUnsupported,
  resolveAhBinary,
  runInput,
} from '../loops/graph/adapter.js';
import { MAX_GRAPH_ITERATIONS } from '../loops/graph/implement-graph.js';
import { implementContextFromArgs } from '../loops/milestone-execution.js';

const PLAN = `#+TITLE: Fixture

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Initialize the repository
`;

let tmp: string;
let previousLibDir: string | undefined;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-graph-adapter-'));
  fs.writeFileSync(path.join(tmp, 'plan.milestones.org'), PLAN);
  previousLibDir = process.env.AH_LIB_DIR;
  process.env.AH_LIB_DIR = path.resolve(__dirname, '..');
});

afterEach(() => {
  if (previousLibDir === undefined) delete process.env.AH_LIB_DIR;
  else process.env.AH_LIB_DIR = previousLibDir;
  fs.rmSync(tmp, { recursive: true, force: true });
});

function args(extra: Record<string, string | true> = {}) {
  return {
    flags: {
      file: path.join(tmp, 'plan.milestones.org'),
      'work-dir': path.join(tmp, 'work'),
      agent: 'claude',
      loop: 'rigid',
      ...extra,
    },
    positional: [] as string[],
  };
}

describe('the graph-backed adapter', () => {
  it('runs only the modes that have a shipped graph', () => {
    expect(fixedLoopMode('rigid')).toBe('rigid');
    expect(fixedLoopMode('smart')).toBe('smart');
    for (const mode of ['agentic', 'program', 'custom']) {
      expect(() => fixedLoopMode(mode)).toThrow(/has none/);
    }
  });

  it('accepts the defaults', async () => {
    const parsed = args();
    const ctx = await implementContextFromArgs(parsed);
    expect(() => refuseUnsupported(ctx, parsed)).not.toThrow();
  });

  it('refuses each knob a shipped graph does not express, naming the script loop', async () => {
    for (const [extra, what] of [
      [{ timeout: '60000' }, /--timeout/],
      [{ 'working-copy': 'worktree' }, /--working-copy worktree/],
      [{ 'review-jobs': '2' }, /--review-jobs/],
      [{ 'max-retries': String(MAX_GRAPH_ITERATIONS + 1) }, /--max-retries 101/],
      [{ 'max-retries': '0' }, /--max-retries 0/],
    ] as const) {
      const parsed = args(extra as Record<string, string>);
      const ctx = await implementContextFromArgs(parsed);
      expect(() => refuseUnsupported(ctx, parsed)).toThrow(what);
      expect(() => refuseUnsupported(ctx, parsed)).toThrow(/without `--graph`/);
    }
  });

  it('starts the run with the campaign, its templates and an absolute gate binary', async () => {
    const ctx = await implementContextFromArgs(args({ guidance: 'go', reviewers: '3' }));
    const input = runInput(ctx, '/usr/bin/ah');
    expect(input).toMatchObject({
      file: path.join(tmp, 'plan.milestones.org'),
      workDir: path.join(tmp, 'work'),
      milestones: [{ id: 'M0', name: 'Bootstrap', status: 'planned' }],
      maxIterations: 5,
      reviewers: 3,
      guidance: 'go',
      ahBinary: '/usr/bin/ah',
      campaign: { loop: 'rigid', agent: 'claude', milestoneStrategy: 'single' },
    });
    const templates = input['templates'] as Record<string, string>;
    expect(Object.keys(templates).sort()).toEqual([
      'coordination',
      'harness',
      'heartbeat',
      'implementation',
      'review',
      'supervision',
    ]);
    expect(templates['supervision']).toContain(
      'You are the supervisor for milestone {{MILESTONE_ID}}',
    );

    const bin = path.join(tmp, 'bin');
    fs.mkdirSync(bin);
    fs.writeFileSync(path.join(bin, 'ah-test'), '#!/bin/sh\n');
    fs.chmodSync(path.join(bin, 'ah-test'), 0o755);
    const previousPath = process.env.PATH;
    process.env.PATH = `${bin}${path.delimiter}${previousPath ?? ''}`;
    try {
      expect(resolveAhBinary('ah-test')).toBe(path.join(bin, 'ah-test'));
      expect(resolveAhBinary('/opt/ah')).toBe('/opt/ah');
      expect(() => resolveAhBinary('ah-nowhere-to-be-found')).toThrow(/set AH_BIN/);
    } finally {
      process.env.PATH = previousPath;
    }
  });
});
