// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The **real** `gitlab` forge provider (X9c). Makes genuine GitLab REST (v4)
// calls through the injectable transport, owns the `gitlab_token` secret,
// authenticates, follows `X-Next-Page` pagination and respects `429`/`Retry-After`,
// and normalizes into the SAME frozen `forge.provider@1` model as `github`. In
// production the transport is real `fetch` against the configured GitLab base URL;
// in tests it replays recorded responses (no network).

import { createGitlabClient } from './client.mjs';
import { selectTransport } from './http.mjs';
import {
  normalizeCommit,
  normalizeMergeRequest,
  normalizeRepo,
  normalizeReviews,
  normalizeWebhookEvent,
} from './normalize.mjs';

const CAPABILITIES = {
  reviews: true,
  reviewRequests: true,
  events: true, // F3 Round 2: LIVE webhook-driven subscription (Merge Request / Note Hook)
  mergedBy: true,
  lineStats: false,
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
  if (!repo || repo.id === undefined) {
    if (!repo || !repo.name) throw new Error('gitlab: method requires args.repo with a project id');
  }
  return repo;
}

export function createProvider({ transport, token, baseUrl }) {
  const client = createGitlabClient({ transport, token, baseUrl });

  // F3: live subscriptions. Each `subscribe(repo, sink)` records a `(repo, sink)`
  // binding; a delivered webhook is normalized and fanned to the matching sinks.
  const subscriptions = [];

  async function collectMergeRequests(projectId) {
    const rawMrs = await client.listMergeRequestsRaw(projectId);
    const out = [];
    for (const raw of rawMrs) {
      const notes = await client.listMrNotesRaw(projectId, raw.iid);
      out.push(normalizeMergeRequest(raw, notes));
    }
    return out;
  }

  async function collectReviews(projectId) {
    const rawMrs = await client.listMergeRequestsRaw(projectId);
    const out = [];
    for (const raw of rawMrs) {
      const notes = await client.listMrNotesRaw(projectId, raw.iid);
      for (const r of normalizeReviews(raw.iid, notes)) out.push(r);
    }
    return out;
  }

  return {
    id: () => 'gitlab',
    capabilities: () => CAPABILITIES,
    supportsRepo: repo => !repo || repo.provider === undefined || repo.provider === 'gitlab',

    async listRepositories() {
      const raw = await client.listProjectsRaw();
      return { items: raw.map(normalizeRepo) };
    },
    async listCommits(args) {
      const repo = resolveRepo(args);
      const raw = await client.listCommitsRaw(repo.id, args?.range?.since);
      return { items: raw.map(normalizeCommit) };
    },
    async listPullRequests(args) {
      const repo = resolveRepo(args);
      return { items: await collectMergeRequests(repo.id) };
    },
    async listReviews(args) {
      const repo = resolveRepo(args);
      return { items: await collectReviews(repo.id) };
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
     * Deliver a verified inbound GitLab webhook: normalize it into ForgeEvents and
     * emit each to every subscription whose repo matches the payload's repo. Returns
     * the number of (event → sink) deliveries. No sink match ⇒ no-op.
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
  const token = ctx.secret('gitlab_token');
  const authenticated = typeof token === 'string' && token.length > 0;
  const transport = selectTransport('gitlab');
  const provider = createProvider({ transport, token, baseUrl: 'https://gitlab.com/api/v4' });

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
