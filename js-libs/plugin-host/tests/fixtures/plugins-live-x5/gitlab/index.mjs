// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `gitlab` forge provider (X5). Its recorded API response uses DIFFERENT raw
// field names than github (author_username, mergeRequests, iid, approvals) —
// proving the normalization seam: two forges collapse to the SAME common model,
// so the aggregator needs no per-forge code.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const raw = JSON.parse(
  readFileSync(fileURLToPath(new URL('./gitlab_api.json', import.meta.url)), 'utf8'),
);

function commits() {
  return (raw.commits ?? []).map(c => ({
    sha: c.id,
    author: { login: c.author_username, kind: c.author_kind === 'bot' ? 'bot' : 'human' },
    committedAt: c.created_at,
    mergedAt: c.merged_at,
  }));
}
function pullRequests() {
  return (raw.mergeRequests ?? []).map(p => ({
    number: p.iid,
    title: p.title,
    url: p.web_url,
    author: { login: p.author.username, kind: p.author.kind === 'bot' ? 'bot' : 'human' },
    state: p.state === 'merged' ? 'merged' : p.state === 'closed' ? 'closed' : 'open',
    mergedAt: p.merged_at,
    reviewRequestedAt: p.review_requested_at,
    firstReviewAt: p.first_review_at,
  }));
}
function reviews() {
  return (raw.approvals ?? []).map(r => ({
    prNumber: r.merge_request_iid,
    reviewer: { login: r.user.username, kind: r.user.kind === 'bot' ? 'bot' : 'human' },
    decision: r.decision === 'approved' ? 'approved' : 'commented',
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
