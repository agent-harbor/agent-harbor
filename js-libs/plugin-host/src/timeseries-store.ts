// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The host-owned time-series store behind the `timeseries` capability
 * (PF-AREQ6; specs/Plugin-Framework.md § Time series).
 *
 * One append-only JSON Lines file per `(tenant, plugin, series)` under the
 * host's state root (`plugin-storage.ts` has the layout). The key is the path:
 * no call takes a tenant or plugin from the plugin, so a plugin can only ever
 * reach its own series for the tenant its worker runs for.
 *
 * - Appends to one file are serialised in this process, and resolve only after
 *   the lines are written (`appendFile`), so a plugin that awaited an append
 *   finds the points in its next query and after a host restart.
 * - Retention is the host's: at most `maxPoints` points per series and none
 *   older than `maxAgeMs`. A series is compacted when it has grown a quarter
 *   past `maxPoints`: the kept points are written beside the file and renamed
 *   over it (an atomic replace on POSIX file systems,
 *   https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html).
 * - A line that does not parse (the torn tail of a write a crash cut short) is
 *   skipped on read and dropped by the next compaction.
 *
 * Pure validation (`validateAppend`, `validateQuery`) is exported for the
 * broker and the tests.
 */

import { appendFile, mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathSegment, timeseriesDirPath } from './plugin-storage.js';

/** One stored point. */
export interface TimeseriesPoint {
  /** Milliseconds since the epoch. */
  ts: number;
  value: number;
  unit?: string;
  labels: Record<string, string>;
}

/** What a query asks for (specs/Plugin-Framework.md § Time series). */
export interface TimeseriesQuery {
  from?: number;
  to?: number;
  labels?: Record<string, string>;
  latestBy?: string[];
  perGroup?: number;
  limit?: number;
}

/** A query's answer: the points oldest first, and whether `limit` dropped some. */
export interface TimeseriesQueryResult {
  points: TimeseriesPoint[];
  truncated: boolean;
}

/** Why a call was refused. */
export type TimeseriesErrorCode = 'invalid' | 'failed';

/** A validation outcome. */
export type Checked<T> = { ok: true; value: T } | { ok: false; error: string };

/** The most points one append may carry. */
export const MAX_POINTS_PER_APPEND = 1000;
/** The most labels one point may carry. */
export const MAX_LABELS = 32;
/** The longest label value, in UTF-8 bytes. */
export const MAX_LABEL_VALUE_BYTES = 256;
/** The longest unit, in UTF-8 bytes. */
export const MAX_UNIT_BYTES = 32;
/** The most groups' points `perGroup` may keep per group. */
export const MAX_PER_GROUP = 100;
/** The most points one query answers. */
export const MAX_QUERY_POINTS = 10_000;
/** Default retention: points per series. */
export const DEFAULT_MAX_POINTS = 50_000;
/** Default retention: age in days. */
export const DEFAULT_MAX_AGE_DAYS = 400;

const SERIES_RE = /^[A-Za-z0-9_.:-]{1,128}$/;
const LABEL_KEY_RE = /^[A-Za-z0-9_.-]{1,64}$/;
/** The largest time a JavaScript Date represents (ECMA-262 § 21.4.1.22). */
const MAX_TIME_MS = 8.64e15;

const utf8Bytes = (s: string): number => Buffer.byteLength(s, 'utf8');

/** Whether `name` is a valid series name. */
export function validSeriesName(name: unknown): name is string {
  return typeof name === 'string' && SERIES_RE.test(name);
}

/** A point's time as milliseconds: a number of ms, or an RFC 3339 string. */
function timeOf(raw: unknown): number | null {
  const ms = typeof raw === 'number' ? raw : typeof raw === 'string' ? Date.parse(raw) : NaN;
  return Number.isFinite(ms) && ms >= 0 && ms <= MAX_TIME_MS ? ms : null;
}

/** A label map, checked (keys, count, value sizes). */
function labelsOf(raw: unknown, where: string): Checked<Record<string, string>> {
  if (raw === undefined) return { ok: true, value: {} };
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, error: `${where}: labels must be an object of strings` };
  }
  const entries = Object.entries(raw as Record<string, unknown>);
  if (entries.length > MAX_LABELS) {
    return { ok: false, error: `${where}: at most ${MAX_LABELS} labels` };
  }
  const out: Record<string, string> = {};
  for (const [k, v] of entries) {
    if (!LABEL_KEY_RE.test(k))
      return { ok: false, error: `${where}: label key "${k}" is not allowed` };
    if (typeof v !== 'string')
      return { ok: false, error: `${where}: label "${k}" is not a string` };
    if (utf8Bytes(v) > MAX_LABEL_VALUE_BYTES) {
      return {
        ok: false,
        error: `${where}: label "${k}" is longer than ${MAX_LABEL_VALUE_BYTES} bytes`,
      };
    }
    out[k] = v;
  }
  return { ok: true, value: out };
}

/**
 * Check an append's arguments. Nothing of a malformed append is stored: the
 * first bad point refuses the whole call.
 */
export function validateAppend(series: unknown, points: unknown): Checked<TimeseriesPoint[]> {
  if (!validSeriesName(series)) {
    return { ok: false, error: 'series must match [A-Za-z0-9_.:-]{1,128}' };
  }
  if (!Array.isArray(points)) return { ok: false, error: 'points must be an array' };
  if (points.length > MAX_POINTS_PER_APPEND) {
    return { ok: false, error: `at most ${MAX_POINTS_PER_APPEND} points per append` };
  }
  const out: TimeseriesPoint[] = [];
  for (const [i, raw] of points.entries()) {
    const where = `point ${i}`;
    if (!raw || typeof raw !== 'object') return { ok: false, error: `${where}: not an object` };
    const p = raw as Record<string, unknown>;
    const ts = timeOf(p['ts']);
    if (ts === null) return { ok: false, error: `${where}: ts is not a time` };
    const value = p['value'];
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      return { ok: false, error: `${where}: value is not a finite number` };
    }
    const unit = p['unit'];
    if (unit !== undefined && (typeof unit !== 'string' || utf8Bytes(unit) > MAX_UNIT_BYTES)) {
      return {
        ok: false,
        error: `${where}: unit must be a string of at most ${MAX_UNIT_BYTES} bytes`,
      };
    }
    const labels = labelsOf(p['labels'], where);
    if (!labels.ok) return labels;
    out.push({ ts, value, ...(unit !== undefined ? { unit } : {}), labels: labels.value });
  }
  return { ok: true, value: out };
}

/** Check a query's options. */
export function validateQuery(series: unknown, raw: unknown): Checked<TimeseriesQuery> {
  if (!validSeriesName(series)) {
    return { ok: false, error: 'series must match [A-Za-z0-9_.:-]{1,128}' };
  }
  if (raw === undefined || raw === null) return { ok: true, value: {} };
  if (typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, error: 'query options must be an object' };
  }
  const q = raw as Record<string, unknown>;
  const out: TimeseriesQuery = {};
  for (const key of ['from', 'to'] as const) {
    if (q[key] !== undefined) {
      const t = timeOf(q[key]);
      if (t === null) return { ok: false, error: `${key} is not a time` };
      out[key] = t;
    }
  }
  if (q['labels'] !== undefined) {
    const labels = labelsOf(q['labels'], 'query');
    if (!labels.ok) return labels;
    out.labels = labels.value;
  }
  if (q['latestBy'] !== undefined) {
    const by = q['latestBy'];
    if (
      !Array.isArray(by) ||
      by.length === 0 ||
      by.length > MAX_LABELS ||
      !by.every(k => typeof k === 'string' && LABEL_KEY_RE.test(k))
    ) {
      return { ok: false, error: 'latestBy must be a non-empty array of label keys' };
    }
    out.latestBy = by as string[];
  }
  const count = (key: 'perGroup' | 'limit', max: number): Checked<number | undefined> => {
    const v = q[key];
    if (v === undefined) return { ok: true, value: undefined };
    if (typeof v !== 'number' || !Number.isInteger(v) || v < 1 || v > max) {
      return { ok: false, error: `${key} must be a whole number from 1 to ${max}` };
    }
    return { ok: true, value: v };
  };
  const perGroup = count('perGroup', MAX_PER_GROUP);
  if (!perGroup.ok) return perGroup;
  if (perGroup.value !== undefined) out.perGroup = perGroup.value;
  const limit = count('limit', MAX_QUERY_POINTS);
  if (!limit.ok) return limit;
  if (limit.value !== undefined) out.limit = limit.value;
  return { ok: true, value: out };
}

/** A point's identity, for collapsing duplicates (labels in key order). */
function identity(p: TimeseriesPoint): string {
  const labels = Object.keys(p.labels)
    .sort()
    .map(k => [k, p.labels[k]]);
  return JSON.stringify([p.ts, p.value, p.unit ?? null, labels]);
}

/** Parse a stored line, or null for a line that is not a point. */
function parseLine(line: string): TimeseriesPoint | null {
  if (line === '') return null;
  try {
    const p = JSON.parse(line) as Record<string, unknown>;
    const checked = validateAppend('x', [p]);
    return checked.ok ? (checked.value[0] ?? null) : null;
  } catch {
    return null;
  }
}

/** Store options; every field has the specified default. */
export interface TimeseriesStoreOptions {
  maxPoints?: number;
  maxAgeMs?: number;
  now?: () => number;
}

/**
 * Retention from the host's environment: `AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS`
 * and `AH_PLUGIN_HOST_TIMESERIES_MAX_AGE_DAYS` may lower the defaults, never
 * raise them; a value that is not a positive whole number is ignored.
 */
export function retentionFromEnv(
  env: Record<string, string | undefined> = process.env,
): Pick<TimeseriesStoreOptions, 'maxPoints' | 'maxAgeMs'> {
  const positive = (raw: string | undefined, max: number): number => {
    const n = Number(raw);
    return raw !== undefined && Number.isInteger(n) && n > 0 ? Math.min(n, max) : max;
  };
  return {
    maxPoints: positive(env['AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS'], DEFAULT_MAX_POINTS),
    maxAgeMs:
      positive(env['AH_PLUGIN_HOST_TIMESERIES_MAX_AGE_DAYS'], DEFAULT_MAX_AGE_DAYS) * 86_400_000,
  };
}

/** The file-backed store. One instance per host process. */
export class TimeseriesStore {
  private readonly maxPoints: number;
  private readonly maxAgeMs: number;
  private readonly now: () => number;
  /** The tail of the operation chain per file: one operation at a time. */
  private readonly chains = new Map<string, Promise<unknown>>();
  /** Lines per file as last counted (after a read or a compaction). */
  private readonly lineCounts = new Map<string, number>();

  constructor(
    private readonly root: string,
    opts: TimeseriesStoreOptions = {},
  ) {
    this.maxPoints = opts.maxPoints ?? DEFAULT_MAX_POINTS;
    this.maxAgeMs = opts.maxAgeMs ?? DEFAULT_MAX_AGE_DAYS * 86_400_000;
    this.now = opts.now ?? (() => Date.now());
  }

  /** The file of one series. */
  fileOf(tenant: string, plugin: string, series: string): string {
    return join(timeseriesDirPath(this.root, tenant, plugin), `${pathSegment(series)}.jsonl`);
  }

  /** Run `op` after every earlier operation on the same file. */
  private serial<T>(file: string, op: () => Promise<T>): Promise<T> {
    const previous = this.chains.get(file) ?? Promise.resolve();
    const run = previous.then(op, op);
    const tail = run.catch(() => {});
    this.chains.set(file, tail);
    void tail.then(() => {
      if (this.chains.get(file) === tail) this.chains.delete(file);
    });
    return run;
  }

  /** Every stored point of a file, in file order (missing file: none). */
  private async readAll(file: string): Promise<TimeseriesPoint[]> {
    let text: string;
    try {
      text = await readFile(file, 'utf8');
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === 'ENOENT') return [];
      throw err;
    }
    const lines = text.split('\n');
    this.lineCounts.set(file, lines.filter(l => l !== '').length);
    return lines.map(parseLine).filter((p): p is TimeseriesPoint => p !== null);
  }

  /**
   * Append validated points (see {@link validateAppend}) to a series. Resolves
   * with the count once they are written.
   */
  append(
    tenant: string,
    plugin: string,
    series: string,
    points: TimeseriesPoint[],
  ): Promise<number> {
    const file = this.fileOf(tenant, plugin, series);
    return this.serial(file, async () => {
      if (points.length === 0) return 0;
      await mkdir(join(file, '..'), { recursive: true, mode: 0o700 });
      if (!this.lineCounts.has(file)) await this.readAll(file);
      const text = points.map(p => `${JSON.stringify(p)}\n`).join('');
      await appendFile(file, text, { mode: 0o600 });
      const count = (this.lineCounts.get(file) ?? 0) + points.length;
      this.lineCounts.set(file, count);
      if (count > this.maxPoints * 1.25) await this.compact(file);
      return points.length;
    });
  }

  /** Keep the newest `maxPoints` points younger than `maxAgeMs`; replace the file. */
  private async compact(file: string): Promise<void> {
    const cutoff = this.now() - this.maxAgeMs;
    const all = (await this.readAll(file)).filter(p => p.ts >= cutoff);
    // Newest by time; points of equal time keep their file order.
    const kept = all
      .map((p, i) => ({ p, i }))
      .sort((a, b) => a.p.ts - b.p.ts || a.i - b.i)
      .slice(-this.maxPoints)
      .map(x => x.p);
    const tmp = `${file}.compact-${process.pid}`;
    await writeFile(tmp, kept.map(p => `${JSON.stringify(p)}\n`).join(''), { mode: 0o600 });
    await rename(tmp, file);
    this.lineCounts.set(file, kept.length);
  }

  /** Answer a validated query (see {@link validateQuery}). */
  query(
    tenant: string,
    plugin: string,
    series: string,
    q: TimeseriesQuery,
  ): Promise<TimeseriesQueryResult> {
    const file = this.fileOf(tenant, plugin, series);
    return this.serial(file, async () => {
      const cutoff = this.now() - this.maxAgeMs;
      const from = Math.max(q.from ?? 0, cutoff);
      const to = q.to ?? Infinity;
      const wanted = Object.entries(q.labels ?? {});
      const seen = new Set<string>();
      const matching: TimeseriesPoint[] = [];
      for (const p of await this.readAll(file)) {
        if (p.ts < from || p.ts > to) continue;
        if (!wanted.every(([k, v]) => p.labels[k] === v)) continue;
        const id = identity(p);
        if (seen.has(id)) continue;
        seen.add(id);
        matching.push(p);
      }
      // Oldest first; equal times keep their file (append) order.
      let points = matching
        .map((p, i) => ({ p, i }))
        .sort((a, b) => a.p.ts - b.p.ts || a.i - b.i)
        .map(x => x.p);
      if (q.latestBy) {
        const by = q.latestBy;
        const per = q.perGroup ?? 1;
        const groups = new Map<string, TimeseriesPoint[]>();
        for (const p of points) {
          const key = JSON.stringify(by.map(k => p.labels[k] ?? ''));
          const g = groups.get(key);
          if (g) g.push(p);
          else groups.set(key, [p]);
        }
        const keep = new Set<TimeseriesPoint>();
        for (const g of groups.values()) for (const p of g.slice(-per)) keep.add(p);
        points = points.filter(p => keep.has(p));
      }
      const limit = q.limit ?? MAX_QUERY_POINTS;
      const truncated = points.length > limit;
      return { points: truncated ? points.slice(-limit) : points, truncated };
    });
  }
}
