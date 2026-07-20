// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The injectable HTTP **transport seam** every X9c provider uses.
//
// Production uses the real `fetch` (this package declares its allow-listed
// network egress in `ah-plugin.json` `capabilities.network`). Tests replay
// RECORDED API responses through {@link replayTransport} so no live network is
// touched — the provider code path (auth header, pagination, rate-limit backoff,
// normalization) is byte-for-byte the same either way; only the transport differs.
//
// The seam is a plain object `{ fetch(url, init) -> {status, ok, headers, text,
// bytes}, sleep(ms) }`. The provider client never calls `globalThis.fetch`
// directly, so a test can hand it recorded responses; {@link selectTransport}
// picks the replay transport when the host set `AH_PLUGIN_HTTP_FIXTURES`
// (a directory of `<pluginId>.json` recordings), else the live one.

import { readFileSync } from 'node:fs';
import { join } from 'node:path';

function lowerHeaders(h) {
  const out = {};
  for (const [k, v] of Object.entries(h ?? {})) out[String(k).toLowerCase()] = String(v);
  return out;
}

/** The live transport — real `fetch`, real `setTimeout` backoff. */
export function realTransport() {
  return {
    async fetch(url, init = {}) {
      const res = await globalThis.fetch(url, init);
      const headers = {};
      res.headers.forEach((v, k) => {
        headers[k.toLowerCase()] = v;
      });
      const bytes = Buffer.from(await res.arrayBuffer());
      return { status: res.status, ok: res.ok, headers, text: bytes.toString('utf8'), bytes };
    },
    async sleep(ms) {
      await new Promise(r => setTimeout(r, ms));
    },
  };
}

/**
 * A transport that replays an ordered list of recorded responses. Each request is
 * matched to the FIRST not-yet-consumed recording with the same method + URL, so a
 * repeated URL (a paginated follow, or a rate-limit retry of the same page)
 * deterministically returns the next recorded response in sequence. Every request
 * (method, url, headers) is logged on `.requests` and every backoff on `.sleeps`,
 * so a test can assert the Authorization header was sent and that a rate-limit
 * response triggered a real wait — without a live network.
 */
export function replayTransport(recordings) {
  const pool = recordings.map(r => ({ rec: r, used: false }));
  const requests = [];
  const sleeps = [];
  return {
    requests,
    sleeps,
    async fetch(url, init = {}) {
      const method = String(init.method ?? 'GET').toUpperCase();
      const u = String(url);
      requests.push({ method, url: u, headers: lowerHeaders(init.headers) });
      const matches = p =>
        String(p.rec.method ?? 'GET').toUpperCase() === method && p.rec.url === u;
      // Prefer the next not-yet-consumed recording (this is what sequences a
      // paginated follow and a rate-limit retry of the SAME url through their
      // distinct recorded responses). When every match is already consumed, reuse
      // the last matching one — an idempotent re-fetch of an endpoint the flow
      // legitimately hits more than once returns the same response.
      let slot = pool.find(p => !p.used && matches(p));
      if (!slot) slot = [...pool].reverse().find(matches);
      if (!slot) throw new Error(`no recorded response for ${method} ${u}`);
      slot.used = true;
      const rec = slot.rec;
      const bytes =
        typeof rec.bodyBase64 === 'string'
          ? Buffer.from(rec.bodyBase64, 'base64')
          : Buffer.from(typeof rec.body === 'string' ? rec.body : JSON.stringify(rec.body ?? null));
      return {
        status: rec.status,
        ok: rec.status >= 200 && rec.status < 300,
        headers: lowerHeaders(rec.headers),
        text: bytes.toString('utf8'),
        bytes,
      };
    },
    async sleep(ms) {
      sleeps.push(ms);
    },
  };
}

/**
 * Pick the transport a worker-hosted provider runs with: the recorded replay when
 * the host exported `AH_PLUGIN_HTTP_FIXTURES` (deterministic tests, no network),
 * else the live network transport (production).
 */
export function selectTransport(pluginId) {
  const dir = process.env.AH_PLUGIN_HTTP_FIXTURES;
  if (dir) {
    const recordings = JSON.parse(readFileSync(join(dir, `${pluginId}.json`), 'utf8'));
    return replayTransport(recordings);
  }
  return realTransport();
}
