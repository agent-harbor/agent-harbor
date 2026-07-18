// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A BRAND-NEW `gitea` forge provider (X5). It is a wholly separate package with
// its own recorded fixture + its own normalization (yet another distinct raw
// shape: index/poster/verdict). Installing it must surface its repos in
// repo-stats with ZERO change to the aggregator — the point of the worked example.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const raw = JSON.parse(
  readFileSync(fileURLToPath(new URL('./gitea_api.json', import.meta.url)), 'utf8'),
);

export function activate(ctx) {
  const token = ctx.secret('forge_token');
  const authenticated = typeof token === 'string' && token.length > 0;
  ctx.onServiceInvoke((method, _args) => {
    const meta = { threadId: ctx.threadId, authenticated };
    switch (method) {
      case 'listRepositories':
        return { items: raw.repos ?? [], ...meta };
      case 'listCommits':
        return {
          items: (raw.commits ?? []).map(c => ({
            sha: c.sha,
            author: { login: c.author.login, kind: c.author.kind },
            committedAt: c.created,
            mergedAt: c.landed,
          })),
          ...meta,
        };
      case 'listPullRequests':
        return {
          items: (raw.prs ?? []).map(p => ({
            number: p.index,
            title: p.title,
            url: p.url,
            author: { login: p.poster.login, kind: p.poster.kind },
            state: p.merged ? 'merged' : 'open',
            mergedAt: p.merged_at,
            reviewRequestedAt: p.review_requested_at,
            firstReviewAt: p.first_review_at,
          })),
          ...meta,
        };
      case 'listReviews':
        return {
          items: (raw.reviews ?? []).map(r => ({
            prNumber: r.pr,
            reviewer: { login: r.user.login, kind: r.user.kind },
            decision: r.verdict,
            submittedAt: r.at,
          })),
          ...meta,
        };
      default:
        throw new Error(`unknown forge method ${method}`);
    }
  });
}
