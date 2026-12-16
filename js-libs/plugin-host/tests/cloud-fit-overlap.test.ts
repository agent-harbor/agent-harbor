// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M8 "develop set and dependency overlap"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Workspace-Cloud-Fit-Monitor.md § Develop set and dependency overlap).
 *
 * The closures document, the set-union arithmetic, the develop-set verdict,
 * the expanded row's web section and TUI line, the frame size, and the
 * spool's closures file, over the synthetic closures fixture
 * (`fixtures/cloud-fit-monitor/closures-synthetic.json`, whose sizes are
 * whole MiB so each expected figure can be checked by hand; see its README).
 * The web frame is parsed with a real DOM parser (jsdom); the spool runs on
 * the real filesystem. No mocks.
 */

import { mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';
import { afterEach, describe, expect, it } from 'vitest';
import {
  CLOSURES_SCHEMA,
  MAX_DIRECT_DEPS,
  closuresDocs,
  emptyClosures,
  figuresWithDevelopSet,
  mergeClosures,
  overlapFor,
  packageOf,
  parseClosures,
  pathInfoEntries,
  type ClosureSet,
} from '../plugins/cloud-fit-monitor/overlap.mjs';
import {
  developSetOf,
  panelState,
  reduceEvent,
  rowOf,
  type PanelState,
} from '../plugins/cloud-fit-monitor/panel-state.mjs';
import { renderWeb } from '../plugins/cloud-fit-monitor/render-web.mjs';
import { renderTui } from '../plugins/cloud-fit-monitor/render-tui.mjs';
import { DEFAULT_TIERS } from '../plugins/cloud-fit-monitor/fit.mjs';
import {
  CLOSURES_FILE,
  INCOMING,
  ingestSpool,
  readClosures,
} from '../plugins/cloud-fit-monitor/spool.mjs';
import { DEFAULT_BUDGET } from '../src/live-host.js';
import { NOW, SETTINGS, fixtureRecords, viewsOf, workspaceState } from './cloud-fit-states.js';

const MIB = 2 ** 20;
const FIXTURE = fileURLToPath(
  new URL('./fixtures/cloud-fit-monitor/closures-synthetic.json', import.meta.url),
);
const fixtureDoc = () => JSON.parse(readFileSync(FIXTURE, 'utf8'));
const fixtureSet = (): ClosureSet => {
  const got = parseClosures(fixtureDoc(), NOW);
  expect(got.rejected).toEqual([]);
  return got.closures;
};

const ALPHA = 'main:alpha-service';
const BETA = 'main:beta-lib';
const GAMMA = 'main:gamma-app';

const dom = (html: string) => new JSDOM(`<!doctype html><body>${html}</body>`).window.document;
const act = (state: PanelState, name: string) => reduceEvent(state, { type: 'action', name });
const check = (state: PanelState, sibling: string) => act(state, `devset:${ALPHA}|${sibling}`)!;

/** The fixture workspace with the closures, alpha-service expanded, on the given tier. */
const overlapState = (tier = 'codex-plus') =>
  workspaceState({ closures: fixtureSet(), expanded: ALPHA, tier });

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const c of cleanups.splice(0)) c();
});

describe('closures document', () => {
  it('reads the fixture: one shared path table, per-repository closures, scoped dependencies', () => {
    const set = fixtureSet();
    expect([...set.repos.keys()]).toEqual([ALPHA, BETA, GAMMA, 'delta-docs']);
    expect(set.paths).toHaveLength(11);
    const alpha = set.repos.get(ALPHA)!;
    expect(alpha.sourceBytes).toBe(200 * MIB);
    expect(alpha.directDeps).toEqual(['beta-lib', 'gamma-app', 'delta-docs', 'omega-new']);
    expect(alpha.paths.reduce((n, i) => n + set.paths[i]!.bytes, 0)).toBe(990 * MIB);
  });

  it('names a package without its version tokens, and an unversioned name as none', () => {
    expect(packageOf('webkitgtk-2.44.1')).toBe('webkitgtk');
    expect(packageOf('openssl-3.0.13-dev')).toBe('openssl-dev');
    expect(packageOf('python3.12-numpy-1.26.4')).toBe('python3.12-numpy');
    expect(packageOf('source')).toBeNull();
    expect(packageOf('setup-hook')).toBeNull();
  });

  it('rejects a malformed table whole, and a malformed repository alone', () => {
    const good = fixtureDoc();
    const bad = (mutate: (d: any) => void) => {
      const d = structuredClone(good);
      mutate(d);
      return parseClosures(d, NOW);
    };
    expect(bad(d => (d.schema = 'x')).rejected[0]!.line).toBe(0);
    expect(bad(d => (d.storePaths[0].path = '/nix/store/not-a-hash')).rejected[0]!.reason).toMatch(
      /storePaths\[0\]/,
    );
    expect(bad(d => (d.storePaths[1].bytes = -1)).rejected[0]!.line).toBe(0);
    expect(bad(d => d.storePaths.push({ ...d.storePaths[0] })).rejected[0]!.reason).toMatch(
      /repeats/,
    );
    expect(bad(d => (d.measuredAt = '2030-01-01T00:00:00Z')).rejected[0]!.reason).toMatch(/future/);
    const oneRepo = bad(d => (d.repos[1].pathIds = [999]));
    expect(oneRepo.rejected).toEqual([{ line: 2, reason: 'pathIds must index storePaths' }]);
    expect([...oneRepo.closures.repos.keys()]).toEqual([ALPHA, GAMMA, 'delta-docs']);
    const deps = bad(
      d => (d.repos[0].directDeps = Array.from({ length: MAX_DIRECT_DEPS + 1 }, (_, i) => `r${i}`)),
    );
    expect(deps.rejected[0]!.reason).toMatch(/directDeps/);
    expect(bad(d => (d.repos[0].directDeps = ['bad name!'])).rejected).toHaveLength(1);
  });

  it('merges a newer document per repository, keeps an older one out, and round-trips through its documents', () => {
    const set = fixtureSet();
    const newer = parseClosures(
      {
        schema: CLOSURES_SCHEMA,
        measuredAt: '2026-12-15T13:00:00Z',
        storePaths: [{ path: `/nix/store/${'1'.repeat(32)}-zig-0.13.0`, bytes: 7 * MIB }],
        repos: [{ repo: 'beta-lib', scope: 'main', sourceBytes: MIB, pathIds: [0] }],
      },
      NOW,
    ).closures;
    const older = parseClosures(
      {
        ...fixtureDoc(),
        measuredAt: '2026-12-01T00:00:00Z',
        repos: [{ repo: 'delta-docs', sourceBytes: 1, pathIds: [] }],
      },
      NOW,
    ).closures;
    const merged = mergeClosures(mergeClosures(set, newer), older);
    expect(merged.repos.get(BETA)!.sourceBytes).toBe(MIB);
    expect(merged.repos.get('delta-docs')!.sourceBytes).toBe(10 * MIB);
    // Only referenced paths stay; beta's old rust and webkitgtk are gone unless gamma or alpha hold them.
    const names = merged.paths.map(p => p.name).sort();
    expect(names).toContain('zig-0.13.0');
    expect(names.filter(n => n === 'webkitgtk-2.44.1')).toHaveLength(1);
    const again = closuresDocs(merged).reduce(
      (acc: ClosureSet, d) =>
        mergeClosures(acc, parseClosures(JSON.parse(JSON.stringify(d)), NOW).closures),
      emptyClosures(),
    );
    for (const key of merged.repos.keys()) {
      expect(overlapFor(again, key, [])).toEqual(overlapFor(merged, key, []));
    }
  });

  it('reads the three shapes nix path-info --json has printed', () => {
    const p = `/nix/store/${'2'.repeat(32)}-hello-2.12.1`;
    const want = [[`${'2'.repeat(32)}-hello-2.12.1`, 1234]];
    expect(pathInfoEntries([{ path: p, narSize: 1234 }])).toEqual(want);
    expect(pathInfoEntries({ [p]: { narSize: 1234, references: [] } })).toEqual(want);
    expect(
      pathInfoEntries({ info: { [`${'2'.repeat(32)}-hello-2.12.1`]: { narSize: 1234 } } }),
    ).toEqual(want);
    expect(() => pathInfoEntries({ [p]: null })).toThrow(/NAR size/);
    expect(() => pathInfoEntries({ '/tmp/x': { narSize: 1 } })).toThrow(/not a store path/);
  });
});

describe('overlap arithmetic', () => {
  it('counts a path two checked siblings share once: zero double counting', () => {
    const set = fixtureSet();
    const beta = overlapFor(set, ALPHA, [BETA])!;
    const gamma = overlapFor(set, ALPHA, [GAMMA])!;
    const both = overlapFor(set, ALPHA, [BETA, GAMMA])!;
    expect(beta.added.bytes).toBe(1915 * MIB);
    expect(gamma.added.bytes).toBe(1936 * MIB);
    // 990 own + rust 1500 + webkitgtk 390 + source 5 + python 400 + source 6
    expect(both.total.shellBytes).toBe(3291 * MIB);
    expect(both.total.sourceBytes).toBe(250 * MIB);
    expect(both.added.bytes).toBe(2351 * MIB);
    // The 1500 MiB rust both carry is the whole difference from adding them up.
    expect(beta.added.bytes + gamma.added.bytes - both.added.bytes).toBe(1500 * MIB);
    // The union, recomputed by hand from distinct store paths.
    const ids = new Set([ALPHA, BETA, GAMMA].flatMap(k => set.repos.get(k)!.paths));
    expect([...ids].reduce((n, i) => n + set.paths[i]!.bytes, 0)).toBe(both.total.shellBytes);
    // Each checked sibling's figure is what unchecking it removes.
    const sib = (o: typeof both, k: string) => o.siblings.find(s => s.key === k)!;
    expect(sib(both, GAMMA).delta).toBe(both.total.bytes - beta.total.bytes);
    expect(sib(both, BETA).delta).toBe(both.total.bytes - gamma.total.bytes);
    expect(sib(both, GAMMA)).toMatchObject({
      checked: true,
      shared: 2100 * MIB,
      drift: 0,
      unique: 406 * MIB,
      delta: 436 * MIB,
    });
  });

  it('flags the same versioned package at another pin as pin drift, never an unversioned name', () => {
    const o = overlapFor(fixtureSet(), ALPHA, [])!;
    const beta = o.siblings.find(s => s.key === BETA)!;
    expect(beta).toMatchObject({
      available: true,
      checked: false,
      shared: 600 * MIB,
      drift: 390 * MIB,
      unique: 1505 * MIB,
      sourceBytes: 20 * MIB,
      delta: 1915 * MIB,
      shellBytes: 2495 * MIB,
    });
    const gamma = o.siblings.find(s => s.key === GAMMA)!;
    expect(gamma).toMatchObject({ drift: 0, unique: 1906 * MIB });
    // With beta checked, gamma's `source` differs from beta's by hash but is unversioned: new, not drift.
    const withBeta = overlapFor(fixtureSet(), ALPHA, [BETA])!.siblings.find(s => s.key === GAMMA)!;
    expect(withBeta.drift).toBe(0);
    expect(withBeta.top.find(t => t.name === 'source')).toMatchObject({
      drift: false,
      bytes: 6 * MIB,
    });
    // The set's second pins: alpha's 380 MiB webkitgtk beside beta's 390 MiB.
    expect(overlapFor(fixtureSet(), ALPHA, [BETA])!.total.drift).toBe(380 * MIB);
    expect(overlapFor(fixtureSet(), ALPHA, [GAMMA])!.total.drift).toBe(0);
  });

  it('names the three heaviest paths a sibling adds, heaviest first', () => {
    const beta = overlapFor(fixtureSet(), ALPHA, [])!.siblings.find(s => s.key === BETA)!;
    expect(beta.top).toEqual([
      { name: 'rust-1.80.0', bytes: 1500 * MIB, drift: false },
      { name: 'webkitgtk-2.44.1', bytes: 390 * MIB, drift: true },
      { name: 'source', bytes: 5 * MIB, drift: false },
    ]);
  });

  it('ranks the added paths by size, not by their order in the closure', () => {
    const p = (c: string, name: string, mib: number) => ({
      path: `/nix/store/${c.repeat(32)}-${name}`,
      bytes: mib * MIB,
    });
    const { closures } = parseClosures(
      {
        schema: CLOSURES_SCHEMA,
        measuredAt: '2026-12-15T00:00:00Z',
        storePaths: [
          p('a', 'small-1.0', 1),
          p('b', 'medium-1.0', 50),
          p('c', 'tiny-1.0', 0.5),
          p('d', 'huge-1.0', 900),
          p('f', 'large-1.0', 300),
        ],
        repos: [
          { repo: 'app', sourceBytes: 0, directDeps: ['lib'], pathIds: [] },
          { repo: 'lib', sourceBytes: 0, pathIds: [0, 1, 2, 3, 4] },
        ],
      },
      NOW,
    );
    expect(overlapFor(closures, 'app', [])!.siblings[0]!.top.map(t => t.name)).toEqual([
      'huge-1.0',
      'large-1.0',
      'medium-1.0',
    ]);
  });

  it('adds the develop set to the halves a disk need is summed from, and to a stated steady need and restore peak', () => {
    const o = overlapFor(fixtureSet(), ALPHA, [BETA])!;
    // A need summed from its parts (no disk.steady): the Nix and sources halves grow.
    const parts = {
      'bundle.nixUnpacked': 2048 * MIB,
      'bundle.sourcesUnpacked': 50 * MIB,
      'disk.clean': 300 * MIB,
    };
    expect(figuresWithDevelopSet(parts, o)).toEqual({
      'bundle.nixUnpacked': (2048 + 1895) * MIB,
      'bundle.sourcesUnpacked': (50 + 20) * MIB,
      'disk.clean': 300 * MIB,
    });
    // Without a bundle figure, the repository's own dev shell and sources stand in.
    expect(figuresWithDevelopSet({ 'memory.testPeak': 1 }, o)).toEqual({
      'memory.testPeak': 1,
      'bundle.nixUnpacked': (990 + 1895) * MIB,
      'bundle.sourcesUnpacked': (200 + 20) * MIB,
    });
    // A stated steady need and restore peak grow by everything added.
    expect(
      figuresWithDevelopSet({ 'disk.steady': MIB, 'bundle.restorePeak': 2 * MIB }, o),
    ).toMatchObject({
      'disk.steady': (1 + 1915) * MIB,
      'bundle.restorePeak': (2 + 1915) * MIB,
    });
  });

  it('resolves a dependency outside the scope, and lists one with no closure as unavailable', () => {
    const o = overlapFor(fixtureSet(), ALPHA, ['main:omega-new'])!;
    expect(o.siblings.map(s => [s.key, s.available])).toEqual([
      [BETA, true],
      [GAMMA, true],
      ['delta-docs', true],
      ['main:omega-new', false],
    ]);
    expect(o.checked).toEqual([]);
    expect(o.siblings.find(s => s.key === 'delta-docs')).toMatchObject({
      shared: 100 * MIB,
      unique: 15 * MIB,
      delta: 25 * MIB,
    });
    expect(overlapFor(fixtureSet(), 'zeta-tool', [])).toBeNull();
  });
});

describe('develop set in the panel', () => {
  it('checks and unchecks siblings through the devset action, refusing what cannot be checked', () => {
    let s = overlapState();
    s = check(s, BETA);
    expect(s.devSets[ALPHA]).toEqual([BETA]);
    s = check(s, GAMMA);
    expect(s.devSets[ALPHA]).toEqual([BETA, GAMMA]);
    expect(check(s, BETA).devSets[ALPHA]).toEqual([GAMMA]);
    expect(act(s, `devset:${ALPHA}|main:omega-new`)).toBeNull();
    expect(act(s, `devset:${ALPHA}|nobody`)).toBeNull();
    expect(act(s, `devset:${ALPHA}`)).toBeNull();
    expect(act(s, `devset:zeta-tool|${BETA}`)).toBeNull();
  });

  it('flips the selected tier verdict live as siblings are checked: fits, fits-with-tuning, does-not-fit', () => {
    // Codex Plus: 8 GiB disk, 10 % headroom. alpha-service needs 5939.2 MiB (its restore peak) alone.
    let s = overlapState('codex-plus');
    const verdict = () =>
      dom(renderWeb(s)).querySelector('[data-devset-verdict]')!.getAttribute('data-devset-verdict');
    const row = s.rows.find(r => r.key === ALPHA)!;
    expect(developSetOf(s, row)!.fit!.disk.need).toBe(6227702579);
    expect(verdict()).toBe('fits');
    s = check(s, BETA); // + 1915 MiB = 7854.2 MiB, above 90 % of 8192
    expect(developSetOf(s, row)!.fit!.disk.need).toBe(6227702579 + 1915 * MIB);
    expect(verdict()).toBe('fits-with-tuning');
    s = check(s, GAMMA); // + 2351 MiB = 8290.2 MiB, above 8192
    expect(verdict()).toBe('does-not-fit');
    const text = dom(renderWeb(s)).querySelector('[data-devset-verdict]')!.textContent!;
    expect(text).toContain('On Codex Plus with this develop set: does-not-fit');
    expect(text).toContain('disk 8.10 GiB of 8.00 GiB, 98.2 MiB over');
    // The row's own verdict is unchanged: the develop set is a what-if.
    expect(
      dom(renderWeb(s)).querySelector(`tr[data-repo="${ALPHA}"]`)!.getAttribute('data-verdict'),
    ).toBe('fits');
    // Another tier re-judges the same set.
    s = act(s, 'tier:cursor-cloud')!;
    expect(verdict()).toBe('fits');
  });

  it('renders each sibling as a checkbox with a three-part bar, its delta, its heaviest additions, and the total', () => {
    const s = check(overlapState(), BETA);
    const doc = dom(renderWeb(s));
    const sec = doc.querySelector(`section.ahcf-devset[data-devset="${ALPHA}"]`)!;
    expect(sec.querySelector('h4')!.textContent).toBe('Develop set & dependency overlap');
    const items = [...sec.querySelectorAll('li[data-sibling]')];
    expect(items.map(li => li.getAttribute('data-sibling'))).toEqual([
      BETA,
      GAMMA,
      'delta-docs',
      'main:omega-new',
    ]);
    const beta = items[0]!;
    const box = beta.querySelector('[role="checkbox"]')!;
    expect(box.getAttribute('aria-checked')).toBe('true');
    expect(box.getAttribute('data-ah-action')).toBe(`devset:${ALPHA}|${BETA}`);
    const segs = [...beta.querySelectorAll('.ahcf-ovbar span')].map(e => [
      e.className,
      (e as HTMLElement).style.flexGrow,
    ]);
    // 600 / 390 / 1505 of beta's 2495 MiB dev shell
    expect(segs).toEqual([
      ['ahcf-tone-success', '24'],
      ['ahcf-tone-warning', '15.6'],
      ['ahcf-tone-error', '60.3'],
    ]);
    expect(beta.querySelector('[data-overlap="delta"]')!.textContent).toBe('+1.87 GiB');
    expect(beta.querySelector('[data-overlap="parts"]')!.textContent).toBe(
      'shared 600 MiB · pin drift 390 MiB · new 1.47 GiB · sources 20.0 MiB · heaviest added: +1.46 GiB rust-1.80.0, +390 MiB webkitgtk-2.44.1 (pin drift), +5.00 MiB source',
    );
    // gamma, unchecked, is figured against the set with beta: rust is already in it.
    const gamma = items[1]!;
    expect(gamma.querySelector('[role="checkbox"]')!.getAttribute('aria-checked')).toBe('false');
    expect(gamma.querySelector('[data-overlap="delta"]')!.textContent).toBe('+436 MiB');
    const omega = items[3]!;
    expect(omega.getAttribute('data-available')).toBe('false');
    expect(omega.querySelector('button')!.hasAttribute('disabled')).toBe(true);
    expect(omega.querySelector('button')!.hasAttribute('data-ah-action')).toBe(false);
    const total = sec.querySelector('[data-devset-total]')!;
    expect(Number(total.getAttribute('data-devset-total'))).toBe((1190 + 1915) * MIB);
    expect(total.textContent).toBe(
      'alpha-service alone: sources 200 MiB + dev shell 990 MiB = 1.16 GiB. With 1 sibling: 3.03 GiB (+1.87 GiB: sources +20.0 MiB, dev shells +1.85 GiB), of which 380 MiB are second pins of the same packages.',
    );
  });

  it('explains how to record a closure when the repository has none', () => {
    const s = workspaceState({ closures: fixtureSet(), expanded: 'zeta-tool' });
    const sec = dom(renderWeb(s)).querySelector('section.ahcf-devset[data-devset="zeta-tool"]')!;
    const note = sec.querySelector('[data-devset-missing]')!.textContent!;
    expect(note).toContain('No dev shell closure is recorded for zeta-tool');
    expect(note).toContain('ah-cloud-fit closure --checkout <path to zeta-tool> --dep <sibling>…');
    expect(note).toContain('nix path-info --recursive --json');
    expect(sec.querySelector('li')).toBeNull();
    // Without any closures at all, the same.
    expect(
      dom(renderWeb(workspaceState({ expanded: ALPHA }))).querySelector('[data-devset-missing]'),
    ).not.toBeNull();
  });

  it('sums the develop set up in the TUI once a sibling is checked, when space permits', () => {
    const strip = (t: string) =>
      t.replace(new RegExp(`${String.fromCharCode(27)}\\[[0-9;]*m`, 'g'), '');
    let s = overlapState('codex-plus');
    expect(strip(renderTui(s, { cols: 118, rows: 10 }))).not.toContain('dev set');
    s = check(check(s, BETA), GAMMA);
    const wide = strip(renderTui(s, { cols: 118, rows: 10 })).split('\r\n');
    expect(wide).toContain(
      'dev set alpha-service + beta-lib gamma-app: 3.46 GiB (+2.30 GiB) → NO-FIT',
    );
    const narrow = strip(renderTui(s, { cols: 58, rows: 6 })).split('\r\n');
    expect(narrow).toContain('dev set alpha-service +2: 3.46 GiB (+2.30 GiB) → NO-FIT');
    // A 118 x 6 box keeps its lines for the repositories.
    expect(strip(renderTui(s, { cols: 118, rows: 6 }))).not.toContain('dev set');
  });
});

describe('frame size with develop sets', () => {
  it('a 400-repository workspace with an expanded row of 64 recorded siblings, all checked, stays within the budget', () => {
    const base = fixtureRecords();
    const many = Array.from({ length: 400 }, (_, i) => ({
      ...base[i % base.length]!,
      repo: `repository-number-${i}`,
      scope: 'workspace',
    }));
    const rows = [...viewsOf(many).values()].map(v => rowOf(v, null, SETTINGS, NOW));
    // Every repository has a 2000-path dev shell; 1500 paths are a shared toolchain.
    const storePaths = Array.from({ length: 1500 + 400 * 500 }, (_, i) => ({
      path: `/nix/store/${String(i).padStart(32, '0')}-package-number-${i}-1.0`,
      bytes: 1000 + i,
    }));
    const doc = {
      schema: CLOSURES_SCHEMA,
      measuredAt: '2026-12-15T00:00:00Z',
      storePaths,
      repos: Array.from({ length: 400 }, (_, i) => ({
        repo: `repository-number-${i}`,
        scope: 'workspace',
        sourceBytes: 1_000_000,
        directDeps:
          i === 0
            ? Array.from({ length: MAX_DIRECT_DEPS }, (_, j) => `repository-number-${j + 1}`)
            : [],
        pathIds: [
          ...Array.from({ length: 1500 }, (_, j) => j),
          ...Array.from({ length: 500 }, (_, j) => 1500 + i * 500 + j),
        ],
      })),
    };
    const { closures, rejected } = parseClosures(doc, NOW);
    expect(rejected).toEqual([]);
    const key = 'workspace:repository-number-0';
    expect(rows.some(r => r.key === key)).toBe(true);
    let state = panelState({ tiers: DEFAULT_TIERS, rows, expanded: key, closures });
    for (let j = 1; j <= MAX_DIRECT_DEPS; j++)
      state = reduceEvent(state, {
        type: 'action',
        name: `devset:${key}|workspace:repository-number-${j}`,
      })!;
    expect(state.devSets[key]).toHaveLength(MAX_DIRECT_DEPS);
    const html = renderWeb(state);
    const d = dom(html);
    expect(d.querySelectorAll('section.ahcf-devset li[data-sibling]')).toHaveLength(
      MAX_DIRECT_DEPS,
    );
    expect(d.querySelectorAll('section.ahcf-devset [aria-checked="true"]')).toHaveLength(
      MAX_DIRECT_DEPS,
    );
    expect(Buffer.byteLength(html, 'utf8')).toBeLessThan(DEFAULT_BUDGET.maxFrameBytes);
  });
});

describe('spool closures', () => {
  it('ingests a closures document into the closures file, merges a second one, and leaves the series alone', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'ah-cfm-closures-'));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    mkdirSync(join(dir, INCOMING), { recursive: true });
    writeFileSync(join(dir, INCOMING, 'a.json'), readFileSync(FIXTURE, 'utf8'));
    const appended: string[] = [];
    const first = await ingestSpool(dir, async series => void appended.push(series), NOW);
    expect(first).toMatchObject({ files: 1, records: 0, rejected: 0, closures: 4, problems: [] });
    expect(appended).toEqual([]);
    expect((await readClosures(dir)).repos.size).toBe(4);
    writeFileSync(
      join(dir, INCOMING, 'b.json'),
      JSON.stringify({
        schema: CLOSURES_SCHEMA,
        measuredAt: '2026-12-15T18:00:00Z',
        storePaths: [{ path: `/nix/store/${'3'.repeat(32)}-zig-0.13.0`, bytes: 7 }],
        repos: [
          { repo: 'zeta-tool', sourceBytes: 3, pathIds: [0] },
          { repo: 'bad name!', sourceBytes: 3, pathIds: [0] },
        ],
      }),
    );
    const second = await ingestSpool(dir, async () => {}, NOW);
    expect(second).toMatchObject({ files: 1, closures: 1, rejected: 1 });
    const set = await readClosures(dir);
    expect([...set.repos.keys()].sort()).toEqual(
      [ALPHA, BETA, GAMMA, 'delta-docs', 'zeta-tool'].sort(),
    );
    expect(overlapFor(set, ALPHA, [BETA])!.added.bytes).toBe(1915 * MIB);
    // The file is closures documents, one per line, readable by the same parser.
    const lines = readFileSync(join(dir, CLOSURES_FILE), 'utf8').trim().split('\n');
    expect(lines.map(l => JSON.parse(l).schema)).toEqual([CLOSURES_SCHEMA, CLOSURES_SCHEMA]);
    // An empty storage directory has none.
    const fresh = mkdtempSync(join(tmpdir(), 'ah-cfm-closures-'));
    cleanups.push(() => rmSync(fresh, { recursive: true, force: true }));
    expect((await readClosures(fresh)).repos.size).toBe(0);
  });
});
