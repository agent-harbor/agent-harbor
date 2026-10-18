/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The parser against plans of the size this repository actually writes.
 *
 * Every test of this parser used to run on a fixture a few kilobytes long, and
 * that is how `ah implement` shipped unable to read the plan file the campaign
 * that built it is written in:
 *
 *   $ ah implement --dry-run milestones/ah-workflow-commands.milestones.org M24
 *   Error in rigid implement loop: Maximum call stack size exceeded
 *
 * The threshold sat near 95 KB. Nineteen of the eighty-four campaign plans in
 * `specs/` were over it. These tests use those files as the fixture, so
 * a size the repository contains cannot again be a size the parser refuses.
 *
 * @see milestones/ah-workflow-commands.milestones.org — M28
 */

import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse as upstreamParse } from 'orga';
import { parse } from '../src/org-parse.js';
import { parseStatusFile } from '../src/parser.js';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const MILESTONES_DIR = path.join(REPO_ROOT, 'milestones');
const CAMPAIGN_FILE = path.join(MILESTONES_DIR, 'ah-workflow-commands.milestones.org');

function campaignPlans(): string[] {
  return fs
    .readdirSync(MILESTONES_DIR)
    .filter(name => name.endsWith('.milestones.org'))
    .sort();
}

/**
 * Hand the worker's event loop a turn.
 *
 * Vitest's worker reports progress to the main process over birpc, whose
 * timeout is a hardcoded 60 s (`DEFAULT_TIMEOUT` in birpc; neither the
 * threads nor the forks pool passes an override, so no vitest config option
 * reaches it). The worker can only read that call's reply when its event
 * loop turns, and `await`ing an already-resolved promise drains microtasks
 * without ever reaching the poll phase. Parsing fifty 100-500 KB plans in
 * one synchronous loop therefore blocks past the timeout, and the suite
 * fails the job with `[vitest-worker]: Timeout calling "onTaskUpdate"` while
 * every assertion in it passes -- 60 passed, exit code 1. A `setTimeout` is
 * a macrotask, so awaiting one does reach the poll phase and lets the reply
 * land; that alone turns the run green, measured.
 */
const yieldToEventLoop = (): Promise<void> =>
  new Promise(resolve => {
    setTimeout(resolve, 0);
  });

describe('plans of production size', () => {
  it('parses every .milestones.org in milestones', async () => {
    const plans = campaignPlans();
    // Guard the guard: a glob that silently matched nothing would make every
    // assertion below vacuous.
    expect(plans.length).toBeGreaterThan(50);

    const failures: string[] = [];
    for (const name of plans) {
      await yieldToEventLoop();
      const content = fs.readFileSync(path.join(MILESTONES_DIR, name), 'utf-8');
      try {
        const plan = parseStatusFile(content, { requireProseSections: false });
        // A parse that returns a plan with no `title` would mean the document
        // keyword never reached us — worth failing on, not just not-throwing.
        expect(plan.title, `${name} has no title`).toBeTruthy();
      } catch (error) {
        failures.push(`${name}: ${(error as Error).message}`);
      }
    }

    expect(failures, `plans that failed to parse:\n${failures.join('\n')}`).toEqual([]);
  }, 120_000);

  it('parses the campaign file this initiative is written in', () => {
    const content = fs.readFileSync(CAMPAIGN_FILE, 'utf-8');
    expect(content.length).toBeGreaterThan(400_000);

    const plan = parseStatusFile(content, { requireProseSections: false });
    const ids = plan.milestones.map(m => m.id);
    expect(ids).toContain('M24');
    expect(ids).toContain('M28');
    expect(plan.milestones.find(m => m.id === 'M28')?.name).toContain('read a real plan file');
    // Production-size budget, not vitest's 5 s default. This test parses the
    // same ~650 KB CAMPAIGN_FILE as 'is the reason large plans work' below, so
    // it takes that test's 60 s budget rather than the 120 s the whole-directory
    // and ten-times-oversized tests need. The default was an oversight: this
    // file guards parser *capacity* ("Maximum call stack size exceeded"), not
    // latency, and a single parse of this file measures 2.8-4.5 s locally
    // depending on machine load and 5.1 s on a contended CI runner — i.e. the
    // 5 s default was being spent, not budgeted. 60 s is ~12x the slowest
    // figure ever observed, and still tight: parse cost is linear in input
    // (10x the bytes costs 7.8x the time, flat ns/byte), so 60 s corresponds
    // to a plan an order of magnitude larger than any in this repository and a
    // genuine hang or an algorithmic regression still fails here within a
    // minute instead of stalling the job.
  }, 60_000);

  it('still parses a plan ten times larger than the largest one here', () => {
    // Structural, not a threshold moved once: the next campaign file will be
    // bigger than this one, and it must not need a new limit either.
    const content = fs.readFileSync(CAMPAIGN_FILE, 'utf-8');
    const body = content.split(/\r?\n/).slice(1).join('\n');
    const oversized = `#+TITLE: Ten Times The Largest Plan\n${body.repeat(10)}`;
    expect(oversized.length).toBeGreaterThan(10 * content.length * 0.9);

    const plan = parseStatusFile(oversized, { requireProseSections: false });
    expect(plan.title).toBe('Ten Times The Largest Plan');
    // Ten copies of a plan with a `* Milestones` section: the first section's
    // milestones are what `parseStatusFile` returns, and they must be all there.
    expect(plan.milestones.length).toBeGreaterThan(20);
    expect(plan.milestones.map(m => m.id)).toContain('M28');
  }, 120_000);
});

describe('equivalence with the upstream org parser', () => {
  it('produces byte-identical ASTs wherever orga can still produce one', async () => {
    // This is what licenses the rewrite: the driver is a mechanical
    // de-recursion of orga's own state machine and the chunking splits only
    // where org itself allows a section to start, so on every file orga can
    // still handle, the two ASTs must be the same object graph.
    const compared: string[] = [];
    const differences: string[] = [];

    for (const name of campaignPlans()) {
      await yieldToEventLoop();
      const content = fs.readFileSync(path.join(MILESTONES_DIR, name), 'utf-8');
      let expected: unknown;
      try {
        expected = upstreamParse(content);
      } catch {
        // orga overflows on this one — nothing to compare against.
        continue;
      }
      compared.push(name);
      if (JSON.stringify(parse(content)) !== JSON.stringify(expected)) {
        differences.push(name);
      }
    }

    expect(compared.length).toBeGreaterThan(50);
    expect(differences, `ASTs differ from orga on:\n${differences.join('\n')}`).toEqual([]);
  }, 120_000);

  it('is the reason large plans work: upstream orga still overflows on them', () => {
    // The discriminating fact. If a future orga release fixes its own
    // recursion this test will fail, and that failure is the signal to
    // reconsider whether this module is still needed — not a reason to
    // weaken it silently.
    const content = fs.readFileSync(CAMPAIGN_FILE, 'utf-8');
    expect(() => upstreamParse(content)).toThrowError(/Maximum call stack size exceeded/);
    expect(() => parse(content)).not.toThrow();
  }, 60_000);

  it('handles a headline inside a block the way orga does', () => {
    // The splitter is deliberately blind to `#+begin_…`/`#+end_…`, because
    // orga's block handler abandons a block when a headline token arrives.
    // Split differently and the two would disagree on exactly this input.
    const content = [
      '#+TITLE: Blocks',
      '',
      '* One',
      '',
      '#+begin_example',
      '* not really a headline',
      '#+end_example',
      '',
      '* Two',
      '  tail',
      '',
    ].join('\n');

    expect(JSON.stringify(parse(content))).toBe(JSON.stringify(upstreamParse(content)));
  });
});
