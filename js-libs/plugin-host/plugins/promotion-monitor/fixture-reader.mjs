// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A replay of recorded GitHub GraphQL responses for the live tests (no
 * network), selected the way the X9c provider fixtures select theirs: when the
 * plugin host's environment sets `AH_PLUGIN_HTTP_FIXTURES` to a directory, the
 * monitor reads `<dir>/promotion-monitor.json` instead of calling GitHub
 * (milestones/Plugin-Framework.milestones.org, X9c "Injectable HTTP transport
 * seam"). The variable belongs to whoever starts the host (a test, never a
 * tenant: a tenant writes options, not the host's environment).
 *
 * The recording file names a capture in the layout of
 * `tests/fixtures/promotion-monitor/captured-2026-11-04/` and the clock to
 * classify it at:
 *
 *   { "clock": "<ISO time>", "index": "<path of the capture's index.json, relative to this file>" }
 *
 * The index lists, per batch file, the repositories in the order of the
 * batch's aliases (`r0`, `r1`, ...; a bare name is in metacraft-labs). The
 * replay answers each query the real reader sends (`buildQuery`: the owners
 * and names in the variables `o<j>` / `n<j>`) with the recorded node of each
 * repository under the query's own alias, and the recorded errors of that
 * repository re-pathed to it. A repository the capture lacks answers as GitHub
 * does for a missing one: a null node and a NOT_FOUND error. So the whole
 * reader (`createGithubReader`) and the phase model run unchanged over it.
 */

import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { DEFAULT_OWNER, parseRepo } from './github-graphql.mjs';

/** The environment variable naming the recordings directory. */
export const FIXTURES_ENV = 'AH_PLUGIN_HTTP_FIXTURES';

/** The recording file's name inside that directory. */
export const RECORDING_FILE = 'promotion-monitor.json';

/**
 * @typedef {object} Recording
 * @property {number} clockMs the time the capture is classified at
 * @property {Map<string, { node: any, errors: any[] }>} repos by `owner/name`
 */

/**
 * Load a recording file.
 *
 * @param {string} file
 * @returns {Recording}
 */
export function loadRecording(file) {
  const spec = JSON.parse(readFileSync(file, 'utf8'));
  const clockMs = Date.parse(spec?.clock);
  if (!Number.isFinite(clockMs)) throw new Error(`promotion-monitor: ${file} has no valid "clock"`);
  if (typeof spec.index !== 'string') throw new Error(`promotion-monitor: ${file} names no "index"`);
  const indexFile = resolve(dirname(file), spec.index);
  const index = JSON.parse(readFileSync(indexFile, 'utf8'));
  /** @type {Map<string, { node: any, errors: any[] }>} */
  const repos = new Map();
  for (const batch of index.batches ?? []) {
    const body = JSON.parse(readFileSync(join(dirname(indexFile), batch.file), 'utf8'));
    (batch.repos ?? []).forEach((/** @type {string} */ spec, /** @type {number} */ j) => {
      const { owner, name } = parseRepo(spec, DEFAULT_OWNER);
      const alias = `r${j}`;
      const errors = Array.isArray(body.errors)
        ? body.errors.filter((/** @type {any} */ e) => Array.isArray(e?.path) && e.path[0] === alias)
        : [];
      repos.set(`${owner}/${name}`, { node: body.data?.[alias] ?? null, errors });
    });
  }
  return { clockMs, repos };
}

/**
 * A `fetch` that answers the reader's GraphQL queries from a recording.
 *
 * @param {Recording} recording
 * @returns {typeof globalThis.fetch}
 */
export function replayFetch(recording) {
  return /** @type {typeof globalThis.fetch} */ (
    async (/** @type {unknown} */ _url, /** @type {RequestInit | undefined} */ init) => {
      const { variables } = JSON.parse(String(init?.body ?? '{}'));
      /** @type {Record<string, any>} */
      const data = {};
      /** @type {any[]} */
      const errors = [];
      for (let j = 0; typeof variables?.[`o${j}`] === 'string'; j++) {
        const alias = `r${j}`;
        const key = `${variables[`o${j}`]}/${variables[`n${j}`]}`;
        const hit = recording.repos.get(key);
        data[alias] = hit ? hit.node : null;
        if (hit) {
          for (const e of hit.errors) errors.push({ ...e, path: [alias, ...e.path.slice(1)] });
        } else {
          errors.push({
            type: 'NOT_FOUND',
            path: [alias],
            message: `Could not resolve to a Repository with the name '${key}'.`,
          });
        }
      }
      return new Response(JSON.stringify(errors.length > 0 ? { data, errors } : { data }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
  );
}

/**
 * The recording the host's environment selects, or null when it selects none.
 *
 * @param {Record<string, string | undefined>} [env]
 * @returns {Recording | null}
 */
export function recordingFromEnv(env = process.env) {
  const dir = env[FIXTURES_ENV];
  return dir ? loadRecording(join(dir, RECORDING_FILE)) : null;
}
