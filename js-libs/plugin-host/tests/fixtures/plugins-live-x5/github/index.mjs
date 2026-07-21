// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `github` forge provider (X5). Owns its token + normalizes its RECORDED API
// response (no live network) into the common `forge.provider` model. Runs in its
// own worker thread; answers brokered service/invoke calls with normalized data
// and its own worker threadId (the proof the answer was produced by a real,
// separate worker over the wire).

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { threadId } from 'node:worker_threads';

const raw = JSON.parse(
  readFileSync(fileURLToPath(new URL('./github_api.json', import.meta.url)), 'utf8'),
);

const kind = u => (u && u.type === 'bot' ? 'bot' : 'human');

function commits() {
  return (raw.commits ?? []).map(c => ({
    sha: c.sha,
    author: { login: c.author.login, kind: kind(c.author) },
    committedAt: c.committed_at,
    mergedAt: c.merged_at,
  }));
}
function pullRequests() {
  return (raw.pullRequests ?? []).map(p => ({
    number: p.number,
    title: p.title,
    url: p.html_url,
    author: { login: p.user.login, kind: kind(p.user) },
    state: p.merged_at ? 'merged' : p.state === 'closed' ? 'closed' : 'open',
    mergedAt: p.merged_at,
    reviewRequestedAt: p.review_requested_at,
    firstReviewAt: p.first_review_at,
  }));
}
function reviews() {
  return (raw.reviews ?? []).map(r => ({
    prNumber: r.pull_number,
    reviewer: { login: r.user.login, kind: kind(r.user) },
    decision: r.state === 'APPROVED' ? 'approved' : 'commented',
    submittedAt: r.submitted_at,
  }));
}

export function activate(ctx) {
  const token = ctx.secret('forge_token');
  const authenticated = typeof token === 'string' && token.length > 0;
  ctx.onServiceInvoke((method, _args) => {
    const meta = { threadId: ctx.threadId, authenticated };
    switch (method) {
      case 'listRepositories':
        return { items: raw.repos ?? [], ...meta };
      case 'listCommits':
        return { items: commits(), ...meta };
      case 'listPullRequests':
        return { items: pullRequests(), ...meta };
      case 'listReviews':
        return { items: reviews(), ...meta };
      default:
        throw new Error(`unknown forge method ${method}`);
    }
  });
}

// Silence unused-import lint in environments that check it; threadId is read via
// ctx.threadId above but re-exported here for parity with the contract.
export const providerThreadId = threadId;
