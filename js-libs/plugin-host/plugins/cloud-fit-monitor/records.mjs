// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Measurement records: the three spool formats, validated into one shape
 * (specs/Workspace-Cloud-Fit-Monitor.md § Record format).
 *
 *   1. `ah.cloud-fit.measurement.v1` records, one JSON object per line;
 *   2. custom-metrics lines (specs/Plugin-Framework.md § CI Custom Metrics
 *      Scheme) whose `metric` is `cloud-fit.<group>.<figure>`;
 *   3. a whole workspace baseline document, `reprobuild-pm.cloud-fit-baseline.v1`.
 *
 * Spool input is untrusted: every string is bounded and checked, every figure
 * is a non-negative safe integer, and a line that fails is rejected with its
 * reason rather than half-read. Pure: no I/O, no clock (the caller passes
 * `nowMs`).
 */

/** The native record schema id. */
export const RECORD_SCHEMA = 'ah.cloud-fit.measurement.v1';

/** The workspace baseline format this module also reads. */
export const BASELINE_SCHEMA = 'reprobuild-pm.cloud-fit-baseline.v1';

/** The custom-metrics prefix of a cloud-fit figure. */
export const METRIC_PREFIX = 'cloud-fit.';

/** Every figure, as `<group>.<name>`, in display order. */
export const FIGURES = Object.freeze([
  'bundle.nixUnpacked',
  'bundle.nixCompressed',
  'bundle.sourcesUnpacked',
  'bundle.sourcesCompressed',
  'bundle.nativeStoreUnpacked',
  'bundle.nativeStoreCompressed',
  'bundle.restorePeak',
  'disk.clean',
  'disk.incremental',
  'disk.steady',
  'memory.buildPeak',
  'memory.testPeak',
]);

/** Who produced a record. */
export const PROVENANCES = Object.freeze(['manual', 'passive-runquota', 'passive-bundle', 'ci']);

/** The most bottlenecks a record keeps. */
export const MAX_BOTTLENECKS = 5;

/** The longest a spool file may be (bytes); a longer one is rejected whole. */
export const MAX_SPOOL_FILE_BYTES = 32 * 1024 * 1024;

const NAME_RE = /^[A-Za-z0-9._/-]{1,128}$/;
const BRANCH_RE = /^[A-Za-z0-9._/-]{1,255}$/;
const COMMIT_RE = /^[0-9a-f]{7,64}$/;
const DIGEST_RE = /^[A-Za-z0-9:+/=._-]{1,128}$/;
// eslint-disable-next-line no-control-regex
const CONTROL_RE = /[\u0000-\u001f\u007f-\u009f]/;
/** One day: how far in the future a measurement time may be (clock skew). */
const FUTURE_SLACK_MS = 86_400_000;

/**
 * @typedef {'manual' | 'passive-runquota' | 'passive-bundle' | 'ci'} Provenance
 * @typedef {{ dimension: 'disk' | 'memory', label: string, bytes: number }} Bottleneck
 * @typedef {{ buildOk?: boolean, testsRan?: boolean, testsPassed?: boolean }} RecordStatus
 * @typedef {{
 *   repo: string,
 *   scope: string,
 *   url?: string,
 *   branch?: string,
 *   commit: string,
 *   measuredAt: number,
 *   provenance: Provenance,
 *   envDigest?: string,
 *   host?: string,
 *   tool?: string,
 *   figures: Record<string, number>,
 *   status: RecordStatus,
 *   bottlenecks: Bottleneck[],
 * }} MeasurementRecord
 *   `scope` is `''` when the record names none; `measuredAt` is ms since the
 *   epoch; `figures` maps `<group>.<name>` (one of {@link FIGURES}) to bytes.
 * @typedef {{ line: number, reason: string }} Rejection
 *   `line` is 1-based; 0 for the whole file.
 * @typedef {{ records: MeasurementRecord[], rejected: Rejection[], ignored: number }} ParsedSpool
 *   `ignored` counts custom-metrics lines of other metrics.
 */

/** @param {string} s */
const ENCODER = new TextEncoder();
/** UTF-8 length; `TextEncoder` so the module also runs in a browser (the WebUI stories). */
const utf8Bytes = s => ENCODER.encode(s).length;

/** A thrown validation failure. */
class Invalid extends Error {}

/** @param {string} why @returns {never} */
function invalid(why) {
  throw new Invalid(why);
}

/**
 * @param {unknown} v
 * @param {string} field
 * @param {RegExp} re
 * @returns {string}
 */
function matching(v, field, re) {
  if (typeof v !== 'string' || !re.test(v)) invalid(`${field} is missing or not allowed`);
  return /** @type {string} */ (v);
}

/**
 * A free-text field: a string of at most 256 bytes without control characters.
 *
 * @param {unknown} v
 * @param {string} field
 */
function freeText(v, field) {
  if (typeof v !== 'string' || utf8Bytes(v) > 256 || CONTROL_RE.test(v)) {
    invalid(`${field} must be text of at most 256 bytes`);
  }
  return /** @type {string} */ (v);
}

/**
 * An `https:` URL without credentials, at most 2048 bytes, or a refusal.
 *
 * @param {unknown} v
 */
export function checkUrl(v) {
  if (typeof v !== 'string' || utf8Bytes(v) > 2048) invalid('url must be a string of at most 2048 bytes');
  let u;
  try {
    u = new URL(/** @type {string} */ (v));
  } catch {
    invalid('url does not parse');
  }
  if (u.protocol !== 'https:') invalid('url must be https:');
  if (u.username || u.password) invalid('url carries credentials');
  return /** @type {string} */ (v);
}

/**
 * A figure value: a non-negative safe integer of bytes.
 *
 * @param {unknown} v
 * @param {string} name
 */
function figureValue(v, name) {
  if (typeof v !== 'number' || !Number.isSafeInteger(v) || v < 0) {
    invalid(`figure ${name} must be a whole number of bytes`);
  }
  return /** @type {number} */ (v);
}

/**
 * A measurement time, at most a day in the future.
 *
 * @param {unknown} v
 * @param {number} nowMs
 */
function timeOf(v, nowMs) {
  const ms = typeof v === 'string' ? Date.parse(v) : NaN;
  if (!Number.isFinite(ms)) invalid('measuredAt is not an RFC 3339 time');
  if (ms > nowMs + FUTURE_SLACK_MS) invalid('measuredAt is in the future');
  return ms;
}

/**
 * The fields every format shares, validated: identity, commit, time, provenance.
 *
 * @param {Record<string, unknown>} o
 * @param {number} nowMs
 * @param {Provenance} defaultProvenance
 */
function identityOf(o, nowMs, defaultProvenance) {
  const repo = matching(o.repo, 'repo', NAME_RE);
  const scope = o.scope === undefined || o.scope === '' ? '' : matching(o.scope, 'scope', NAME_RE);
  const commit = matching(typeof o.commit === 'string' ? o.commit.toLowerCase() : o.commit, 'commit', COMMIT_RE);
  const provenance = o.provenance === undefined ? defaultProvenance : o.provenance;
  if (typeof provenance !== 'string' || !PROVENANCES.includes(provenance)) {
    invalid(`provenance must be one of ${PROVENANCES.join(', ')}`);
  }
  return {
    repo,
    scope,
    ...(o.url !== undefined ? { url: checkUrl(o.url) } : {}),
    ...(o.branch !== undefined ? { branch: matching(o.branch, 'branch', BRANCH_RE) } : {}),
    commit,
    measuredAt: timeOf(o.measuredAt, nowMs),
    provenance: /** @type {Provenance} */ (provenance),
    ...(o.envDigest !== undefined ? { envDigest: matching(o.envDigest, 'envDigest', DIGEST_RE) } : {}),
  };
}

/**
 * Validate one native record (format 1).
 *
 * @param {unknown} raw
 * @param {number} nowMs
 * @returns {MeasurementRecord}
 */
export function validateRecord(raw, nowMs) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) invalid('not an object');
  const o = /** @type {Record<string, unknown>} */ (raw);
  if (o.schema !== RECORD_SCHEMA) invalid(`schema must be ${RECORD_SCHEMA}`);
  const id = identityOf(o, nowMs, 'manual');
  /** @type {Record<string, number>} */
  const figures = {};
  const groups = o.figures;
  if (!groups || typeof groups !== 'object' || Array.isArray(groups)) invalid('figures must be an object');
  for (const [group, values] of Object.entries(/** @type {object} */ (groups))) {
    if (!values || typeof values !== 'object' || Array.isArray(values)) invalid(`figures.${group} must be an object`);
    for (const [name, v] of Object.entries(values)) {
      const key = `${group}.${name}`;
      // An unknown figure is skipped, so a newer producer's record still loads.
      if (FIGURES.includes(key)) figures[key] = figureValue(v, key);
    }
  }
  if (Object.keys(figures).length === 0) invalid('the record carries no figure');
  return {
    ...id,
    ...(o.host !== undefined ? { host: freeText(o.host, 'host') } : {}),
    ...(o.tool !== undefined ? { tool: freeText(o.tool, 'tool') } : {}),
    figures,
    status: statusOf(o.status),
    bottlenecks: bottlenecksOf(o.bottlenecks),
  };
}

/** @param {unknown} raw @returns {RecordStatus} */
function statusOf(raw) {
  if (raw === undefined) return {};
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) invalid('status must be an object');
  /** @type {RecordStatus} */
  const out = {};
  for (const key of /** @type {const} */ (['buildOk', 'testsRan', 'testsPassed'])) {
    const v = /** @type {Record<string, unknown>} */ (raw)[key];
    if (v === undefined) continue;
    if (typeof v !== 'boolean') invalid(`status.${key} must be true or false`);
    out[key] = /** @type {boolean} */ (v);
  }
  return out;
}

/** @param {unknown} raw @returns {Bottleneck[]} */
function bottlenecksOf(raw) {
  if (raw === undefined) return [];
  if (!Array.isArray(raw)) invalid('bottlenecks must be an array');
  return /** @type {unknown[]} */ (raw).slice(0, MAX_BOTTLENECKS).map((b, i) => {
    if (!b || typeof b !== 'object') invalid(`bottlenecks[${i}] is not an object`);
    const o = /** @type {Record<string, unknown>} */ (b);
    if (o.dimension !== 'disk' && o.dimension !== 'memory') invalid(`bottlenecks[${i}].dimension must be disk or memory`);
    const label = o.label;
    if (typeof label !== 'string' || label.length === 0 || utf8Bytes(label) > 64 || CONTROL_RE.test(label)) {
      invalid(`bottlenecks[${i}].label must be text of at most 64 bytes`);
    }
    return {
      dimension: /** @type {'disk' | 'memory'} */ (o.dimension),
      label: /** @type {string} */ (label),
      bytes: figureValue(o.bytes, `bottlenecks[${i}].bytes`),
    };
  });
}

/**
 * Custom-metrics lines (format 2) grouped into records: the lines that share
 * `repo`, `scope`, `commit`, `provenance` and `ts` form one record.
 *
 * @param {{ line: number, value: Record<string, unknown> }[]} lines
 * @param {number} nowMs
 * @returns {{ records: MeasurementRecord[], rejected: Rejection[], ignored: number }}
 */
export function recordsFromMetrics(lines, nowMs) {
  /** @type {Map<string, MeasurementRecord>} */
  const byKey = new Map();
  /** @type {Rejection[]} */
  const rejected = [];
  let ignored = 0;
  for (const { line, value } of lines) {
    const metric = value.metric;
    if (typeof metric !== 'string' || !metric.startsWith(METRIC_PREFIX)) {
      ignored += 1;
      continue;
    }
    try {
      const figure = metric.slice(METRIC_PREFIX.length);
      if (!FIGURES.includes(figure)) invalid(`metric ${metric} is not a cloud-fit figure`);
      if (value.unit !== undefined && value.unit !== 'bytes') invalid('unit must be bytes');
      const labels = value.labels;
      if (!labels || typeof labels !== 'object' || Array.isArray(labels)) invalid('labels must be an object');
      const l = /** @type {Record<string, unknown>} */ (labels);
      const id = identityOf({ ...l, measuredAt: value.ts }, nowMs, 'ci');
      const key = JSON.stringify([id.repo, id.scope, id.commit, id.provenance, id.measuredAt]);
      const record = byKey.get(key) ?? { ...id, figures: {}, status: {}, bottlenecks: [] };
      record.figures[figure] = figureValue(value.value, figure);
      byKey.set(key, record);
    } catch (err) {
      if (!(err instanceof Invalid)) throw err;
      rejected.push({ line, reason: err.message });
    }
  }
  return { records: [...byKey.values()], rejected, ignored };
}

/**
 * The last path component of a workspace path (`/home/u/ws` -> `ws`), as a
 * record scope, or `''`.
 *
 * @param {unknown} path
 */
function scopeOfWorkspace(path) {
  if (typeof path !== 'string') return '';
  const last = path.split(/[\\/]/).filter(Boolean).pop() ?? '';
  return NAME_RE.test(last) ? last : '';
}

/** @param {unknown} v @returns {number | undefined} */
const bytes = v => (typeof v === 'number' && Number.isSafeInteger(v) && v >= 0 ? v : undefined);

/**
 * A workspace baseline document (format 3) as `manual` records, one per
 * repository (the field mapping is spec § Record format, item 3). A
 * repository entry that does not validate is rejected with its index.
 *
 * @param {unknown} doc
 * @param {number} nowMs
 * @param {{ urls?: Readonly<Record<string, string>> }} [opts] `urls` maps
 *   `<scope>/<repo>` (or `<repo>`) to an `https:` URL (the CLI's
 *   `--resolve-urls`)
 * @returns {{ records: MeasurementRecord[], rejected: Rejection[] }}
 */
export function recordsFromBaseline(doc, nowMs, opts = {}) {
  const d = /** @type {Record<string, any>} */ (doc ?? {});
  if (d.schema !== BASELINE_SCHEMA || !Array.isArray(d.repos)) {
    return { records: [], rejected: [{ line: 0, reason: `not a ${BASELINE_SCHEMA} document` }] };
  }
  /** @type {MeasurementRecord[]} */
  const records = [];
  /** @type {Rejection[]} */
  const rejected = [];
  for (const [i, r] of d.repos.entries()) {
    try {
      if (!r || typeof r !== 'object') invalid('not an object');
      const probe = r.probe && typeof r.probe === 'object' ? r.probe : null;
      const phases = probe?.phases ?? {};
      const fullCommit = probe?.revs && typeof probe.revs[r.repo] === 'string' ? probe.revs[r.repo] : null;
      const scope = scopeOfWorkspace(r.workspace);
      const url = opts.urls?.[`${scope}/${r.repo}`] ?? opts.urls?.[r.repo];
      const id = identityOf(
        {
          repo: r.repo,
          scope,
          commit: fullCommit ?? r.head,
          measuredAt: typeof probe?.started === 'string' ? probe.started : d.generated,
          provenance: 'manual',
          ...(url !== undefined ? { url } : {}),
        },
        nowMs,
        'manual',
      );
      /** @type {Record<string, number | undefined>} */
      const raw = {
        'bundle.nixUnpacked': bytes(r.nix_half_unpacked) ?? bytes(r.nix_half_unpacked_root_only),
        'bundle.nixCompressed': bytes(r.nix_half_zstd19_derived),
        'bundle.sourcesUnpacked': bytes(r.sources_half_unpacked),
        'bundle.sourcesCompressed': bytes(r.sources_half_zstd19),
        'bundle.restorePeak': bytes(r.restore_peak_storage),
        'disk.clean': bytes(r.work_disk_growth),
        'disk.incremental': bytes(r.headroom) ?? bytes(r.incr_cycle_growth_max),
        'disk.steady': bytes(r.steady_storage),
        'memory.buildPeak': bytes(phases.build?.peak_anon),
        'memory.testPeak': bytes(phases.test?.peak_anon) ?? (probe ? bytes(r.peak_anon) : undefined),
      };
      /** @type {Record<string, number>} */
      const figures = {};
      for (const [k, v] of Object.entries(raw)) if (v !== undefined) figures[k] = v;
      if (Object.keys(figures).length === 0) invalid('the repository carries no figure');
      /** @type {RecordStatus} */
      const status = {};
      if (probe) {
        if (phases.build && typeof phases.build.rc === 'number') status.buildOk = phases.build.rc === 0;
        if (typeof r.tests_ran === 'boolean') status.testsRan = r.tests_ran;
        if (typeof r.build_test_ok === 'boolean') status.testsPassed = r.build_test_ok && r.functional_failures !== true;
      }
      const categories = r.breakdown?.by_category_bytes;
      const bottlenecks =
        categories && typeof categories === 'object'
          ? Object.entries(categories)
              .filter(([label, v]) => bytes(v) !== undefined && typeof label === 'string' && label.length <= 64)
              .sort((a, b) => /** @type {number} */ (b[1]) - /** @type {number} */ (a[1]))
              .slice(0, 3)
              .map(([label, v]) => ({ dimension: /** @type {const} */ ('disk'), label, bytes: /** @type {number} */ (v) }))
          : [];
      records.push({
        ...id,
        ...(typeof probe?.host === 'string' && !CONTROL_RE.test(probe.host) ? { host: probe.host.slice(0, 256) } : {}),
        tool: BASELINE_SCHEMA,
        figures,
        status,
        bottlenecks,
      });
    } catch (err) {
      if (!(err instanceof Invalid)) throw err;
      rejected.push({ line: 0, reason: `repos[${i}]: ${err.message}` });
    }
  }
  return { records, rejected };
}

/**
 * Parse one spool file's text in whichever format it holds.
 *
 * @param {string} text
 * @param {number} nowMs
 * @returns {ParsedSpool}
 */
export function parseSpool(text, nowMs) {
  if (utf8Bytes(text) > MAX_SPOOL_FILE_BYTES) {
    return { records: [], rejected: [{ line: 0, reason: `the file is larger than ${MAX_SPOOL_FILE_BYTES} bytes` }], ignored: 0 };
  }
  // Format 3: a whole document.
  const trimmed = text.trim();
  if (trimmed.startsWith('{') && !trimmed.includes('\n{')) {
    try {
      const doc = JSON.parse(trimmed);
      if (doc && doc.schema === BASELINE_SCHEMA) return { ...recordsFromBaseline(doc, nowMs), ignored: 0 };
    } catch {
      // Not one document: read it line by line below.
    }
  }
  /** @type {MeasurementRecord[]} */
  const records = [];
  /** @type {Rejection[]} */
  const rejected = [];
  /** @type {{ line: number, value: Record<string, unknown> }[]} */
  const metrics = [];
  for (const [i, raw] of text.split('\n').entries()) {
    const line = i + 1;
    if (raw.trim() === '') continue;
    let value;
    try {
      value = JSON.parse(raw);
    } catch {
      rejected.push({ line, reason: 'not JSON' });
      continue;
    }
    if (value && typeof value === 'object' && !Array.isArray(value) && typeof value.metric === 'string') {
      metrics.push({ line, value });
      continue;
    }
    try {
      records.push(validateRecord(value, nowMs));
    } catch (err) {
      if (!(err instanceof Invalid)) throw err;
      rejected.push({ line, reason: err.message });
    }
  }
  const fromMetrics = recordsFromMetrics(metrics, nowMs);
  return {
    records: [...records, ...fromMetrics.records],
    rejected: [...rejected, ...fromMetrics.rejected].sort((a, b) => a.line - b.line),
    ignored: fromMetrics.ignored,
  };
}

/**
 * A record as one line of format 1 (what the CLI writes).
 *
 * @param {MeasurementRecord} r
 * @returns {string}
 */
export function recordLine(r) {
  /** @type {Record<string, Record<string, number>>} */
  const figures = {};
  for (const [key, v] of Object.entries(r.figures)) {
    const [group, name] = key.split('.');
    (figures[/** @type {string} */ (group)] ??= {})[/** @type {string} */ (name)] = v;
  }
  return JSON.stringify({
    schema: RECORD_SCHEMA,
    repo: r.repo,
    ...(r.scope ? { scope: r.scope } : {}),
    ...(r.url ? { url: r.url } : {}),
    ...(r.branch ? { branch: r.branch } : {}),
    commit: r.commit,
    measuredAt: new Date(r.measuredAt).toISOString(),
    provenance: r.provenance,
    ...(r.envDigest ? { envDigest: r.envDigest } : {}),
    ...(r.host ? { host: r.host } : {}),
    ...(r.tool ? { tool: r.tool } : {}),
    figures,
    ...(Object.keys(r.status).length ? { status: r.status } : {}),
    ...(r.bottlenecks.length ? { bottlenecks: r.bottlenecks } : {}),
  });
}

/**
 * The key a repository's row is identified by: `<scope>:<repo>`, or `<repo>`
 * without a scope (`:` occurs in neither name, so keys never collide).
 *
 * @param {{ repo: string, scope: string }} r
 */
export function repoKey(r) {
  return r.scope ? `${r.scope}:${r.repo}` : r.repo;
}
