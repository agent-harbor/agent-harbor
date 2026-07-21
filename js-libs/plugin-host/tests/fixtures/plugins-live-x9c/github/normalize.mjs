// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Pure normalization: RECORDED GitHub REST JSON -> the frozen `forge.provider@1`
// common model (see specs/Public/Forge-CI-Provider-Contracts.md). No I/O, no
// token — this is the seam a T1 producer-golden test pins. `github` and `gitlab`
// emit the IDENTICAL shape from different raw field names, which is what lets the
// `repo-stats` aggregator stay platform-agnostic.

/** GitHub marks automation with `type: "Bot"` and/or a `[bot]` login suffix. */
function userKind(acct) {
  if (!acct) return 'human';
  if (acct.type === 'Bot') return 'bot';
  if (typeof acct.login === 'string' && acct.login.endsWith('[bot]')) return 'bot';
  return 'human';
}

function userRef(acct, displayName) {
  const login = acct?.login ?? displayName ?? 'unknown';
  const ref = { login, kind: userKind(acct) };
  if (displayName) ref.displayName = displayName;
  if (acct && acct.id != null) ref.id = String(acct.id);
  return ref;
}

export function normalizeRepo(raw) {
  const owner = raw.owner?.login ?? raw.full_name?.split('/')[0];
  const ref = { provider: 'github', owner, name: raw.name };
  if (raw.id != null) ref.id = String(raw.id);
  return ref;
}

export function normalizeCommit(raw) {
  const gitAuthor = raw.commit?.author ?? {};
  const committedAt = gitAuthor.date;
  const commit = {
    sha: raw.sha,
    author: userRef(raw.author, gitAuthor.name),
    committedAt,
    // A commit returned by `/commits` is reachable on the default branch, i.e.
    // landed. The contract's `mergedAt` is exactly that "landed on default" mark.
    mergedAt: committedAt,
  };
  return commit;
}

/** The latest human review decision, else `'pending'`. */
function decisionFromReviews(reviews) {
  const human = reviews.filter(r => userKind(r.user) === 'human');
  const last = human[human.length - 1];
  if (!last) return 'pending';
  switch (last.state) {
    case 'APPROVED':
      return 'approved';
    case 'CHANGES_REQUESTED':
      return 'changes_requested';
    case 'COMMENTED':
      return 'commented';
    default:
      return 'pending';
  }
}

function firstHumanReviewAt(reviews) {
  const times = reviews
    .filter(r => userKind(r.user) === 'human' && r.submitted_at)
    .map(r => r.submitted_at)
    .sort();
  return times[0];
}

function firstReviewRequestAt(timeline) {
  const times = timeline
    .filter(e => e.event === 'review_requested' && e.created_at)
    .map(e => e.created_at)
    .sort();
  return times[0];
}

/**
 * Normalize a PR joined with its reviews (for decision + first review) and its
 * issue timeline (for the first review-request timestamp). `reviews`/`timeline`
 * default to empty so the shape degrades gracefully.
 */
export function normalizePullRequest(raw, reviews = [], timeline = []) {
  const state = raw.merged_at ? 'merged' : raw.state === 'closed' ? 'closed' : 'open';
  const pr = {
    number: raw.number,
    title: raw.title,
    url: raw.html_url,
    author: userRef(raw.user),
    state,
    createdAt: raw.created_at,
    updatedAt: raw.updated_at,
    reviewDecision: decisionFromReviews(reviews),
    requestedReviewers: (raw.requested_reviewers ?? []).map(u => userRef(u)),
  };
  if (raw.merged_at) pr.mergedAt = raw.merged_at;
  if (raw.merged_by) pr.mergedBy = userRef(raw.merged_by);
  if (raw.closed_at) pr.closedAt = raw.closed_at;
  const reqAt = firstReviewRequestAt(timeline);
  if (reqAt) pr.reviewRequestedAt = reqAt;
  const firstAt = firstHumanReviewAt(reviews);
  if (firstAt) pr.firstReviewAt = firstAt;
  return pr;
}

export function normalizeReviews(prNumber, reviews) {
  return reviews
    .filter(r => r.submitted_at)
    .map(r => ({
      prNumber,
      reviewer: userRef(r.user),
      decision:
        r.state === 'APPROVED'
          ? 'approved'
          : r.state === 'CHANGES_REQUESTED'
            ? 'changes_requested'
            : 'commented',
      submittedAt: r.submitted_at,
    }));
}

/** GitHub webhook review `state` is lower-cased; map it to the frozen decision. */
function reviewDecision(state) {
  switch (String(state ?? '').toUpperCase()) {
    case 'APPROVED':
      return 'approved';
    case 'CHANGES_REQUESTED':
      return 'changes_requested';
    default:
      return 'commented';
  }
}

/**
 * Normalize a RECORDED GitHub **webhook** payload (F3) into `forge.provider@1`
 * `ForgeEvent`s (see specs/Public/Forge-CI-Provider-Contracts.md §Events). Pure —
 * no I/O, no token — the seam a provider-golden test pins. Returns the payload's
 * `repo` (for subscription matching) plus the emitted events:
 *
 *   - `pull_request` opened/reopened → `pr.opened` (full normalized PullRequest);
 *   - `pull_request` closed + merged  → `pr.merged` (with the merge actor);
 *   - `pull_request` closed unmerged  → `pr.closed`;
 *   - `pull_request` review_requested → `pr.review_requested`;
 *   - `pull_request_review` submitted → `pr.review_submitted` (normalized Review).
 *
 * An event the provider does not model yields an empty `events` list (the payload
 * is dropped, not an error).
 */
export function normalizeWebhookEvent(eventType, payload) {
  const repo = payload?.repository ? normalizeRepo(payload.repository) : undefined;
  const events = [];
  if (eventType === 'pull_request') {
    const raw = payload.pull_request ?? {};
    switch (payload.action) {
      case 'opened':
      case 'reopened':
        events.push({ kind: 'pr.opened', pr: normalizePullRequest(raw) });
        break;
      case 'closed': {
        const prNumber = raw.number;
        if (raw.merged || raw.merged_at) {
          const ev = { kind: 'pr.merged', prNumber, at: raw.merged_at ?? raw.updated_at };
          if (raw.merged_by) ev.mergedBy = userRef(raw.merged_by);
          events.push(ev);
        } else {
          events.push({ kind: 'pr.closed', prNumber, at: raw.closed_at ?? raw.updated_at });
        }
        break;
      }
      case 'review_requested': {
        const reviewer = payload.requested_reviewer ?? payload.requested_team;
        events.push({
          kind: 'pr.review_requested',
          prNumber: raw.number,
          reviewer: userRef(reviewer),
          at: raw.updated_at,
        });
        break;
      }
      default:
        break;
    }
  } else if (eventType === 'pull_request_review' && payload.action === 'submitted') {
    const review = payload.review ?? {};
    events.push({
      kind: 'pr.review_submitted',
      review: {
        prNumber: payload.pull_request?.number,
        reviewer: userRef(review.user),
        decision: reviewDecision(review.state),
        submittedAt: review.submitted_at,
      },
    });
  }
  return { repo, events };
}
