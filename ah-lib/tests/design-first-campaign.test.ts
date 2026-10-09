/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The design-first campaign's phase order, at the loop
 * (`ah-lib/loops/rigid/design-first.ts`).
 *
 * The SDK is the only scripted component, for the reason
 * `tests/fan-out-parentage.test.ts` gives: these tests decide what the loop
 * asks the daemon to do, and in what order. The double holds every Phase 1
 * research session open until the mockup question is asked (or, so that a
 * loop with the old order fails an assertion instead of hanging, for 200 ms),
 * so "the mockup is asked while research is still running" is a fact the test
 * arranges and then observes, not a race it hopes to win. Each scripted session writes what its
 * prompt asks for, where the prompt says, as the real agents do in
 * `tests/unified-e2e/tests/plan_implement_e2e.rs` — the end-to-end half of the
 * same claim, read off a real daemon.
 */

import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** What happened, in order: spawns, completions and questions. */
const events: string[] = [];
/** Research sessions wait on these until the test releases them. */
const researchGates: Array<() => void> = [];
const sessionsDone = new Map<string, Promise<void>>();
let minted = 0;
let planWithWorkspace = true;
const questions = new Map<string, Record<string, unknown>>();

function between(prompt: string, before: string, after: string): string {
  const start = prompt.indexOf(before);
  if (start < 0) throw new Error(`prompt lacks ${before}`);
  const rest = prompt.slice(start + before.length);
  return rest.slice(0, rest.indexOf(after));
}

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    spawnSession: async (request: { prompt: string; metadata?: { phase?: string } }) => {
      minted += 1;
      const id = `ses-${minted}`;
      const phase = request.metadata?.phase ?? 'unknown';
      events.push(`spawn ${phase}`);
      let done: Promise<void>;
      if (phase === 'research') {
        const output = between(request.prompt, 'Write the features as JSON to `', '`');
        const facet = between(request.prompt, '## Facet: ', '\n');
        done = new Promise<void>(resolve => {
          researchGates.push(resolve);
          // Research does not wait forever: a loop that asked about the mockup
          // only AFTER research would otherwise deadlock here instead of
          // failing the ordering assertion below.
          setTimeout(resolve, 200);
        }).then(() => {
          fs.mkdirSync(path.dirname(output), { recursive: true });
          fs.writeFileSync(
            output,
            JSON.stringify({ features: [{ name: `${facet} essentials`, description: facet }] }),
          );
          events.push(`end research ${facet}`);
        });
      } else if (phase === 'mockup') {
        const output = between(request.prompt, 'Write the mockup to `', '`');
        fs.mkdirSync(path.dirname(output), { recursive: true });
        fs.writeFileSync(output, '<h1>Today</h1>');
        done = Promise.resolve().then(() => void events.push('end mockup'));
      } else {
        const output = between(request.prompt, 'Write the plan to `', '`');
        fs.mkdirSync(path.dirname(output), { recursive: true });
        fs.writeFileSync(
          output,
          planWithWorkspace
            ? '* Milestones\n** M1: Design workspace\n   Stand up Storybook from the agreed mockup\n'
            : '* Milestones\n** M1: Check-in\n   Build the check-in screen\n',
        );
        done = Promise.resolve().then(() => void events.push('end plan'));
      }
      sessionsDone.set(id, done);
      return { id, status: 'queued' };
    },
    subscribeEvents: async function* (sessionId: string) {
      await sessionsDone.get(sessionId);
      yield { type: 'status', status: 'completed' };
    },
    readSession: async (id: string) => ({ id, status: 'completed' }),
    feedback: {
      queue: async (request: Record<string, unknown>) => {
        const id = `fb-${questions.size + 1}`;
        questions.set(id, request);
        events.push(`ask ${(request['context'] as { phase: string }).phase}`);
        // Once the mockup question is out, research may finish.
        if ((request['context'] as { phase: string }).phase === 'mockup') {
          for (const release of researchGates.splice(0)) release();
        }
        return { id, status: 'pending' };
      },
      get: async (id: string) => {
        const request = questions.get(id)!;
        const phase = (request['context'] as { phase: string }).phase;
        const options = request['options'] as Array<{ id: string }>;
        return {
          id,
          status: 'answered',
          response: { selectedOptions: phase === 'mockup' ? ['as-shown'] : [options[0].id] },
        };
      },
    },
  },
}));

const { executeLoop, designWorkspaceMilestone } = await import('../loops/rigid/design-first.js');

let workdir = '';

function uniqueLog(testName: string): string {
  const directory = path.resolve(process.cwd(), 'target/test-logs/ah-lib/design-first-campaign');
  fs.mkdirSync(directory, { recursive: true });
  const file = path.join(directory, `${testName}-${process.pid}-${randomUUID()}.log`);
  fs.writeFileSync(file, `test=${testName}\n`);
  return file;
}

async function withRetainedLog(testName: string, body: () => Promise<void>): Promise<void> {
  const log = uniqueLog(testName);
  try {
    await body();
    fs.appendFileSync(log, `result=pass events=${JSON.stringify(events)}\n`);
  } catch (error) {
    fs.appendFileSync(
      log,
      `result=fail error=${String(error)}\nevents=${JSON.stringify(events)}\n`,
    );
    process.stderr.write(`test log: ${log} (${fs.statSync(log).size} bytes)\n`);
    throw error;
  }
}

function campaignArgs(): string[] {
  return [
    '--facets',
    'market',
    '--facets',
    'technical',
    '--project-name',
    'habits',
    '--output-dir',
    path.join(workdir, 'specs/habits'),
    '--mockup-dir',
    path.join(workdir, 'mockups/habits'),
    '--poll-ms',
    '1',
    'A habit tracker',
  ];
}

beforeEach(() => {
  events.length = 0;
  researchGates.length = 0;
  sessionsDone.clear();
  questions.clear();
  minted = 0;
  planWithWorkspace = true;
  workdir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-design-first-'));
  vi.spyOn(console, 'log').mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(workdir, { recursive: true, force: true });
});

describe('the design-first campaign', () => {
  /**
   * Phase 1 research and the first mockup are launched together, the mockup
   * question is asked while every research session is still running, Phase 4
   * follows it, and Phase 5 comes last.
   *
   * @tag fanout
   * @spec specs/Long-Horizon-Task-Execution.md
   */
  it('asks about the first mockup while Phase 1 research is still running, then Phase 4', async () => {
    await withRetainedLog('mockup-before-phase-4', async () => {
      await executeLoop(campaignArgs());

      // All three launched before anything finished.
      expect(events.slice(0, 3).sort()).toEqual([
        'spawn mockup',
        'spawn research',
        'spawn research',
      ]);
      // The mockup question went out before any research ended…
      const asked = events.indexOf('ask mockup');
      const firstResearchEnd = events.findIndex(event => event.startsWith('end research'));
      expect(asked).toBeGreaterThan(-1);
      expect(asked).toBeLessThan(firstResearchEnd);
      // …and Phase 4 after it, and after research; planning last.
      const phase4 = events.indexOf('ask prioritization');
      expect(phase4).toBeGreaterThan(asked);
      expect(phase4).toBeGreaterThan(events.lastIndexOf('end research technical'));
      expect(events.indexOf('spawn plan')).toBeGreaterThan(phase4);
    });
  });

  /**
   * A plan without the durable design workspace is refused, so the mockups
   * later milestones produce cannot silently drop out of the plan.
   *
   * @tag fanout
   * @spec specs/Long-Horizon-Task-Execution.md
   */
  it('refuses a plan that drops the design workspace later milestones build mockups in', async () => {
    await withRetainedLog('plan-keeps-design-workspace', async () => {
      planWithWorkspace = false;
      await expect(executeLoop(campaignArgs())).rejects.toThrow(/durable design workspace/);

      expect(designWorkspaceMilestone('** M1: Setup\nCI\n** M2: Stories\nStorybook\n')).toBe(
        'M2: Stories',
      );
      expect(designWorkspaceMilestone('** M1: Setup\nCI\n')).toBeUndefined();
    });
  });
});
