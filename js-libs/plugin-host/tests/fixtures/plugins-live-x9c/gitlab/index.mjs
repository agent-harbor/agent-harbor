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
} from './normalize.mjs';

const CAPABILITIES = {
  reviews: true,
  reviewRequests: true,
  events: false,
  mergedBy: true,
  lineStats: false,
};

function resolveRepo(args) {
  const repo = args?.repo;
  if (!repo || repo.id === undefined) {
    if (!repo || !repo.name) throw new Error('gitlab: method requires args.repo with a project id');
  }
  return repo;
}

export function createProvider({ transport, token, baseUrl }) {
  const client = createGitlabClient({ transport, token, baseUrl });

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
}
