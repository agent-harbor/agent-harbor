// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The real GitLab REST (v4) client. Production code: given a live transport it
// talks to a GitLab base URL (`https://gitlab.com/api/v4` for SaaS, or a
// self-managed base). Mirrors the GitHub client's three responsibilities against
// GitLab's own conventions:
//
//   1. **Auth** — `Authorization: Bearer <gitlab_token>` (GitLab also accepts the
//      classic `PRIVATE-TOKEN` header; we use the standard Authorization header
//      the contract asserts on). The token is owned by this provider only.
//   2. **Pagination** — GitLab returns the next page number in the `X-Next-Page`
//      response header (empty when exhausted); the client follows it via
//      `?page=N` until there is no next page.
//   3. **Rate limiting** — a `429` with `Retry-After` (or `RateLimit-Reset`) is
//      respected with a bounded wait-and-retry.

const MAX_RATE_RETRIES = 4;

function isRateLimited(res) {
  return res.status === 429;
}

function backoffMs(res, nowSec) {
  const retryAfter = res.headers['retry-after'];
  if (retryAfter !== undefined) return Math.max(0, Number(retryAfter) * 1000);
  const reset = res.headers['ratelimit-reset'];
  if (reset !== undefined) return Math.max(0, (Number(reset) - nowSec) * 1000);
  return 1000;
}

/** Append a `page` query parameter to a base URL that already has a query string. */
function withPage(url, page) {
  return `${url}&page=${page}`;
}

export function createGitlabClient({
  transport,
  token,
  baseUrl = 'https://gitlab.com/api/v4',
  now,
}) {
  const nowSec = now ?? (() => Math.floor(Date.now() / 1000));

  function headers() {
    return {
      authorization: `Bearer ${token}`,
      accept: 'application/json',
      'user-agent': 'agent-harbor-gitlab-provider',
    };
  }

  async function get(url) {
    let attempt = 0;
    for (;;) {
      const res = await transport.fetch(url, { method: 'GET', headers: headers() });
      if (isRateLimited(res)) {
        if (attempt >= MAX_RATE_RETRIES) throw new Error(`gitlab rate limit: gave up on ${url}`);
        await transport.sleep(backoffMs(res, nowSec()));
        attempt += 1;
        continue;
      }
      if (!res.ok) throw new Error(`gitlab GET ${url} -> ${res.status}`);
      return res;
    }
  }

  /** Follow GitLab's `X-Next-Page` header, concatenating each page's JSON array. */
  async function getPaged(baseQueryUrl) {
    const items = [];
    let url = baseQueryUrl;
    for (;;) {
      const res = await get(url);
      const page = JSON.parse(res.text);
      for (const it of Array.isArray(page) ? page : []) items.push(it);
      const next = res.headers['x-next-page'];
      if (!next || next === '') break;
      url = withPage(baseQueryUrl, next);
    }
    return items;
  }

  return {
    async listProjectsRaw() {
      return getPaged(`${baseUrl}/projects?membership=true&per_page=100&order_by=path&sort=asc`);
    },
    async listCommitsRaw(projectId, since) {
      const q = since ? `per_page=2&since=${encodeURIComponent(since)}` : 'per_page=2';
      return getPaged(`${baseUrl}/projects/${projectId}/repository/commits?${q}`);
    },
    async listMergeRequestsRaw(projectId) {
      return getPaged(`${baseUrl}/projects/${projectId}/merge_requests?scope=all&per_page=100`);
    },
    async listMrNotesRaw(projectId, iid) {
      return getPaged(
        `${baseUrl}/projects/${projectId}/merge_requests/${iid}/notes?sort=asc&order_by=created_at&per_page=100`,
      );
    },
  };
}
