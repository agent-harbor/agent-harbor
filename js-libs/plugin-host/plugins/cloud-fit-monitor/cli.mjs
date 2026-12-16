#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `ah-cloud-fit`: the cloud-fit monitor extension's CLI
 * (specs/Workspace-Cloud-Fit-Monitor.md § CLI; CFM-AREQ3's manual bootstrap
 * and its passive producers). It only ever writes measurement records into the
 * plugin's spool, which the plugin's worker ingests within a second; it never
 * reads or writes the plugin's series.
 *
 *   ah-cloud-fit path
 *   ah-cloud-fit record --checkout <dir> | --repo <name> --commit <sha> [--url --branch --scope]
 *                       --figure <group.name>=<bytes>... [--provenance manual] [--measured-at <time>]
 *   ah-cloud-fit measure --checkout <dir> --build <cmd> [--test <cmd>] [--memory-max <bytes>]
 *                        [--cache-dir <dir>]...
 *   ah-cloud-fit import-baseline <baseline.json> [--resolve-urls]
 *   ah-cloud-fit ingest-metrics <file.jsonl | dir> [--provenance ci]
 *   ah-cloud-fit harvest-runquota --checkout <dir> --key <stats key> [--phase build|test] [--from <ndjson> | -]
 *   ah-cloud-fit closure --checkout <dir> [--dep <sibling>]... [--installable <ref>] [--scope <s>]
 *                        [--from <path-info.json> | -]
 *
 * Global flags: `--state-dir <dir>` (else the plugin host's state root, see
 * `spool.mjs`), `--tenant <id>` (default `t1`, the single-tenant default),
 * `--spool <dir>` (the spool directory itself, overriding both).
 *
 * Usable as a library: `main(argv, io)` returns the exit code (0 written,
 * 1 nothing usable to write, 2 usage or environment error) and never exits the
 * process itself.
 */

import { spawnSync } from 'node:child_process';
import { lstatSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { hostname, tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import {
  BASELINE_SCHEMA,
  FIGURES,
  PROVENANCES,
  parseSpool,
  recordLine,
  recordsFromBaseline,
  validateRecord,
} from './records.mjs';
import { resolveStateRoot, spoolDirFor, writeSpoolFile } from './spool.mjs';
import { CLOSURES_SCHEMA, parseClosures, pathInfoEntries } from './overlap.mjs';

/** @typedef {import('./records.mjs').MeasurementRecord} MeasurementRecord */

/**
 * @typedef {{
 *   env?: Record<string, string | undefined>,
 *   out?: (line: string) => void,
 *   err?: (line: string) => void,
 *   now?: () => number,
 *   stdin?: () => string,
 *   run?: typeof spawnSync,
 * }} CliIo
 */

const USAGE = `usage: ah-cloud-fit <command> [options]

commands:
  path                       print the spool directory
  record                     write one measurement record
  measure                    build and test a checkout in a memory-capped scope and record what it used
  import-baseline <file>     write the records of a workspace cloud-fit baseline
  ingest-metrics <file|dir>  write the cloud-fit custom-metrics lines of .ah/metrics files
  harvest-runquota           write the memory peak RunQuota recorded for a stats key
  closure                    write a checkout's dev shell closure and sources size (develop-set overlap)

global options: --state-dir <dir>  --tenant <id> (default t1)  --spool <dir>`;

/** A usage or environment failure: exit code 2 with its message. */
class UsageError extends Error {}

/**
 * Parse `--flag value` pairs (repeatable flags collect) and positionals.
 *
 * @param {string[]} args
 * @param {ReadonlySet<string>} booleans flags that take no value
 */
export function parseArgs(args, booleans = new Set()) {
  /** @type {Map<string, string[]>} */
  const flags = new Map();
  /** @type {string[]} */
  const positional = [];
  for (let i = 0; i < args.length; i++) {
    const a = /** @type {string} */ (args[i]);
    if (a.startsWith('--')) {
      const eq = a.indexOf('=');
      const name = eq > 0 ? a.slice(2, eq) : a.slice(2);
      let value;
      if (booleans.has(name)) value = 'true';
      else if (eq > 0) value = a.slice(eq + 1);
      else {
        value = args[i + 1];
        i += 1;
        if (value === undefined) throw new UsageError(`--${name} needs a value`);
      }
      flags.set(name, [...(flags.get(name) ?? []), value]);
    } else positional.push(a);
  }
  const one = (/** @type {string} */ name) => flags.get(name)?.at(-1);
  const all = (/** @type {string} */ name) => flags.get(name) ?? [];
  return { flags, positional, one, all };
}

const SIZE_UNITS = Object.freeze({ '': 1, b: 1, k: 1024, kib: 1024, m: 2 ** 20, mib: 2 ** 20, g: 2 ** 30, gib: 2 ** 30, t: 2 ** 40, tib: 2 ** 40 });

/**
 * A byte count: a whole number, optionally with a binary unit (`512`, `4GiB`,
 * `1.5 GiB`, `300m`).
 *
 * @param {string} raw
 */
export function parseBytes(raw) {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([a-z]*)\s*$/i.exec(raw);
  const unit = m ? /** @type {keyof typeof SIZE_UNITS} */ ((m[2] ?? '').toLowerCase()) : null;
  if (!m || unit === null || !Object.hasOwn(SIZE_UNITS, unit)) throw new UsageError(`not a byte count: ${raw}`);
  const n = Math.round(Number(m[1]) * SIZE_UNITS[unit]);
  if (!Number.isSafeInteger(n)) throw new UsageError(`byte count too large: ${raw}`);
  return n;
}

/**
 * An origin URL as the `https:` URL a record may carry, or undefined: an
 * `https:` URL loses its credentials; an SSH remote (`git@host:owner/name`,
 * `ssh://git@host/owner/name`) is rewritten to `https://host/owner/name`;
 * anything else (a local path, `http:`) gives none.
 *
 * @param {string} raw
 */
export function httpsOrigin(raw) {
  const text = raw.trim();
  const scp = /^[A-Za-z0-9._-]+@([A-Za-z0-9.-]+):(?!\/)([^\s]+?)(?:\.git)?\/?$/.exec(text);
  if (scp) return `https://${scp[1]}/${scp[2]}`;
  let u;
  try {
    u = new URL(text);
  } catch {
    return undefined;
  }
  if (u.protocol === 'ssh:') return `https://${u.hostname}${u.pathname.replace(/\.git$/, '').replace(/\/$/, '')}`;
  if (u.protocol !== 'https:') return undefined;
  u.username = '';
  u.password = '';
  return u.toString().replace(/\.git$/, '').replace(/\/$/, '');
}

/**
 * What Git says about a checkout: its top directory's name, `https:` origin,
 * HEAD commit and branch.
 *
 * @param {string} dir
 * @param {typeof spawnSync} run
 */
export function checkoutInfo(dir, run = spawnSync) {
  const git = (/** @type {string[]} */ args) => {
    const r = run('git', ['-C', dir, ...args], { encoding: 'utf8' });
    return r.status === 0 ? String(r.stdout).trim() : null;
  };
  const top = git(['rev-parse', '--show-toplevel']);
  const commit = git(['rev-parse', 'HEAD']);
  if (!top || !commit) throw new UsageError(`${dir} is not a Git checkout with a commit`);
  const branch = git(['rev-parse', '--abbrev-ref', 'HEAD']);
  const origin = git(['config', '--get', 'remote.origin.url']);
  const url = origin ? httpsOrigin(origin) : undefined;
  return {
    repo: basename(top),
    commit,
    ...(url ? { url } : {}),
    ...(branch && branch !== 'HEAD' ? { branch } : {}),
    top,
  };
}

/**
 * The spool directory the global flags name.
 *
 * @param {ReturnType<typeof parseArgs>} a
 * @param {Record<string, string | undefined>} env
 */
function spoolOf(a, env) {
  const direct = a.one('spool');
  if (direct) return resolve(direct);
  const root = a.one('state-dir') ? resolve(/** @type {string} */ (a.one('state-dir'))) : resolveStateRoot(env);
  if (!root) throw new UsageError('no state directory: pass --state-dir or set AH_PLUGIN_HOST_STATE_DIR');
  return spoolDirFor(root, a.one('tenant') ?? 't1');
}

/**
 * Validate records (as the worker will) and write them as one spool file.
 *
 * @param {MeasurementRecord[]} records
 * @param {string} spool
 * @param {number} nowMs
 * @param {string} hint
 * @param {(line: string) => void} out
 */
async function writeRecords(records, spool, nowMs, hint, out) {
  const lines = records.map(r => {
    const line = recordLine(r);
    // The worker's own validation, so nothing written is rejected later.
    validateRecord(JSON.parse(line), nowMs);
    return line;
  });
  const file = await writeSpoolFile(spool, `${lines.join('\n')}\n`, hint);
  out(`wrote ${records.length} record${records.length === 1 ? '' : 's'} to ${file}`);
}

/**
 * The identity of a record from `--checkout` or the explicit flags.
 *
 * @param {ReturnType<typeof parseArgs>} a
 * @param {typeof spawnSync} run
 */
function identityFrom(a, run) {
  const fromCheckout = a.one('checkout') ? checkoutInfo(resolve(/** @type {string} */ (a.one('checkout'))), run) : null;
  const repo = a.one('repo') ?? fromCheckout?.repo;
  const commit = a.one('commit') ?? fromCheckout?.commit;
  if (!repo || !commit) throw new UsageError('name the repository: --checkout <dir>, or --repo <name> --commit <sha>');
  const url = a.one('url') ?? fromCheckout?.url;
  const branch = a.one('branch') ?? fromCheckout?.branch;
  return {
    repo,
    commit,
    scope: a.one('scope') ?? '',
    ...(url ? { url } : {}),
    ...(branch ? { branch } : {}),
  };
}

/**
 * A record from parts, validated (the worker's validation, so a refusal
 * happens here, before anything is written).
 *
 * @param {Record<string, unknown>} parts
 * @param {number} nowMs
 * @returns {MeasurementRecord}
 */
function recordFrom(parts, nowMs) {
  try {
    return validateRecord({ schema: 'ah.cloud-fit.measurement.v1', ...parts }, nowMs);
  } catch (err) {
    throw new UsageError(err instanceof Error ? err.message : String(err));
  }
}

/** @param {Record<string, number>} flat @returns {Record<string, Record<string, number>>} */
function nest(flat) {
  /** @type {Record<string, Record<string, number>>} */
  const out = {};
  for (const [k, v] of Object.entries(flat)) {
    const [g, n] = k.split('.');
    (out[/** @type {string} */ (g)] ??= {})[/** @type {string} */ (n)] = v;
  }
  return out;
}

// ---- commands ------------------------------------------------------------------

/** @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io */
async function cmdRecord(a, io) {
  const nowMs = io.now();
  /** @type {Record<string, number>} */
  const figures = {};
  for (const f of a.all('figure')) {
    const eq = f.indexOf('=');
    const key = eq > 0 ? f.slice(0, eq) : '';
    if (!FIGURES.includes(key)) throw new UsageError(`--figure ${f}: the figure must be one of ${FIGURES.join(', ')}`);
    figures[key] = parseBytes(f.slice(eq + 1));
  }
  const provenance = a.one('provenance') ?? 'manual';
  const at = a.one('measured-at') ?? new Date(nowMs).toISOString();
  const record = recordFrom(
    {
      ...identityFrom(a, io.run),
      measuredAt: at,
      provenance,
      ...(a.one('env-digest') ? { envDigest: a.one('env-digest') } : {}),
      ...(a.one('host') ? { host: a.one('host') } : {}),
      tool: 'ah-cloud-fit record',
      figures: nest(figures),
    },
    nowMs,
  );
  await writeRecords([record], spoolOf(a, io.env), nowMs, 'record', io.out);
  return 0;
}

/**
 * The apparent size of everything under `dir` (symbolic links not followed),
 * or 0 when it does not exist.
 *
 * @param {string} dir
 */
export function treeBytes(dir) {
  let total = 0;
  /** @type {string[]} */
  const stack = [dir];
  while (stack.length) {
    const p = /** @type {string} */ (stack.pop());
    let st;
    try {
      st = lstatSync(p);
    } catch {
      continue;
    }
    if (st.isDirectory()) {
      let names = [];
      try {
        names = readdirSync(p);
      } catch {
        continue;
      }
      for (const n of names) stack.push(join(p, n));
    } else if (st.isFile()) total += st.size;
  }
  return total;
}

/**
 * Run one phase command in a transient user systemd scope capped at
 * `memoryMax` with swap off, sampling the scope's anonymous memory
 * (cgroup v2 `memory.stat` `anon`) every half second, as the workspace
 * baseline measures it. https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files
 *
 * @param {string} cmd
 * @param {string} cwd
 * @param {number} memoryMax
 * @param {typeof spawnSync} run
 * @returns {{ rc: number | null, signal: string | null, peakAnon: number | null }}
 */
export function runPhase(cmd, cwd, memoryMax, run = spawnSync) {
  const work = mkdtempSync(join(tmpdir(), 'ah-cloud-fit-'));
  try {
    const samples = join(work, 'anon');
    // The sampler reads the scope's own cgroup (the shell is in it), and the
    // command runs in the foreground; the sampler stops with the command. A
    // scope runs its command as systemd-run's child, so the environment
    // carries the command and the samples file.
    const script =
      'cg=/sys/fs/cgroup$(sed -n "s/^0:://p" /proc/self/cgroup); ' +
      '( while :; do awk \'$1=="anon"{print $2}\' "$cg/memory.stat" >> "$CFM_SAMPLES" 2>/dev/null; sleep 0.5; done ) & s=$!; ' +
      'sh -c "$CFM_CMD"; rc=$?; ' +
      'awk \'$1=="anon"{print $2}\' "$cg/memory.stat" >> "$CFM_SAMPLES" 2>/dev/null; kill $s 2>/dev/null; exit $rc';
    const r = run(
      'systemd-run',
      [
        '--user',
        '--scope',
        '--quiet',
        '--collect',
        '-p',
        `MemoryMax=${memoryMax}`,
        '-p',
        'MemorySwapMax=0',
        '--',
        'sh',
        '-c',
        script,
      ],
      { cwd, stdio: 'inherit', env: { ...process.env, CFM_SAMPLES: samples, CFM_CMD: cmd } },
    );
    let peak = null;
    try {
      const values = readFileSync(samples, 'utf8')
        .split('\n')
        .map(Number)
        .filter(n => Number.isSafeInteger(n) && n > 0);
      if (values.length) peak = Math.max(...values);
    } catch {
      peak = null;
    }
    return { rc: r.status, signal: r.signal ?? null, peakAnon: peak };
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/**
 * Whether a user systemd that can create scopes answers here.
 *
 * @param {typeof spawnSync} run
 */
export function userScopesAvailable(run = spawnSync) {
  const r = run('systemd-run', ['--user', '--scope', '--quiet', '--collect', '--', 'true'], { encoding: 'utf8' });
  return r.status === 0;
}

/** @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io */
async function cmdMeasure(a, io) {
  const dir = a.one('checkout');
  const build = a.one('build');
  if (!dir || !build) throw new UsageError('measure needs --checkout <dir> and --build <command>');
  const info = checkoutInfo(resolve(dir), io.run);
  if (!userScopesAvailable(io.run)) {
    throw new UsageError('measure needs a user systemd that can create scopes (systemd-run --user --scope); nothing was measured');
  }
  const memoryMax = parseBytes(a.one('memory-max') ?? '8GiB');
  const roots = [info.top, ...a.all('cache-dir').map(d => resolve(d))];
  const size = () => roots.reduce((n, d) => n + treeBytes(d), 0);
  const started = io.now();
  const before = size();
  const b = runPhase(build, info.top, memoryMax, io.run);
  /** @type {Record<string, number>} */
  const figures = {};
  if (b.peakAnon !== null) figures['memory.buildPeak'] = b.peakAnon;
  /** @type {import('./records.mjs').RecordStatus} */
  const status = { buildOk: b.rc === 0 };
  const test = a.one('test');
  if (test && b.rc === 0) {
    const t = runPhase(test, info.top, memoryMax, io.run);
    // A test run that ends by a signal (an OOM kill under the cap) did not run to a verdict.
    const verdict = t.signal === null && t.rc !== null && t.rc < 128;
    status.testsRan = verdict;
    status.testsPassed = t.rc === 0;
    if (t.peakAnon !== null) figures['memory.testPeak'] = t.peakAnon;
  }
  const after = size();
  figures['disk.clean'] = Math.max(0, after - before);
  const record = recordFrom(
    {
      ...identityFrom(a, io.run),
      measuredAt: new Date(started).toISOString(),
      provenance: 'manual',
      host: hostname().slice(0, 256),
      tool: 'ah-cloud-fit measure',
      figures: nest(figures),
      status,
    },
    io.now(),
  );
  await writeRecords([record], spoolOf(a, io.env), io.now(), 'measure', io.out);
  return b.rc === 0 ? 0 : 1;
}

/** @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io */
async function cmdImportBaseline(a, io) {
  const file = a.positional[1];
  if (!file) throw new UsageError('import-baseline needs the baseline file');
  const doc = JSON.parse(readFileSync(file, 'utf8'));
  if (doc?.schema !== BASELINE_SCHEMA) throw new UsageError(`${file} is not a ${BASELINE_SCHEMA} document`);
  /** @type {Record<string, string>} */
  const urls = {};
  if (a.one('resolve-urls') === 'true') {
    for (const r of Array.isArray(doc.repos) ? doc.repos : []) {
      if (typeof r?.workspace !== 'string' || typeof r?.repo !== 'string') continue;
      try {
        const info = checkoutInfo(join(r.workspace, r.repo), io.run);
        const scope = basename(r.workspace);
        if (info.url) urls[`${scope}/${r.repo}`] = info.url;
      } catch {
        // No local checkout: that repository's freshness is judged by age.
      }
    }
  }
  const nowMs = io.now();
  const { records, rejected } = recordsFromBaseline(doc, nowMs, { urls });
  for (const r of rejected) io.err(`skipped ${r.reason}`);
  if (records.length === 0) {
    io.err('the baseline has no usable repository');
    return 1;
  }
  await writeRecords(records, spoolOf(a, io.env), nowMs, 'baseline', io.out);
  return 0;
}

/** @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io */
async function cmdIngestMetrics(a, io) {
  const target = a.positional[1];
  if (!target) throw new UsageError('ingest-metrics needs a .jsonl file or a directory of them');
  const files = statSync(target).isDirectory()
    ? readdirSync(target)
        .filter(n => n.endsWith('.jsonl'))
        .sort()
        .map(n => join(target, n))
    : [target];
  const provenance = a.one('provenance');
  if (provenance !== undefined && !PROVENANCES.includes(provenance)) {
    throw new UsageError(`--provenance must be one of ${PROVENANCES.join(', ')}`);
  }
  const nowMs = io.now();
  /** @type {MeasurementRecord[]} */
  const records = [];
  for (const f of files) {
    // A line without its own provenance takes the flag's.
    const lines = readFileSync(f, 'utf8')
      .split('\n')
      .map(l => {
        if (!provenance || l.trim() === '') return l;
        try {
          const o = JSON.parse(l);
          if (o && typeof o === 'object' && o.labels && typeof o.labels === 'object' && o.labels.provenance === undefined) {
            o.labels.provenance = provenance;
            return JSON.stringify(o);
          }
        } catch {
          // parseSpool reports it.
        }
        return l;
      });
    const parsed = parseSpool(lines.join('\n'), nowMs);
    for (const r of parsed.rejected) io.err(`${f}:${r.line}: ${r.reason}`);
    records.push(...parsed.records);
  }
  if (records.length === 0) {
    io.err('no cloud-fit metrics found');
    return 1;
  }
  await writeRecords(records, spoolOf(a, io.env), nowMs, 'metrics', io.out);
  return 0;
}

/** @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io */
async function cmdHarvestRunquota(a, io) {
  const key = a.one('key');
  const phase = a.one('phase') ?? 'build';
  if (!key) throw new UsageError('harvest-runquota needs --key <stats key>');
  if (phase !== 'build' && phase !== 'test') throw new UsageError('--phase must be build or test');
  let text;
  const from = a.one('from');
  if (from === '-') text = io.stdin();
  else if (from) text = readFileSync(from, 'utf8');
  else {
    // `runquota stats export KEY` prints NDJSON on stdout and its status on
    // stderr; exit 3 is "no rows", exit 4 "the instrument is not working"
    // (runquota's agent guide, "Read the status, not the row count").
    const r = io.run('runquota', ['stats', 'export', key, '--limit', '600'], { encoding: 'utf8' });
    if (r.error) throw new UsageError(`runquota could not run: ${r.error.message}`);
    if (r.status === 3) {
      io.err(`runquota has no rows for ${key}: ${String(r.stderr).trim()}`);
      return 1;
    }
    if (r.status !== 0) throw new UsageError(`runquota stats export failed (exit ${r.status}): ${String(r.stderr).trim()}`);
    text = String(r.stdout);
  }
  /** @type {{ commit: string, at: number, peak: number }[]} */
  const rows = [];
  for (const line of text.split('\n')) {
    if (line.trim() === '') continue;
    let o;
    try {
      o = JSON.parse(line);
    } catch {
      continue;
    }
    if (o?.command_stats_id !== undefined && o.command_stats_id !== key) continue;
    if (o?.termination !== 'exited' || o?.exit_status !== 0) continue;
    if (typeof o.run_git_commit !== 'string' || !Number.isSafeInteger(o.peak_rss_bytes)) continue;
    const at = Number(o.started_at_unix_millis) + (Number(o.duration_millis) || 0);
    if (!Number.isFinite(at)) continue;
    rows.push({ commit: o.run_git_commit.toLowerCase(), at, peak: o.peak_rss_bytes });
  }
  if (rows.length === 0) {
    io.err(`no clean run of ${key} with a commit and a peak`);
    return 1;
  }
  const newest = rows.reduce((x, y) => (y.at > x.at ? y : x));
  const same = rows.filter(r => r.commit === newest.commit);
  const nowMs = io.now();
  const identity = identityFrom(a, io.run);
  const record = recordFrom(
    {
      ...identity,
      commit: newest.commit,
      measuredAt: new Date(Math.max(...same.map(r => r.at))).toISOString(),
      provenance: 'passive-runquota',
      tool: `runquota stats export ${key}`.slice(0, 256),
      figures: { memory: { [`${phase}Peak`]: Math.max(...same.map(r => r.peak)) } },
      ...(phase === 'test' ? { status: { testsRan: true } } : {}),
    },
    nowMs,
  );
  await writeRecords([record], spoolOf(a, io.env), nowMs, 'runquota', io.out);
  return 0;
}

/**
 * The size of a checkout's sources: the apparent size of every file Git
 * tracks (`git ls-files`), a symbolic link counted as the link.
 *
 * @param {string} top the checkout's top directory
 * @param {typeof spawnSync} run
 */
export function trackedBytes(top, run = spawnSync) {
  const r = run('git', ['-C', top, 'ls-files', '-z'], { encoding: 'utf8', maxBuffer: 256 * 2 ** 20 });
  if (r.status !== 0) throw new UsageError(`git ls-files failed in ${top}: ${String(r.stderr).trim()}`);
  let total = 0;
  for (const name of String(r.stdout).split('\0')) {
    if (name === '') continue;
    try {
      total += lstatSync(join(top, name)).size;
    } catch {
      // Deleted in the work tree: not part of what is shipped.
    }
  }
  return total;
}

/**
 * `closure`: the checkout's dev shell closure (every store path with its NAR
 * size) and the size of its sources, as a closures document in the spool
 * (specs/Workspace-Cloud-Fit-Monitor.md § Develop set and dependency
 * overlap). Without `--from`, it builds the dev shell into a temporary
 * profile (`nix develop --profile`, which keeps the shell's inputs as the
 * profile's closure) and reads `nix path-info --recursive --json` of it.
 *
 * @param {ReturnType<typeof parseArgs>} a @param {Required<CliIo>} io
 */
async function cmdClosure(a, io) {
  const dir = a.one('checkout');
  if (!dir) throw new UsageError('closure needs --checkout <dir>');
  const info = checkoutInfo(resolve(dir), io.run);
  let text;
  const from = a.one('from');
  if (from === '-') text = io.stdin();
  else if (from) text = readFileSync(from, 'utf8');
  else {
    const tmp = mkdtempSync(join(tmpdir(), 'ah-cloud-fit-shell-'));
    try {
      const profile = join(tmp, 'shell');
      const installable = a.one('installable') ?? info.top;
      const dev = io.run('nix', ['develop', installable, '--profile', profile, '--command', 'true'], {
        cwd: info.top,
        encoding: 'utf8',
        stdio: ['ignore', 'ignore', 'pipe'],
      });
      if (dev.error) throw new UsageError(`nix could not run: ${dev.error.message}`);
      if (dev.status !== 0) throw new UsageError(`nix develop failed (exit ${dev.status}): ${String(dev.stderr).trim().slice(-2000)}`);
      const pi = io.run('nix', ['path-info', '--recursive', '--json', profile], {
        encoding: 'utf8',
        maxBuffer: 512 * 2 ** 20,
      });
      if (pi.status !== 0) throw new UsageError(`nix path-info failed (exit ${pi.status}): ${String(pi.stderr).trim().slice(-2000)}`);
      text = String(pi.stdout);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  }
  let json;
  try {
    json = JSON.parse(text);
  } catch {
    throw new UsageError('the path-info output is not JSON (pass nix path-info --recursive --json output)');
  }
  /** @type {[string, number][]} */
  let entries;
  try {
    entries = pathInfoEntries(json);
  } catch (err) {
    throw new UsageError(err instanceof Error ? err.message : String(err));
  }
  if (entries.length === 0) {
    io.err('the dev shell has no store path');
    return 1;
  }
  const nowMs = io.now();
  const scope = a.one('scope');
  const doc = {
    schema: CLOSURES_SCHEMA,
    measuredAt: new Date(nowMs).toISOString(),
    storePaths: entries.map(([base, bytes]) => ({ path: `/nix/store/${base}`, bytes })),
    repos: [
      {
        repo: info.repo,
        ...(scope ? { scope } : {}),
        commit: info.commit,
        sourceBytes: trackedBytes(info.top, io.run),
        directDeps: a.all('dep'),
        pathIds: entries.map((_, i) => i),
      },
    ],
  };
  // The worker's own reading, so nothing written is rejected later.
  const check = parseClosures(doc, nowMs);
  if (check.rejected.length) throw new UsageError(check.rejected.map(r => r.reason).join('; '));
  const file = await writeSpoolFile(spoolOf(a, io.env), `${JSON.stringify(doc)}\n`, 'closure');
  const total = entries.reduce((n, [, b]) => n + b, 0);
  io.out(`wrote the dev shell closure of ${info.repo} (${entries.length} store paths, ${total} bytes) to ${file}`);
  return 0;
}

/**
 * Run the CLI.
 *
 * @param {string[]} argv the arguments after the program name
 * @param {CliIo} [io]
 * @returns {Promise<number>} the exit code
 */
export async function main(argv, io = {}) {
  /** @type {Required<CliIo>} */
  const ioFull = {
    env: io.env ?? process.env,
    out: io.out ?? (l => process.stdout.write(`${l}\n`)),
    err: io.err ?? (l => process.stderr.write(`${l}\n`)),
    now: io.now ?? (() => Date.now()),
    stdin: io.stdin ?? (() => readFileSync(0, 'utf8')),
    run: io.run ?? spawnSync,
  };
  try {
    const a = parseArgs(argv, new Set(['resolve-urls', 'help']));
    const cmd = a.positional[0];
    if (!cmd || a.one('help') === 'true') {
      ioFull.out(USAGE);
      return cmd ? 0 : 2;
    }
    switch (cmd) {
      case 'path':
        ioFull.out(spoolOf(a, ioFull.env));
        return 0;
      case 'record':
        return await cmdRecord(a, ioFull);
      case 'measure':
        return await cmdMeasure(a, ioFull);
      case 'import-baseline':
        return await cmdImportBaseline(a, ioFull);
      case 'ingest-metrics':
        return await cmdIngestMetrics(a, ioFull);
      case 'harvest-runquota':
        return await cmdHarvestRunquota(a, ioFull);
      case 'closure':
        return await cmdClosure(a, ioFull);
      default:
        throw new UsageError(`unknown command ${cmd}\n${USAGE}`);
    }
  } catch (err) {
    if (err instanceof UsageError) {
      ioFull.err(`ah-cloud-fit: ${err.message}`);
      return 2;
    }
    ioFull.err(`ah-cloud-fit: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }
}

// Run when executed directly, not when imported.
if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  main(process.argv.slice(2)).then(code => {
    process.exitCode = code;
  });
}
