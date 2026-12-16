// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The spool: the `incoming/` directory of the plugin's private storage
 * directory (PF-AREQ7), where the extension's CLI and any passive producer
 * drop measurement files, and the worker picks them up
 * (specs/Workspace-Cloud-Fit-Monitor.md § Data flow, § CLI).
 *
 *   <storage>/incoming/    files waiting (`*.jsonl`, `*.json`; a name starting
 *                          with `.` is a file being written and is skipped)
 *   <storage>/processed/   files read in full (the newest {@link KEEP_PROCESSED})
 *   <storage>/rejected/    files with rejected lines, each with `<name>.reasons.json`
 *
 * Writers make a file appear atomically: they write `.<name>.tmp` and rename
 * it into place ({@link writeSpoolFile}), so the worker never reads half a
 * file. Both the worker (`index.mjs`) and the CLI (`cli.mjs`) use this module,
 * and the CLI finds the directory as the plugin host does
 * ({@link spoolDirFor}, mirroring `js-libs/plugin-host/src/plugin-storage.ts`).
 */

import { mkdir, readFile, readdir, rename, rm, stat, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { isAbsolute, join } from 'node:path';
import { MAX_SPOOL_FILE_BYTES, parseSpool } from './records.mjs';
import { recordToPoints } from './store.mjs';
import { CLOSURES_SCHEMA, closuresDocs, emptyClosures, mergeClosures, parseClosures } from './overlap.mjs';

/** The plugin's id, as in `ah-plugin.json` (its storage directory's name). */
export const PLUGIN_ID = 'cloud-fit-monitor';

export const INCOMING = 'incoming';
export const PROCESSED = 'processed';
export const REJECTED = 'rejected';

/**
 * The develop-set closures the worker has accepted (`overlap.mjs`), one
 * closures document per line, rewritten whole on every change.
 */
export const CLOSURES_FILE = 'closures.jsonl';

/** Processed files kept for inspection; older ones are deleted. */
export const KEEP_PROCESSED = 200;

/** The host's per-append cap (specs/Plugin-Framework.md § Time series). */
const APPEND_CHUNK = 1000;

/**
 * The plugin host's state root, resolved exactly as `resolveStateRoot` in
 * `js-libs/plugin-host/src/plugin-storage.ts` does (the layout is a contract,
 * specs/Plugin-Framework.md § Plugin storage).
 *
 * @param {Record<string, string | undefined>} [env]
 * @param {() => string} [home]
 * @returns {string | null}
 */
export function resolveStateRoot(env = process.env, home = homedir) {
  const explicit = env.AH_PLUGIN_HOST_STATE_DIR;
  if (explicit !== undefined && explicit !== '') return isAbsolute(explicit) ? explicit : null;
  const xdg = env.XDG_STATE_HOME;
  if (xdg !== undefined && isAbsolute(xdg)) return join(xdg, 'agent-harbor', 'plugin-host');
  let h;
  try {
    h = home();
  } catch {
    return null;
  }
  return h && isAbsolute(h) ? join(h, '.local', 'state', 'agent-harbor', 'plugin-host') : null;
}

/**
 * One id as one path segment, as the host encodes it (`pathSegment`).
 *
 * @param {string} id
 */
export function pathSegment(id) {
  if (id === '') return '%00';
  return encodeURIComponent(id).replace(
    /[.!~*'()]/g,
    c => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')}`,
  );
}

/**
 * The spool directory of this plugin for a tenant under a state root.
 *
 * @param {string} root
 * @param {string} tenant
 */
export function spoolDirFor(root, tenant) {
  return join(root, 'tenants', pathSegment(tenant), 'plugins', pathSegment(PLUGIN_ID), 'storage', INCOMING);
}

/**
 * Write `text` into the spool as one new file, atomically.
 *
 * @param {string} incoming the spool directory
 * @param {string} text
 * @param {string} [hint] a word for the file name (the producer)
 * @returns {Promise<string>} the file's path
 */
export async function writeSpoolFile(incoming, text, hint = 'record') {
  await mkdir(incoming, { recursive: true, mode: 0o700 });
  const safe = hint.replace(/[^A-Za-z0-9_-]/g, '-').slice(0, 32) || 'record';
  const name = `${new Date().toISOString().replace(/[:.]/g, '-')}-${process.pid}-${Math.random().toString(36).slice(2, 8)}-${safe}.jsonl`;
  const tmp = join(incoming, `.${name}.tmp`);
  await writeFile(tmp, text, { mode: 0o600 });
  const file = join(incoming, name);
  await rename(tmp, file);
  return file;
}

/**
 * @typedef {{
 *   files: number,
 *   records: number,
 *   rejected: number,
 *   closures: number,
 *   problems: string[],
 * }} IngestResult
 *   `rejected` counts rejected lines; `closures` counts the repositories'
 *   develop-set closures accepted; `problems` names files that could not be
 *   read or moved (they stay in `incoming/` and are retried).
 */

/**
 * Read every waiting spool file, append its records to the series through
 * `append`, and move it to `processed/` (or `rejected/`, with its reasons).
 * A file whose append fails stays in `incoming/` and is retried at the next
 * ingest; the store collapses a record appended twice.
 *
 * @param {string} storageDir the plugin's storage directory
 * @param {(series: string, points: import('./store.mjs').StoredPoint[]) => Promise<unknown>} append
 * @param {number} nowMs
 * @returns {Promise<IngestResult>}
 */
export async function ingestSpool(storageDir, append, nowMs) {
  const incoming = join(storageDir, INCOMING);
  await mkdir(incoming, { recursive: true, mode: 0o700 });
  await mkdir(join(storageDir, PROCESSED), { recursive: true, mode: 0o700 });
  await mkdir(join(storageDir, REJECTED), { recursive: true, mode: 0o700 });
  const names = (await readdir(incoming))
    .filter(n => !n.startsWith('.') && (n.endsWith('.jsonl') || n.endsWith('.json')))
    .sort();
  /** @type {IngestResult} */
  const result = { files: 0, records: 0, rejected: 0, closures: 0, problems: [] };
  for (const name of names) {
    const file = join(incoming, name);
    try {
      const info = await stat(file);
      if (!info.isFile()) continue;
      const text = info.size > MAX_SPOOL_FILE_BYTES ? null : await readFile(file, 'utf8');
      const closuresDoc = text === null ? null : closuresDocOf(text);
      /** @type {import('./records.mjs').ParsedSpool} */
      let parsed;
      if (text === null) {
        parsed = { records: [], rejected: [{ line: 0, reason: `the file is larger than ${MAX_SPOOL_FILE_BYTES} bytes` }], ignored: 0 };
      } else if (closuresDoc !== null) {
        // A develop-set closures document: merged into the closures file, not the series.
        const got = parseClosures(closuresDoc, nowMs);
        if (got.closures.repos.size > 0) {
          await writeClosures(storageDir, mergeClosures(await readClosures(storageDir), got.closures));
          result.closures += got.closures.repos.size;
        }
        parsed = { records: [], rejected: got.rejected, ignored: 0 };
      } else parsed = parseSpool(text, nowMs);
      /** @type {Map<string, import('./store.mjs').StoredPoint[]>} */
      const bySeries = new Map();
      for (const r of parsed.records) {
        for (const [series, points] of recordToPoints(r)) {
          bySeries.set(series, [...(bySeries.get(series) ?? []), ...points]);
        }
      }
      for (const [series, points] of bySeries) {
        for (let i = 0; i < points.length; i += APPEND_CHUNK) {
          await append(series, points.slice(i, i + APPEND_CHUNK));
        }
      }
      const stamp = new Date(nowMs).toISOString().replace(/[:.]/g, '-');
      if (parsed.rejected.length > 0) {
        await writeFile(
          join(storageDir, REJECTED, `${stamp}-${name}.reasons.json`),
          `${JSON.stringify({ file: name, accepted: parsed.records.length, rejected: parsed.rejected }, null, 1)}\n`,
          { mode: 0o600 },
        );
        await rename(file, join(storageDir, REJECTED, `${stamp}-${name}`));
      } else {
        await rename(file, join(storageDir, PROCESSED, `${stamp}-${name}`));
      }
      result.files += 1;
      result.records += parsed.records.length;
      result.rejected += parsed.rejected.length;
    } catch (err) {
      result.problems.push(`${name}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }
  await pruneProcessed(join(storageDir, PROCESSED));
  return result;
}

/**
 * The text as a closures document, or null when it is not one.
 *
 * @param {string} text
 * @returns {unknown}
 */
function closuresDocOf(text) {
  const t = text.trim();
  if (!t.startsWith('{') || !t.includes(CLOSURES_SCHEMA)) return null;
  try {
    const doc = JSON.parse(t);
    return doc && doc.schema === CLOSURES_SCHEMA ? doc : null;
  } catch {
    return null;
  }
}

/**
 * The closures the worker has accepted, or none. A line that no longer reads
 * (a hand edit) is skipped.
 *
 * @param {string} storageDir
 * @returns {Promise<import('./overlap.mjs').ClosureSet>}
 */
export async function readClosures(storageDir) {
  let text;
  try {
    text = await readFile(join(storageDir, CLOSURES_FILE), 'utf8');
  } catch (err) {
    if (/** @type {NodeJS.ErrnoException} */ (err).code === 'ENOENT') return emptyClosures();
    throw err;
  }
  let set = emptyClosures();
  for (const line of text.split('\n')) {
    if (line.trim() === '') continue;
    try {
      set = mergeClosures(set, parseClosures(JSON.parse(line), Number.MAX_SAFE_INTEGER).closures);
    } catch {
      // skipped
    }
  }
  return set;
}

/**
 * Replace the closures file, atomically.
 *
 * @param {string} storageDir
 * @param {import('./overlap.mjs').ClosureSet} set
 */
async function writeClosures(storageDir, set) {
  const tmp = join(storageDir, `.${CLOSURES_FILE}.tmp`);
  await writeFile(tmp, closuresDocs(set).map(d => `${JSON.stringify(d)}\n`).join(''), { mode: 0o600 });
  await rename(tmp, join(storageDir, CLOSURES_FILE));
}

/** Delete all but the newest {@link KEEP_PROCESSED} processed files. @param {string} dir */
async function pruneProcessed(dir) {
  const names = (await readdir(dir)).sort();
  for (const old of names.slice(0, Math.max(0, names.length - KEEP_PROCESSED))) {
    await rm(join(dir, old), { force: true });
  }
}
