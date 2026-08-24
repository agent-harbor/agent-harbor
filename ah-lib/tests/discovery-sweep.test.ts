/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah research` fans out to several providers. This file is about what it does
 * with the answers.
 *
 * The fan-out used to call `askOne`, which keeps the FIRST non-empty answer and
 * discards the rest. That makes a four-provider sweep cost four providers and
 * yield one opinion — redundancy, not breadth — and, worse, report breadth it
 * does not have: nothing in the output told a reader that three answers were
 * thrown away. Each case here asserts one half of the contract that replaced
 * it: every answer is kept, every disagreement is recorded rather than broken
 * silently, and every provider that failed is named.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { executeLoop as runResearch } from '../loops/rigid/research.js';
import type { LoopDeps, ProviderResult } from '../loops/ask.js';

const AH_LIB = path.resolve(__dirname, '..');

/** A catalog answer naming one feature per entry, with per-entry overrides. */
function catalog(...entries: Array<string | Record<string, unknown>>): string {
  return JSON.stringify(
    entries.map(entry =>
      typeof entry === 'string'
        ? {
            name: entry,
            description: `${entry} does things.`,
            priority: 'P2',
            complexity: 'medium',
          }
        : entry,
    ),
  );
}

/** A fan-out that answers every pass with a fixed roster of provider results. */
function fanOut(results: ProviderResult[]): { deps: LoopDeps } {
  const deps: LoopDeps = {
    // Copied per call: the loop must not be able to mutate the roster it is
    // handed and have that change what a later pass sees.
    ask: async () => results.map(result => ({ ...result })),
    runAh: async () => '',
  };
  return { deps };
}

let tmp: string;
let cwd: string;
let log: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-sweep-test-'));
  cwd = process.cwd();
  process.chdir(tmp);
  process.env.AH_LIB_DIR = AH_LIB;
  delete process.env.AH_LIB_OVERLAY_DIR;
  log = vi.spyOn(console, 'log').mockImplementation(() => {});
  vi.spyOn(console, 'warn').mockImplementation(() => {});
});

afterEach(() => {
  process.chdir(cwd);
  fs.rmSync(tmp, { recursive: true, force: true });
  vi.restoreAllMocks();
});

const printed = (): string => log.mock.calls.flat().join('\n');
const indexText = (): string =>
  fs.readFileSync(path.join(tmp, 'specs/features/Feature-Index.org'), 'utf8');

describe('a discovery sweep keeps every provider', () => {
  // THE defect. Four providers, four disjoint findings, and the old loop wrote
  // exactly the first provider's one feature — the other three were asked, paid
  // for, and dropped before anything looked at them.
  it('yields all four providers findings, not the first', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: catalog('Audit log') },
      { provider: 'gamma', error: null, content: catalog('Rate limiting') },
      { provider: 'delta', error: null, content: catalog('Keyboard shortcuts') },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    for (const basename of ['offline-sync', 'audit-log', 'rate-limiting', 'keyboard-shortcuts']) {
      expect(
        fs.existsSync(path.join(tmp, `specs/features/${basename}.org`)),
        `${basename}.org must be in the catalog`,
      ).toBe(true);
    }
    expect(indexText()).toContain('Total features: 4');
  });

  // The cost has to be legible. A run that used one of four answers and said
  // nothing about it is indistinguishable, from the outside, from one that used
  // all four.
  it('says how many of the providers it asked actually answered', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: catalog('Audit log') },
      { provider: 'gamma', error: null, content: catalog('Rate limiting') },
      { provider: 'delta', error: null, content: catalog('Keyboard shortcuts') },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    expect(printed()).toContain('4 of 4 providers answered');
    expect(indexText()).toContain('alpha');
    expect(indexText()).toContain('delta');
  });

  // Attribution, per feature. Which provider surfaced a feature is the whole
  // point of a multi-modal sweep: a feature only one of four found is a
  // different kind of finding from one all four found.
  it('records which providers reported each feature', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: catalog('Offline sync', 'Audit log') },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    const sync = fs.readFileSync(path.join(tmp, 'specs/features/offline-sync.org'), 'utf8');
    expect(sync).toContain(':reported_by: alpha beta');
    const audit = fs.readFileSync(path.join(tmp, 'specs/features/audit-log.org'), 'utf8');
    expect(audit).toContain(':reported_by: beta');
  });
});

describe('a provider that fails is a named absence', () => {
  it('keeps the other three findings and names the one that is missing', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: catalog('Audit log') },
      { provider: 'gamma', error: null, content: catalog('Rate limiting') },
      { provider: 'delta', content: '', error: 'timed out after 600s' },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    for (const basename of ['offline-sync', 'audit-log', 'rate-limiting']) {
      expect(fs.existsSync(path.join(tmp, `specs/features/${basename}.org`)), basename).toBe(true);
    }
    // A 3-of-4 sweep is a success that SAYS which one is missing — both on the
    // console at the time and durably, in the catalog a reader opens later.
    expect(printed()).toContain('3 of 4 providers answered');
    expect(printed()).toContain('delta');
    const index = indexText();
    expect(index).toContain('delta');
    expect(index).toContain('timed out after 600s');
  });

  it('names a provider whose answer could not be read, rather than dropping the pass', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: 'Sorry, I cannot help with that.' },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    expect(fs.existsSync(path.join(tmp, 'specs/features/offline-sync.org'))).toBe(true);
    const index = indexText();
    expect(index).toContain('beta');
    expect(index).toContain('JSON array');
  });

  it('fails the bootstrap pass naming EVERY provider, not just one', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', content: '', error: 'down' },
      { provider: 'beta', content: '', error: 'no profile' },
    ]);

    await expect(
      runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']),
    ).rejects.toThrow(/alpha[\s\S]*beta/);
  });
});

describe('a contradiction is recorded, not broken silently', () => {
  it('keeps both positions when two providers disagree about the same feature', async () => {
    const { deps } = fanOut([
      {
        provider: 'alpha',
        error: null,
        content: catalog({
          name: 'Offline sync',
          description: 'Queues edits locally and replays them on reconnect.',
          priority: 'P1',
          complexity: 'high',
        }),
      },
      {
        provider: 'beta',
        error: null,
        content: catalog({
          name: 'Offline sync',
          description: 'A read-only cache for viewing notes without a network.',
          priority: 'P4',
          complexity: 'low',
        }),
      },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);

    const index = indexText();
    // The contradiction is stated: which field, who held which position, and
    // which value the catalog carries — instead of a coin flip nobody can see.
    expect(index).toContain('Offline sync');
    expect(index).toContain('priority');
    expect(index).toContain('alpha');
    expect(index).toContain('beta');
    expect(index).toContain('P1');
    expect(index).toContain('P4');
    expect(index).toContain('complexity');
    expect(index).toContain('high');
    expect(index).toContain('low');

    // And neither description is thrown away.
    const sync = fs.readFileSync(path.join(tmp, 'specs/features/offline-sync.org'), 'utf8');
    expect(sync).toContain('replays them on reconnect');
    expect(sync).toContain('read-only cache');
  });

  it('says so plainly when nothing was contradicted', async () => {
    const { deps } = fanOut([
      { provider: 'alpha', error: null, content: catalog('Offline sync') },
      { provider: 'beta', error: null, content: catalog('Audit log') },
    ]);

    await runResearch(deps, ['--output-dir=specs/features', '--iterations=1', 'A note app']);
    // "checked and found none" must not read the same as "never checked".
    expect(indexText()).toContain('No cross-provider contradiction');
  });
});
