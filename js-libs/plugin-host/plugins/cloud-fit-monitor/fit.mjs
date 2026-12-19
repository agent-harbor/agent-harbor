// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Fit verdicts: a repository's disk and memory needs against a cloud tier's
 * envelope (specs/Workspace-Cloud-Fit-Monitor.md § Fit verdicts). This is the
 * one verdict rule the panel and, later, the `ah cloud fit` gate share
 * (CFM-M7).
 *
 * Pure: every function takes figures and a tier and returns data.
 */

/** Bytes in a GiB: tiers are stated in GiB (2^30 bytes). */
export const GIB = 2 ** 30;

/**
 * @typedef {{
 *   id: string,
 *   name: string,
 *   vcpu: number,
 *   ramGiB: number,
 *   swapGiB?: number,
 *   diskGiB: number,
 *   note?: string,
 *   billing?: string,
 * }} Tier
 *   `billing`: what the LLM provider charges for its cloud VM, and its limits.
 * @typedef {'does-not-fit' | 'fits-with-tuning' | 'fits' | 'incomplete' | 'unmeasured'} Verdict
 * @typedef {{ value: number }} FigureLike
 * @typedef {Readonly<Record<string, number | undefined>>} Figures
 *   `<group>.<name>` -> bytes, as `records.mjs` names them
 * @typedef {{
 *   known: boolean,
 *   need: number | null,
 *   lowerBound: number | null,
 *   terms: { label: string, bytes: number }[],
 * }} Need
 *   `need` is set when `known`; `lowerBound` is the largest known term (null
 *   when none is known); `terms` are what the need adds up, for the
 *   bottleneck.
 * @typedef {{
 *   tier: string,
 *   verdict: Verdict,
 *   disk: { need: number | null, lowerBound: number | null, capacity: number },
 *   memory: { need: number | null, capacity: number },
 *   bottleneck: { dimension: 'disk' | 'memory', label: string, bytes: number, ratio: number } | null,
 * }} FitResult
 */

/** Codex Plus and Codex Pro share their billing. */
const CODEX_BILLING =
  'No separate VM fee: tasks draw on the ChatGPT/Codex plan quota. Runtime bounded per task (~1–30 min) and by plan concurrency; credits on eligible plans.';

/**
 * The cloud coding agents' VMs as the 2026-12-15 hardware table measured them,
 * with each provider's billing and limits as specs/3rd-Party-Agents/
 * Cloud-Coding-Agents-Summary.md verified them on 2026-12-14 (Cursor
 * remeasured 2026-12-15; Antigravity Ultra's CPU, RAM and swap remeasured
 * 2026-12-16 by the bundle pilot).
 *
 * @type {readonly Tier[]}
 */
export const DEFAULT_TIERS = Object.freeze(
  [
    {
      id: 'codex-plus',
      name: 'Codex Plus',
      vcpu: 2,
      ramGiB: 8,
      swapGiB: 0,
      diskGiB: 8,
      billing: CODEX_BILLING,
    },
    {
      id: 'copilot-default',
      name: 'Copilot default (private)',
      vcpu: 2,
      ramGiB: 8,
      swapGiB: 0,
      diskGiB: 14,
      billing:
        'Billed per session in GitHub AI Credits / premium requests, and the VM consumes GitHub Actions minutes: free on public repositories, metered on private ones (larger runners multiply). Self-hosted or ARC runners avoid hosted minutes.',
    },
    {
      id: 'antigravity-ultra',
      name: 'Antigravity Ultra',
      vcpu: 4,
      ramGiB: 15,
      swapGiB: 7,
      diskGiB: 90,
      note: 'free root overlay',
      billing:
        'No VM fee: the shared 5-hour and weekly plan quota. A separate daily remote-agent environment time cap resets at midnight PT (hours undocumented). BYOK Gemini API keys do not apply to cloud sessions.',
    },
    {
      id: 'claude-code-web',
      name: 'Claude Code Web',
      vcpu: 4,
      ramGiB: 16,
      swapGiB: 0,
      diskGiB: 30,
      billing:
        'No VM fee: the unified plan quota (parallel cloud runs draw it down faster). Subject to concurrency and a ~5 min setup-script cap.',
    },
    {
      id: 'codex-pro',
      name: 'Codex Pro/Business/Enterprise',
      vcpu: 4,
      ramGiB: 16,
      swapGiB: 0,
      diskGiB: 32,
      billing: CODEX_BILLING,
    },
    {
      id: 'cursor-cloud',
      name: 'Cursor Cloud',
      vcpu: 4,
      ramGiB: 15.6,
      swapGiB: 0,
      diskGiB: 247,
      note: 'free at the 2026-12-15 probe',
      billing:
        'No VM or build fee: model tokens from the included pool, then on-demand. ~8 concurrent agents on Pro and a required dashboard spend cap; pre-warm builds free; snapshots purged after 30 days idle (2026-12-14). The same VM runs Grok Build cloud agents.',
    },
  ].map(t => Object.freeze(t)),
);

/**
 * The verdicts in the table's default order: the fully measured verdicts
 * first (most urgent first), then `incomplete` and `unmeasured`, so a page of
 * 100 rows shows every measured repository ahead of the partly measured ones.
 */
export const VERDICTS = Object.freeze(['does-not-fit', 'fits-with-tuning', 'fits', 'incomplete', 'unmeasured']);

/** Default headroom, percent. */
export const DEFAULT_HEADROOM = 10;

const UNPACKED = Object.freeze([
  ['bundle.nixUnpacked', 'nix'],
  ['bundle.sourcesUnpacked', 'sources'],
  ['bundle.nativeStoreUnpacked', 'native store'],
]);
const COMPRESSED = Object.freeze([
  ['bundle.nixCompressed', 'nix (compressed)'],
  ['bundle.sourcesCompressed', 'sources (compressed)'],
  ['bundle.nativeStoreCompressed', 'native store (compressed)'],
]);

/**
 * @param {Figures} f
 * @param {readonly (readonly string[])[]} parts
 * @returns {{ label: string, bytes: number }[]}
 */
function knownTerms(f, parts) {
  /** @type {{ label: string, bytes: number }[]} */
  const out = [];
  for (const [key, label] of parts) {
    const v = f[/** @type {string} */ (key)];
    if (typeof v === 'number') out.push({ label: /** @type {string} */ (label), bytes: v });
  }
  return out;
}

const sum = (/** @type {{ bytes: number }[]} */ terms) => terms.reduce((n, t) => n + t.bytes, 0);

/**
 * The disk need: max(steady need, restore peak). The steady need is
 * `disk.steady`, else the unpacked bundle parts + `disk.clean` +
 * `disk.incremental` once `disk.clean` is known. The restore peak is
 * `bundle.restorePeak`, else the unpacked parts + the compressed parts. The
 * need is known when the steady need is.
 *
 * @param {Figures} f
 * @returns {Need}
 */
export function diskNeed(f) {
  const unpacked = knownTerms(f, UNPACKED);
  const compressed = knownTerms(f, COMPRESSED);
  /** @type {{ label: string, bytes: number }[]} */
  let steadyTerms = [];
  /** @type {number | null} */
  let steady = null;
  if (typeof f['disk.steady'] === 'number') {
    steady = f['disk.steady'];
    // The largest known part names the bottleneck inside a given steady need.
    steadyTerms = [...unpacked, ...knownTerms(f, [['disk.clean', 'build and test'], ['disk.incremental', 'edit headroom']])];
    if (steadyTerms.length === 0) steadyTerms = [{ label: 'steady need', bytes: steady }];
  } else if (typeof f['disk.clean'] === 'number') {
    steadyTerms = [...unpacked, ...knownTerms(f, [['disk.clean', 'build and test'], ['disk.incremental', 'edit headroom']])];
    steady = sum(steadyTerms);
  }
  /** @type {number | null} */
  let restore = null;
  if (typeof f['bundle.restorePeak'] === 'number') restore = f['bundle.restorePeak'];
  else if (unpacked.length > 0) restore = sum(unpacked) + sum(compressed);
  const lowerCandidates = [steady, restore, unpacked.length ? sum(unpacked) : null].filter(
    /** @returns {v is number} */ v => v !== null,
  );
  const lowerBound = lowerCandidates.length ? Math.max(...lowerCandidates) : null;
  const restoreTerms = typeof f['bundle.restorePeak'] === 'number'
    ? (unpacked.length ? [...unpacked, ...compressed] : [{ label: 'restore peak', bytes: f['bundle.restorePeak'] }])
    : [...unpacked, ...compressed];
  if (steady === null) {
    return { known: false, need: null, lowerBound, terms: restoreTerms };
  }
  const need = Math.max(steady, restore ?? 0);
  return { known: true, need, lowerBound: Math.max(lowerBound ?? 0, need), terms: restore !== null && restore > steady ? restoreTerms : steadyTerms };
}

/**
 * The memory need: max(build peak, test peak). Known when the test peak is
 * known and the tests ran to a verdict (`testsRan` not false).
 *
 * @param {Figures} f
 * @param {{ testsRan?: boolean }} [status]
 * @returns {Need}
 */
export function memoryNeed(f, status = {}) {
  const terms = knownTerms(f, [['memory.buildPeak', 'build'], ['memory.testPeak', 'tests']]);
  const lowerBound = terms.length ? Math.max(...terms.map(t => t.bytes)) : null;
  const known = typeof f['memory.testPeak'] === 'number' && status.testsRan !== false;
  return { known, need: known ? lowerBound : null, lowerBound, terms };
}

/**
 * The verdict for one tier (spec § Fit verdicts). Swap is not counted.
 *
 * @param {Figures} f
 * @param {{ testsRan?: boolean }} status
 * @param {Tier} tier
 * @param {number} [headroomPct]
 * @returns {FitResult}
 */
export function fitFor(f, status, tier, headroomPct = DEFAULT_HEADROOM) {
  const disk = diskNeed(f);
  const memory = memoryNeed(f, status);
  const diskCap = tier.diskGiB * GIB;
  const ramCap = tier.ramGiB * GIB;
  const margin = 1 - Math.min(Math.max(headroomPct, 0), 100) / 100;
  /** @type {Verdict} */
  let verdict;
  if (disk.lowerBound === null && memory.lowerBound === null) verdict = 'unmeasured';
  else if ((disk.lowerBound ?? 0) > diskCap || (memory.lowerBound ?? 0) > ramCap) verdict = 'does-not-fit';
  else if (!disk.known || !memory.known) verdict = 'incomplete';
  else if (/** @type {number} */ (disk.need) > diskCap * margin || /** @type {number} */ (memory.need) > ramCap * margin) {
    verdict = 'fits-with-tuning';
  } else verdict = 'fits';
  return {
    tier: tier.id,
    verdict,
    disk: { need: disk.need, lowerBound: disk.lowerBound, capacity: diskCap },
    memory: { need: memory.need, capacity: ramCap },
    bottleneck: bottleneckOf(disk, memory, diskCap, ramCap),
  };
}

/**
 * The dimension with the highest need-to-capacity ratio, and its largest term.
 *
 * @param {Need} disk
 * @param {Need} memory
 * @param {number} diskCap
 * @param {number} ramCap
 */
function bottleneckOf(disk, memory, diskCap, ramCap) {
  const dims = /** @type {const} */ ([
    ['disk', disk, diskCap],
    ['memory', memory, ramCap],
  ]);
  /** @type {FitResult['bottleneck']} */
  let best = null;
  for (const [dimension, need, cap] of dims) {
    const amount = need.need ?? need.lowerBound;
    if (amount === null || cap <= 0) continue;
    const ratio = amount / cap;
    if (best && best.ratio >= ratio) continue;
    const top = [...need.terms].sort((a, b) => b.bytes - a.bytes)[0];
    best = { dimension, label: top?.label ?? dimension, bytes: top?.bytes ?? amount, ratio };
  }
  return best;
}

/**
 * The verdicts for every tier, in the tiers' order.
 *
 * @param {Figures} f
 * @param {{ testsRan?: boolean }} status
 * @param {readonly Tier[]} tiers
 * @param {number} [headroomPct]
 * @returns {FitResult[]}
 */
export function fitAll(f, status, tiers, headroomPct = DEFAULT_HEADROOM) {
  return tiers.map(t => fitFor(f, status, t, headroomPct));
}

/**
 * Bytes as a short binary size (`512 B`, `3.4 KiB`, `4.18 GiB`), or `—`.
 *
 * @param {number | null | undefined} n
 */
export function formatBytes(n) {
  if (n === null || n === undefined || !Number.isFinite(n)) return '—';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let v = n;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u += 1;
  }
  if (u === 0) return `${Math.round(v)} B`;
  return `${v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)} ${units[u]}`;
}

/**
 * The parts of a tier's hardware envelope, in display order: vCPU, RAM with
 * its swap (`+ N GiB swap`, `no swap` when the tier states 0, nothing when it
 * states none), usable disk, then the tier's note when present.
 * specs/Workspace-Cloud-Fit-Monitor.md § Panel, "Tier hardware".
 *
 * @param {Tier} tier
 * @returns {string[]}
 */
export function tierSpecParts(tier) {
  const swap =
    typeof tier.swapGiB !== 'number' ? '' : tier.swapGiB > 0 ? ` + ${tier.swapGiB} GiB swap` : ', no swap';
  const parts = [`${tier.vcpu} vCPU`, `${tier.ramGiB} GiB RAM${swap}`, `${tier.diskGiB} GiB disk`];
  if (tier.note) parts.push(tier.note);
  return parts;
}

/**
 * A tier's hardware envelope as one line, e.g.
 * `4 vCPU · 15 GiB RAM + 7 GiB swap · 90 GiB disk · free root overlay`.
 *
 * @param {Tier} tier
 */
export function tierSpecs(tier) {
  return tierSpecParts(tier).join(' · ');
}
