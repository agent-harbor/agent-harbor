// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The real GitHub REST client. This is production code: given a live transport it
// talks to `https://api.github.com`. It owns three things the contract requires of
// a real forge provider:
//
//   1. **Auth** — every request carries `Authorization: Bearer <github_token>`
//      (the token this provider owns; the consumer never sees it), plus the
//      GitHub-recommended `Accept` / `X-GitHub-Api-Version` / `User-Agent`.
//   2. **Pagination** — list endpoints follow the RFC-5988 `Link: …; rel="next"`
//      header until exhausted, so a multi-page result is fully collected.
//   3. **Rate limiting** — a `429`, or a `403` with `X-RateLimit-Remaining: 0`,
//      is respected: the client waits `Retry-After` seconds (or until
//      `X-RateLimit-Reset`) and retries, bounded by a max attempt count.

const MAX_RATE_RETRIES = 4;

/** Parse the `rel="next"` URL out of a GitHub `Link` header, if present. */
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

/** Milliseconds to wait for a rate-limited response (Retry-After or reset delta). */
function backoffMs(res, nowSec) {
  const retryAfter = res.headers['retry-after'];
  if (retryAfter !== undefined) return Math.max(0, Number(retryAfter) * 1000);
  const reset = res.headers['x-ratelimit-reset'];
  if (reset !== undefined) return Math.max(0, (Number(reset) - nowSec) * 1000);
  return 1000;
}

export function createGithubClient({ transport, token, baseUrl = 'https://api.github.com', now }) {
  const nowSec = now ?? (() => Math.floor(Date.now() / 1000));

  function headers() {
    return {
      authorization: `Bearer ${token}`,
      accept: 'application/vnd.github+json',
      'x-github-api-version': '2022-11-28',
      'user-agent': 'agent-harbor-github-provider',
    };
  }

  /** One authenticated GET with transparent rate-limit backoff + retry. */
  async function get(url) {
    let attempt = 0;
    for (;;) {
      const res = await transport.fetch(url, { method: 'GET', headers: headers() });
      if (isRateLimited(res)) {
        if (attempt >= MAX_RATE_RETRIES) throw new Error(`github rate limit: gave up on ${url}`);
        await transport.sleep(backoffMs(res, nowSec()));
        attempt += 1;
        continue;
      }
      if (!res.ok) throw new Error(`github GET ${url} -> ${res.status}`);
      return res;
    }
  }

  /** Follow `Link: rel="next"` from `url`, concatenating each page's JSON array. */
  async function getPaged(url) {
    const items = [];
    let next = url;
    while (next) {
      const res = await get(next);
      const page = JSON.parse(res.text);
      for (const it of Array.isArray(page) ? page : []) items.push(it);
      next = parseNextLink(res.headers['link']);
    }
    return items;
  }

  return {
    async listReposRaw() {
      return getPaged(`${baseUrl}/user/repos?per_page=100&sort=full_name`);
    },
    async listCommitsRaw(owner, name, since) {
      const q = since ? `per_page=2&since=${encodeURIComponent(since)}` : 'per_page=2';
      return getPaged(`${baseUrl}/repos/${owner}/${name}/commits?${q}`);
    },
    async listPullsRaw(owner, name) {
      return getPaged(
        `${baseUrl}/repos/${owner}/${name}/pulls?state=all&per_page=100&sort=updated&direction=desc`,
      );
    },
    async listReviewsRaw(owner, name, number) {
      return getPaged(`${baseUrl}/repos/${owner}/${name}/pulls/${number}/reviews?per_page=100`);
    },
    async listTimelineRaw(owner, name, number) {
      return getPaged(`${baseUrl}/repos/${owner}/${name}/issues/${number}/timeline?per_page=100`);
    },
  };
}
