// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M2 "cloud-fit records, importers, freshness and fit"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Workspace-Cloud-Fit-Monitor.md § Record format, § Store, § Freshness,
 * § Fit verdicts, § Regressions).
 *
 * The plugin's pure modules over the synthetic fixtures in
 * `fixtures/cloud-fit-monitor/` (see its README.md). Nothing is mocked: the
 * modules do no I/O.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  BASELINE_SCHEMA,
  parseSpool,
  recordLine,
  recordsFromBaseline,
  repoKey,
  validateRecord,
  type MeasurementRecord,
} from '../plugins/cloud-fit-monitor/records.mjs';
import {
  DEFAULT_TIERS,
  GIB,
  diskNeed,
  fitAll,
  fitFor,
  formatBytes,
  memoryNeed,
  type Tier,
} from '../plugins/cloud-fit-monitor/fit.mjs';
import {
  META_SERIES,
  buildViews,
  figureValues,
  memoryStatus,
  recordToPoints,
  type StoredPoint,
} from '../plugins/cloud-fit-monitor/store.mjs';
import {
  classifyFreshness,
  contributingCommits,
  regressions,
} from '../plugins/cloud-fit-monitor/freshness.mjs';

const FIXTURES = fileURLToPath(new URL('./fixtures/cloud-fit-monitor/', import.meta.url));
const read = (name: string) => readFileSync(`${FIXTURES}${name}`, 'utf8');
const NOW = Date.parse('2026-12-16T00:00:00Z');
const M = 2 ** 20;
const sha = (c: string) => c.repeat(40);

/** The views of some records, through the store's points (as the plugin builds them). */
function viewsOf(records: MeasurementRecord[]) {
  const bySeries = new Map<string, StoredPoint[]>();
  for (const r of records) {
    for (const [series, points] of recordToPoints(r)) {
      bySeries.set(series, [...(bySeries.get(series) ?? []), ...points]);
    }
  }
  return buildViews(bySeries);
}

describe('records: the three spool formats', () => {
  it('reads native records and rejects each invalid line with its reason', () => {
    const parsed = parseSpool(read('measurements.jsonl'), NOW);
    expect(parsed.records.map(r => [r.repo, r.provenance, r.commit[0]])).toEqual([
      ['delta-docs', 'manual', 'e'],
      ['delta-docs', 'passive-runquota', 'f'],
    ]);
    const first = parsed.records[0]!;
    expect(first.figures).toEqual({
      'bundle.nixUnpacked': 2 * GIB,
      'bundle.nixCompressed': 800 * M,
      'bundle.sourcesUnpacked': 50 * M,
      'bundle.sourcesCompressed': 20 * M,
      'disk.clean': 300 * M,
      'disk.incremental': 256 * M,
      'memory.buildPeak': 600 * M,
      'memory.testPeak': 900 * M,
    });
    expect(first.status).toEqual({ buildOk: true, testsRan: true, testsPassed: true });
    expect(parsed.rejected).toEqual([
      { line: 3, reason: 'the record carries no figure' },
      { line: 4, reason: 'url must be https:' },
      { line: 5, reason: 'url carries credentials' },
      { line: 6, reason: 'measuredAt is in the future' },
      { line: 7, reason: 'figure disk.clean must be a whole number of bytes' },
      { line: 8, reason: 'commit is missing or not allowed' },
      { line: 9, reason: 'not JSON' },
    ]);
    // A record survives the CLI's line format unchanged.
    expect(validateRecord(JSON.parse(recordLine(first)), NOW)).toEqual(first);
  });

  it('groups custom-metrics lines into records and ignores other metrics', () => {
    const parsed = parseSpool(read('metrics.jsonl'), NOW);
    expect(parsed.ignored).toBe(1);
    expect(parsed.records).toEqual([
      expect.objectContaining({
        repo: 'zeta-tool',
        provenance: 'ci',
        url: 'https://github.com/example/zeta-tool',
        figures: { 'bundle.nixUnpacked': 3 * GIB, 'bundle.restorePeak': 4 * GIB },
      }),
      expect.objectContaining({
        repo: 'zeta-tool',
        provenance: 'passive-bundle',
        figures: { 'memory.testPeak': 700 * M },
      }),
    ]);
    expect(parsed.rejected.map(r => r.reason)).toEqual([
      'metric cloud-fit.memory.nope is not a cloud-fit figure',
      'unit must be bytes',
    ]);
  });

  it('maps a workspace baseline document field by field', () => {
    const parsed = parseSpool(read('baseline-synthetic.json'), NOW);
    expect(parsed.records.map(repoKey)).toEqual([
      'main:alpha-service',
      'main:beta-lib',
      'main:gamma-app',
      'other:alpha-service',
    ]);
    expect(parsed.rejected).toEqual([
      { line: 0, reason: 'repos[4]: repo is missing or not allowed' },
    ]);
    const [alpha, beta, gamma] = parsed.records;
    // The probe's full commit wins over the 12-digit head, and its start time is the time.
    expect(alpha).toMatchObject({
      commit: sha('a'),
      measuredAt: Date.parse('2026-12-15T10:00:00Z'),
      provenance: 'manual',
      tool: BASELINE_SCHEMA,
      status: { buildOk: true, testsRan: true, testsPassed: true },
    });
    expect(alpha!.figures['memory.buildPeak']).toBe(Math.trunc(1.1 * GIB));
    expect(alpha!.figures['disk.steady']).toBe(4 * GIB + 200 * M + 700 * M + 256 * M);
    expect(alpha!.bottlenecks.map(b => b.label)).toEqual(['target', 'node_modules', 'other']);
    // Bundle sizes only: the root-only Nix half, no probe, the short head, the document's time.
    expect(beta).toMatchObject({ commit: sha('b').slice(0, 12), status: {} });
    expect(beta!.figures['bundle.nixUnpacked']).toBe(3 * GIB);
    expect(beta!.measuredAt).toBe(Date.parse('2026-12-15T12:00:00Z'));
    expect(gamma!.status).toEqual({ buildOk: false, testsRan: false, testsPassed: false });
    // URLs from the CLI's --resolve-urls map.
    const withUrls = recordsFromBaseline(JSON.parse(read('baseline-synthetic.json')), NOW, {
      urls: { 'main/beta-lib': 'https://github.com/example/beta-lib' },
    });
    expect(withUrls.records[1]!.url).toBe('https://github.com/example/beta-lib');
    expect(recordsFromBaseline({ schema: 'other' }, NOW).rejected).toHaveLength(1);
  });
});

describe('fit verdicts', () => {
  const tier: Tier = { id: 't', name: 'T', vcpu: 2, ramGiB: 8, swapGiB: 8, diskGiB: 10 };
  const fullAt = (disk: number, mem: number) => ({ 'disk.steady': disk, 'memory.testPeak': mem });

  it('decides each verdict at its boundary, and never counts swap', () => {
    const cap = 10 * GIB;
    const margin = cap * 0.9;
    const v = (f: Record<string, number>, status = {}) => fitFor(f, status, tier, 10).verdict;
    expect(v(fullAt(Math.floor(margin), 1 * GIB))).toBe('fits');
    expect(v(fullAt(Math.floor(margin) + 1, 1 * GIB))).toBe('fits-with-tuning');
    expect(v(fullAt(cap, 1 * GIB))).toBe('fits-with-tuning');
    expect(v(fullAt(cap + 1, 1 * GIB))).toBe('does-not-fit');
    // 8 GiB RAM + 8 GiB swap: 9 GiB of memory does not fit (swap is not RAM).
    expect(v(fullAt(1 * GIB, 9 * GIB))).toBe('does-not-fit');
    expect(v(fullAt(1 * GIB, 8 * GIB))).toBe('fits-with-tuning');
    // Disk known, memory not: incomplete while it fits...
    expect(v({ 'disk.steady': 1 * GIB })).toBe('incomplete');
    // ...and a lower bound alone decides does-not-fit.
    expect(v({ 'bundle.nixUnpacked': 11 * GIB })).toBe('does-not-fit');
    expect(v({ 'memory.buildPeak': 9 * GIB })).toBe('does-not-fit');
    // Tests that did not run to a verdict leave memory unknown.
    expect(v(fullAt(1 * GIB, 1 * GIB), { testsRan: false })).toBe('incomplete');
    expect(v({})).toBe('unmeasured');
    // The headroom option moves the boundary.
    expect(fitFor(fullAt(Math.floor(margin) + 1, GIB), {}, tier, 0).verdict).toBe('fits');
  });

  it('derives the steady need and the restore peak when they are not given, and names the bottleneck', () => {
    const f = {
      'bundle.nixUnpacked': 4 * GIB,
      'bundle.nixCompressed': 1 * GIB,
      'bundle.sourcesUnpacked': 1 * GIB,
      'disk.clean': 2 * GIB,
      'disk.incremental': 1 * GIB,
    };
    // Steady: 4 + 1 + 2 + 1 = 8; restore: 4 + 1 + 1 = 6.
    expect(diskNeed(f)).toMatchObject({ known: true, need: 8 * GIB });
    const restoreHeavy = { ...f, 'bundle.restorePeak': 9 * GIB };
    expect(diskNeed(restoreHeavy)).toMatchObject({ known: true, need: 9 * GIB });
    // Without disk.clean the steady need is unknown; the lower bound is the restore peak.
    expect(diskNeed({ 'bundle.nixUnpacked': 4 * GIB, 'bundle.nixCompressed': GIB })).toMatchObject({
      known: false,
      need: null,
      lowerBound: 5 * GIB,
    });
    expect(memoryNeed({ 'memory.buildPeak': 2 * GIB, 'memory.testPeak': GIB })).toMatchObject({
      known: true,
      need: 2 * GIB,
    });
    const r = fitFor({ ...f, 'memory.testPeak': GIB }, {}, tier);
    expect(r.bottleneck).toEqual({ dimension: 'disk', label: 'nix', bytes: 4 * GIB, ratio: 0.8 });
    expect(formatBytes(4 * GIB)).toBe('4.00 GiB');
    expect(formatBytes(1536)).toBe('1.50 KiB');
    expect(formatBytes(null)).toBe('—');
  });

  it('gives the synthetic baseline the verdicts its figures imply on the default tiers', () => {
    const views = viewsOf(parseSpool(read('baseline-synthetic.json'), NOW).records);
    const verdicts = (key: string) => {
      const v = views.get(key)!;
      return Object.fromEntries(
        fitAll(figureValues(v), memoryStatus(v), DEFAULT_TIERS).map(r => [r.tier, r.verdict]),
      );
    };
    // Steady 5.13 GiB, restore 5.8 GiB, 1.4 GiB memory: within 90 % of 8 GiB only on the larger tiers.
    expect(verdicts('main:alpha-service')).toEqual({
      'codex-plus': 'fits',
      'copilot-default': 'fits',
      'antigravity-ultra': 'fits',
      'claude-code-web': 'fits',
      'codex-pro': 'fits',
      'cursor-cloud': 'fits',
    });
    // Bundle sizes only: incomplete everywhere.
    expect(new Set(Object.values(verdicts('main:beta-lib')))).toEqual(new Set(['incomplete']));
    // 36 GiB steady: too big up to 32 GiB; its tests did not run, so memory is unknown above that.
    expect(verdicts('main:gamma-app')).toEqual({
      'codex-plus': 'does-not-fit',
      'copilot-default': 'does-not-fit',
      'antigravity-ultra': 'incomplete',
      'claude-code-web': 'does-not-fit',
      'codex-pro': 'does-not-fit',
      'cursor-cloud': 'incomplete',
    });
  });
});

describe('store views, freshness and regressions', () => {
  const records = parseSpool(read('measurements.jsonl'), NOW).records;
  const settings = { staleAfterMs: 14 * 86_400_000, staleAfterCommits: 50 };

  it('builds a view of the newest point per figure, each with its own commit and provenance', () => {
    const views = viewsOf(records);
    const delta = views.get('delta-docs')!;
    expect(delta.url).toBe('https://github.com/example/delta-docs');
    expect(delta.branch).toBe('main');
    expect(delta.figures['memory.testPeak']).toEqual({
      value: 1100 * M,
      commit: sha('f'),
      measuredAt: Date.parse('2026-12-15T09:00:00Z'),
      provenance: 'passive-runquota',
      envDigest: 'sha256:aaa',
      testsRan: true,
    });
    expect(delta.figures['memory.buildPeak']).toMatchObject({
      commit: sha('e'),
      provenance: 'manual',
    });
    expect(delta.meta).toMatchObject({
      provenance: 'passive-runquota',
      status: { testsRan: true },
    });
    expect(contributingCommits(delta).sort()).toEqual([sha('e'), sha('f')]);
    // A record appended twice gives one view with the same figures.
    const twice = viewsOf([...records, ...records]).get('delta-docs')!;
    expect(figureValues(twice)).toEqual(figureValues(delta));
    // The metadata survives the label round-trip.
    const first = viewsOf([records[0]!]).get('delta-docs')!;
    expect(first.meta?.bottlenecks).toEqual([
      { dimension: 'disk', label: 'node_modules', bytes: 200 * M },
    ]);
    expect(recordToPoints(records[0]!).get(META_SERIES)![0]!.labels['host']).toBe('laptop');
  });

  it('judges freshness on the oldest contributing record: commits behind, age, digest, tip not read', () => {
    const delta = viewsOf(records).get('delta-docs')!;
    const tip = (e: number | null, f: number | null) => ({
      branch: 'main',
      behind: new Map([
        [sha('e'), e],
        [sha('f'), f],
      ]),
    });
    // Within both limits: fresh.
    expect(classifyFreshness(delta, tip(10, 2), settings, NOW)).toMatchObject({
      state: 'fresh',
      behind: 10,
      tipRead: true,
    });
    // The OLDER figure's commit is 60 behind: stale, although the newest is 2 behind.
    expect(classifyFreshness(delta, tip(60, 2), settings, NOW)).toMatchObject({
      state: 'stale',
      reasons: ['60 commits behind main'],
    });
    // The tip not read: age alone, and the row says so.
    expect(classifyFreshness(delta, null, settings, NOW)).toMatchObject({
      state: 'fresh',
      tipRead: false,
    });
    expect(classifyFreshness(delta, tip(null, null), settings, NOW).tipRead).toBe(false);
    const later = NOW + 15 * 86_400_000;
    expect(classifyFreshness(delta, null, settings, later)).toMatchObject({
      state: 'stale',
      reasons: ['measured 17 d ago'],
    });
    // A passive update with another environment digest makes the older figures stale.
    const changed = viewsOf([records[0]!, { ...records[1]!, envDigest: 'sha256:bbb' }]).get(
      'delta-docs',
    )!;
    expect(classifyFreshness(changed, tip(1, 0), settings, NOW)).toMatchObject({
      state: 'stale',
      reasons: ['the environment changed since an older figure'],
    });
    // No figure at all.
    const empty = { key: 'x', repo: 'x', scope: '', figures: {}, history: {}, meta: null };
    expect(classifyFreshness(empty, null, settings, NOW).state).toBe('unmeasured');
  });

  it('flags a regression only against an earlier commit, at the threshold', () => {
    const delta = viewsOf(records).get('delta-docs')!;
    // 900 MiB -> 1100 MiB at a later commit: +22 %.
    const found = regressions(delta, 10);
    expect(found).toEqual([
      expect.objectContaining({
        figure: 'memory.testPeak',
        from: 900 * M,
        to: 1100 * M,
        fromCommit: sha('e'),
      }),
    ]);
    expect(found[0]!.pct).toBeCloseTo(22.2, 1);
    expect(regressions(delta, 23)).toEqual([]);
    // A re-measure at the same commit is not a regression.
    const same = viewsOf([records[0]!, { ...records[1]!, commit: sha('e') }]).get('delta-docs')!;
    expect(regressions(same, 10)).toEqual([]);
  });
});
