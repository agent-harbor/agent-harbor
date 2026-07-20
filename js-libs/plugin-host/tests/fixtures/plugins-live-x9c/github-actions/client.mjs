// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The real GitHub Actions client (the `ci.provider@1` backend). Talks to
// `api.github.com` through the injectable transport with the same auth +
// pagination + rate-limit discipline as the forge client, plus artifact download
// (binary) for the `.ah/metrics` custom-metrics scheme.

const MAX_RATE_RETRIES = 4;

export function parseNextLink(linkHeader) {
  if (!linkHeader) return undefined;
  for (const part of linkHeader.split(',')) {
    const m = part.match(/<([^>]+)>\s*;\s*rel="([^"]+)"/);
    if (m && m[2] === 'next') return m[1];
  }
  return undefined;
}

function isRateLimited(res) {
  if (res.status === 429) return true;
  if (res.status === 403 && res.headers['x-ratelimit-remaining'] === '0') return true;
  return false;
}

function backoffMs(res, nowSec) {
  const retryAfter = res.headers['retry-after'];
  if (retryAfter !== undefined) return Math.max(0, Number(retryAfter) * 1000);
  const reset = res.headers['x-ratelimit-reset'];
  if (reset !== undefined) return Math.max(0, (Number(reset) - nowSec) * 1000);
  return 1000;
}

export function createActionsClient({ transport, token, baseUrl = 'https://api.github.com', now }) {
  const nowSec = now ?? (() => Math.floor(Date.now() / 1000));

  function headers() {
    return {
      authorization: `Bearer ${token}`,
      accept: 'application/vnd.github+json',
      'x-github-api-version': '2022-11-28',
      'user-agent': 'agent-harbor-github-actions-provider',
    };
  }

  async function get(url) {
    let attempt = 0;
    for (;;) {
      const res = await transport.fetch(url, { method: 'GET', headers: headers() });
      if (isRateLimited(res)) {
        if (attempt >= MAX_RATE_RETRIES) throw new Error(`actions rate limit: gave up on ${url}`);
        await transport.sleep(backoffMs(res, nowSec()));
        attempt += 1;
        continue;
      }
      if (!res.ok) throw new Error(`actions GET ${url} -> ${res.status}`);
      return res;
    }
  }

  /** Follow `Link: rel="next"`, concatenating each page's `workflow_runs`/`jobs`. */
  async function getPagedField(url, field) {
    const items = [];
    let next = url;
    while (next) {
      const res = await get(next);
      const page = JSON.parse(res.text);
      for (const it of Array.isArray(page?.[field]) ? page[field] : []) items.push(it);
      next = parseNextLink(res.headers['link']);
    }
    return items;
  }

  return {
    async listRunsRaw(owner, name) {
      return getPagedField(
        `${baseUrl}/repos/${owner}/${name}/actions/runs?per_page=100`,
        'workflow_runs',
      );
    },
    async listJobsRaw(owner, name, runId) {
      return getPagedField(
        `${baseUrl}/repos/${owner}/${name}/actions/runs/${runId}/jobs?per_page=100`,
        'jobs',
      );
    },
    async listArtifactsRaw(owner, name, runId) {
      return getPagedField(
        `${baseUrl}/repos/${owner}/${name}/actions/runs/${runId}/artifacts?per_page=100`,
        'artifacts',
      );
    },
    /** Download an artifact zip; returns its raw bytes (Buffer). */
    async downloadArtifact(url) {
      const res = await get(url);
      return res.bytes;
    },
  };
}
