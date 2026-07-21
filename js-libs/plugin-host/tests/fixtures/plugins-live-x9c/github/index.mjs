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
  normalizeWebhookEvent,
} from './normalize.mjs';

const CAPABILITIES = {
  reviews: true,
  reviewRequests: true,
  events: true, // F3: LIVE webhook-driven subscription (pull_request / pull_request_review)
  mergedBy: true,
  lineStats: false, // /commits list omits per-commit additions/deletions
};

/** Whether a subscribed `repo` matches an event's `repo` (owner + name; provider if set). */
function repoMatches(sub, evRepo) {
  if (!sub || !evRepo) return false;
  if (
    sub.provider !== undefined &&
    evRepo.provider !== undefined &&
    sub.provider !== evRepo.provider
  )
    return false;
  return sub.owner === evRepo.owner && sub.name === evRepo.name;
}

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

  // F3: live subscriptions. Each `subscribe(repo, sink)` records a `(repo, sink)`
  // binding; a delivered webhook is normalized and fanned to the sinks whose repo
  // matches. This is the provider-owned realization of the contract's
  // `subscribe?(repo, sink): Unsubscribe`.
  const subscriptions = [];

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

    // --- F3: live events ---
    subscribe(repo, sink) {
      const entry = { repo, sink };
      subscriptions.push(entry);
      return () => {
        const i = subscriptions.indexOf(entry);
        if (i >= 0) subscriptions.splice(i, 1);
      };
    },
    /**
     * Deliver a verified inbound webhook: normalize it into ForgeEvents and emit
     * each to every subscription whose repo matches the payload's repo. Returns the
     * number of (event → sink) deliveries (for tests). No sink match ⇒ no-op.
     */
    deliverWebhook(eventType, payload) {
      const { repo, events } = normalizeWebhookEvent(eventType, payload);
      let delivered = 0;
      for (const ev of events) {
        for (const s of subscriptions) {
          if (repoMatches(s.repo, repo)) {
            s.sink(ev);
            delivered += 1;
          }
        }
      }
      return delivered;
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

  // F3: register the live-event seam. `onSubscribe` binds a consumer's sink to a
  // repo; `onWebhook` feeds a verified inbound payload through normalization and
  // emits to the matching sinks — all in THIS provider worker.
  if (typeof ctx.onSubscribe === 'function') {
    ctx.onSubscribe((repo, sink) => provider.subscribe(repo, sink));
  }
  if (typeof ctx.onWebhook === 'function') {
    ctx.onWebhook((eventType, payload) => provider.deliverWebhook(eventType, payload));
  }
}
