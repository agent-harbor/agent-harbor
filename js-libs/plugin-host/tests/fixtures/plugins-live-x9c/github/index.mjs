// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The **real** `github` forge provider (X9c). Unlike the X5 fixture, this makes
// genuine GitHub REST calls through an injectable transport: it owns the
// `github_token` secret, authenticates every request, follows Link-header
// pagination, and respects `X-RateLimit-*` / `Retry-After`, then normalizes into
// the frozen `forge.provider@1` model. In production the transport is real
// `fetch` against `api.github.com`; in tests it replays recorded responses (no
// network). The consumer reaches this provider only through the host broker and
// never receives the token.

import { createGithubClient } from './client.mjs';
import { selectTransport } from './http.mjs';
import {
  normalizeCommit,
  normalizePullRequest,
  normalizeRepo,
  normalizeReviews,
} from './normalize.mjs';

const CAPABILITIES = {
  reviews: true,
  reviewRequests: true,
  events: false, // poll-only in X9c; webhook ingestion is declared but not live here
  mergedBy: true,
  lineStats: false, // /commits list omits per-commit additions/deletions
};

function resolveRepo(args) {
  const repo = args?.repo;
  if (!repo || !repo.owner || !repo.name) throw new Error('github: method requires args.repo');
  return repo;
}

/**
 * Build the provider's normalized service methods over a client. Exposed for
 * direct (worker-less) T1 producer-golden tests; {@link activate} wires the same
 * methods into the host broker inside the provider's worker.
 */
export function createProvider({ transport, token, baseUrl }) {
  const client = createGithubClient({ transport, token, baseUrl });

  async function collectPulls(owner, name) {
    const rawPulls = await client.listPullsRaw(owner, name);
    const out = [];
    for (const raw of rawPulls) {
      const [reviews, timeline] = await Promise.all([
        client.listReviewsRaw(owner, name, raw.number),
        client.listTimelineRaw(owner, name, raw.number),
      ]);
      out.push(normalizePullRequest(raw, reviews, timeline));
    }
    return out;
  }

  async function collectReviews(owner, name) {
    const rawPulls = await client.listPullsRaw(owner, name);
    const out = [];
    for (const raw of rawPulls) {
      const reviews = await client.listReviewsRaw(owner, name, raw.number);
      for (const r of normalizeReviews(raw.number, reviews)) out.push(r);
    }
    return out;
  }

  return {
    id: () => 'github',
    capabilities: () => CAPABILITIES,
    supportsRepo: repo => !repo || repo.provider === undefined || repo.provider === 'github',

    async listRepositories() {
      const raw = await client.listReposRaw();
      return { items: raw.map(normalizeRepo) };
    },
    async listCommits(args) {
      const repo = resolveRepo(args);
      const raw = await client.listCommitsRaw(repo.owner, repo.name, args?.range?.since);
      return { items: raw.map(normalizeCommit) };
    },
    async listPullRequests(args) {
      const repo = resolveRepo(args);
      return { items: await collectPulls(repo.owner, repo.name) };
    },
    async listReviews(args) {
      const repo = resolveRepo(args);
      return { items: await collectReviews(repo.owner, repo.name) };
    },
  };
}

export function activate(ctx) {
  const token = ctx.secret('github_token');
  const authenticated = typeof token === 'string' && token.length > 0;
  const transport = selectTransport('github');
  const provider = createProvider({ transport, token, baseUrl: 'https://api.github.com' });

  ctx.onServiceInvoke(async (method, args) => {
    const meta = { threadId: ctx.threadId, authenticated };
    switch (method) {
      case 'id':
        return { value: provider.id(), ...meta };
      case 'capabilities':
        return { value: provider.capabilities(), ...meta };
      case 'listRepositories':
        return { ...(await provider.listRepositories()), ...meta };
      case 'listCommits':
        return { ...(await provider.listCommits(args)), ...meta };
      case 'listPullRequests':
        return { ...(await provider.listPullRequests(args)), ...meta };
      case 'listReviews':
        return { ...(await provider.listReviews(args)), ...meta };
      default:
        throw new Error(`unknown forge method ${method}`);
    }
  });
}
