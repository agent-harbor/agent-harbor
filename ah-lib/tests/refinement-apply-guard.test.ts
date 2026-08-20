/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The gutting floor and the design-as-planned voice lint only ever run over the
 * documents the round snapshotted BEFORE the apply. That makes the snapshot
 * itself a guardrail: a finding whose `LOCATION` does not resolve to a real
 * document would otherwise be handed to an editing session with no floor
 * underneath it, and the round would record its work as if it had been checked.
 *
 * The native round reads the same file with `read_to_string(…)?` and fails, so
 * this pins the routed round to the same refusal.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

let tmp: string;
/** Sessions the round spawned — must stay empty when the guard fires. */
const sessions: string[] = [];

vi.mock('../loops/ask.js', () => ({
  runAh: async (args: string[]) => {
    // `ah spec bundle` writes each resolved bundle and reports the names as JSON.
    const outDir = args.find(a => a.startsWith('--out-dir='))!.slice('--out-dir='.length);
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(
      path.join(outDir, 'full-spec.md'),
      '# File: Architecture.md\n\nThe `retry_budget_policy` bounds `attempt_ceiling`.\n',
    );
    return '["full-spec"]\n';
  },
  askOne: async (prompt: string) => {
    if (prompt.includes('Frame Challenge')) {
      return { provider: 'mock', content: '{ "openChallenges": [] }' };
    }
    return {
      provider: 'mock',
      content: 'The `retry_budget_policy` needs a bound on `attempt_ceiling`.\n',
    };
  },
  // The triage and frame-challenge lenses now declare a shape and read a
  // VALIDATED value rather than parsing prose, so the double answers with the
  // validated document the server would have returned.
  askStructured: async (prompt: string) => {
    if (prompt.includes('Un-primed Triage')) {
      return {
        kind: 'value',
        provider: 'mock',
        value: {
          findings: [
            {
              status: 'ACCEPT',
              severity: 'high',
              location: 'Nowhere.md',
              section: 'Reliability',
              summary: 'Define retry budgets.',
              instruction: 'Specify bounded retries.',
            },
          ],
        },
      };
    }
    return { kind: 'value', provider: 'mock', value: { openChallenges: [] } };
  },
}));

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    appendMilestoneEntry: async () => ({}),
    spawnSession: async () => {
      sessions.push('spawned');
      return { id: 'session-1' };
    },
  },
}));

const { runRefinementRound } = await import('../loops/refinement.js');

function context() {
  return {
    projectName: 'demo',
    projectDir: path.join(tmp, 'specs', 'demo'),
    ledgerPath: path.join(tmp, 'demo.milestones.org'),
    workDir: path.join(tmp, 'work'),
    domain: 'spec' as const,
    guidance: '',
    delivery: 'commit',
    ask: {},
  };
}

beforeEach(() => {
  sessions.length = 0;
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-refine-apply-'));
  fs.mkdirSync(path.join(tmp, 'specs', 'demo'), { recursive: true });
});

afterEach(() => {
  vi.restoreAllMocks();
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('the apply step is never unguarded', () => {
  it('refuses a finding whose LOCATION names no document, before any session starts', async () => {
    await expect(
      runRefinementRound(context(), {
        bundleName: 'full-spec',
        roundNumber: 1,
        reviewers: [
          { provider: 'alpha', persona: 'security', key: 'alpha:security' },
          { provider: 'beta', persona: 'sre', key: 'beta:sre' },
        ],
        consolidate: false,
      }),
    ).rejects.toThrow(/Nowhere\.md, which does not exist/);

    // The refusal has to come BEFORE the editing session: an unguarded edit that
    // is merely reported afterwards has already destroyed the document.
    expect(sessions).toEqual([]);
  });
});
