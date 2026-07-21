// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Pure normalization: RECORDED GitLab REST (v4) JSON -> the SAME frozen
// `forge.provider@1` model the `github` provider emits. GitLab uses different raw
// field names (`iid`, `web_url`, `author.username`, system notes for reviews),
// yet the normalized shape is identical — that collapse is the whole point of the
// normalization seam.

/** GitLab has no explicit bot flag on users; infer from a `[bot]`/`_bot` login. */
function userKind(login) {
  if (typeof login === 'string' && (login.endsWith('[bot]') || /(^|[-_])bot$/.test(login)))
    return 'bot';
  return 'human';
}

function userRefFromUsername(username, displayName) {
  const ref = { login: username, kind: userKind(username) };
  if (displayName) ref.displayName = displayName;
  return ref;
}

/** GitLab commits carry `author_name` + `author_email` but no account login. */
function commitAuthor(raw) {
  const login = raw.author_email ?? raw.author_name ?? 'unknown';
  const ref = { login, kind: userKind(raw.author_name ?? '') };
  if (raw.author_name) ref.displayName = raw.author_name;
  return ref;
}

export function normalizeRepo(raw) {
  const owner = raw.namespace?.path ?? raw.path_with_namespace?.split('/')[0];
  const name = raw.path ?? raw.path_with_namespace?.split('/').slice(1).join('/');
  const ref = { provider: 'gitlab', owner, name };
  if (raw.id != null) ref.id = String(raw.id);
  return ref;
}

export function normalizeCommit(raw) {
  const committedAt = raw.created_at;
  return {
    sha: raw.id,
    author: commitAuthor(raw),
    committedAt,
    // Listed off the default branch ⇒ landed on it.
    mergedAt: committedAt,
  };
}

const APPROVAL_NOTE = 'approved this merge request';
const REQUEST_NOTE_PREFIX = 'requested review from';

function firstApprovalNote(notes) {
  return notes
    .filter(n => n.system && typeof n.body === 'string' && n.body.startsWith(APPROVAL_NOTE))
    .sort((a, b) => String(a.created_at).localeCompare(String(b.created_at)))[0];
}

function firstRequestNote(notes) {
  return notes
    .filter(n => n.system && typeof n.body === 'string' && n.body.startsWith(REQUEST_NOTE_PREFIX))
    .sort((a, b) => String(a.created_at).localeCompare(String(b.created_at)))[0];
}

/** Reviews are reconstructed from GitLab "approved this merge request" system notes. */
export function normalizeReviews(iid, notes) {
  return notes
    .filter(n => n.system && typeof n.body === 'string' && n.body.startsWith(APPROVAL_NOTE))
    .map(n => ({
      prNumber: iid,
      reviewer: userRefFromUsername(n.author?.username, n.author?.name),
      decision: 'approved',
      submittedAt: n.created_at,
    }));
}

/**
 * GitLab webhook timestamps are `"YYYY-MM-DD HH:MM:SS UTC"` (space-separated, not
 * ISO-8601 like the REST API). Normalize both to the frozen model's UTC ISO-8601.
 */
function toIso(ts) {
  if (typeof ts !== 'string') return ts;
  // GitLab webhook format "YYYY-MM-DD HH:MM:SS UTC" — convert to UTC ISO-8601.
  // (Checked BEFORE any ISO fast-path: the trailing " UTC" contains a "T".)
  const m = ts.match(/^(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}:\d{2})(?: UTC)?$/);
  return m ? `${m[1]}T${m[2]}Z` : ts; // otherwise assume already ISO-8601
}

/** Normalize an MR joined with its notes (for review-request + first-review timing). */
export function normalizeMergeRequest(raw, notes = []) {
  const state = raw.state === 'merged' ? 'merged' : raw.state === 'closed' ? 'closed' : 'open';
  const approval = firstApprovalNote(notes);
  const mr = {
    number: raw.iid,
    title: raw.title,
    url: raw.web_url,
    author: userRefFromUsername(raw.author?.username, raw.author?.name),
    state,
    createdAt: raw.created_at,
    updatedAt: raw.updated_at,
    reviewDecision: approval ? 'approved' : 'pending',
    requestedReviewers: (raw.reviewers ?? []).map(u => userRefFromUsername(u.username, u.name)),
  };
  if (raw.merged_at) mr.mergedAt = raw.merged_at;
  if (raw.merged_by) mr.mergedBy = userRefFromUsername(raw.merged_by.username, raw.merged_by.name);
  if (raw.closed_at) mr.closedAt = raw.closed_at;
  const request = firstRequestNote(notes);
  if (request) mr.reviewRequestedAt = request.created_at;
  if (approval) mr.firstReviewAt = approval.created_at;
  return mr;
}

/** Map a GitLab MR `object_attributes.state` (+ action) to the frozen PrState. */
function mrState(state, action) {
  if (state === 'merged' || action === 'merge') return 'merged';
  if (state === 'closed' || action === 'close') return 'closed';
  return 'open';
}

/** A full normalized PullRequest from a Merge Request Hook's `object_attributes`. */
function pullRequestFromHook(payload) {
  const oa = payload.object_attributes ?? {};
  const pr = {
    number: oa.iid,
    title: oa.title,
    url: oa.url,
    author: userRefFromUsername(payload.user?.username, payload.user?.name),
    state: mrState(oa.state, oa.action),
    createdAt: toIso(oa.created_at),
    updatedAt: toIso(oa.updated_at),
    reviewDecision: 'pending',
    requestedReviewers: (payload.reviewers ?? []).map(u => userRefFromUsername(u.username, u.name)),
  };
  return pr;
}

/** Reviewers added by an `update` action (`changes.reviewers.current` − `previous`). */
function addedReviewers(payload) {
  const change = payload.changes?.reviewers;
  if (!change) return [];
  const before = new Set((change.previous ?? []).map(u => u.username));
  return (change.current ?? []).filter(u => !before.has(u.username));
}

/**
 * Normalize a RECORDED GitLab **webhook** payload (F3 Round 2) into the SAME frozen
 * `forge.provider@1` `ForgeEvent`s the `github` provider emits — from GitLab's very
 * different webhook shapes (`object_kind`, `object_attributes`, `X-Gitlab-Event`).
 * Pure — no I/O, no token. Returns the payload's `repo` (from `project`, for
 * subscription matching) plus the emitted events:
 *
 *   - **Merge Request Hook** (`object_kind: "merge_request"`):
 *       `open`/`reopen` → `pr.opened` (full normalized PullRequest);
 *       `merge`         → `pr.merged` (with the merge actor);
 *       `close`         → `pr.closed`;
 *       `update` with a reviewers change → `pr.review_requested` (per added reviewer);
 *       `approved`      → `pr.review_submitted` (decision `approved`).
 *   - **Note Hook** (`object_kind: "note"`) on a MergeRequest → `pr.review_submitted`
 *       (decision `commented`).
 *
 * An event GitLab sends that we do not model (e.g. a Push Hook) yields an empty
 * `events` list — the payload is dropped, not an error.
 */
export function normalizeWebhookEvent(eventType, payload) {
  const repo = payload?.project ? normalizeRepo(payload.project) : undefined;
  const events = [];
  const kind = payload?.object_kind;

  if (eventType === 'Merge Request Hook' || kind === 'merge_request') {
    const oa = payload.object_attributes ?? {};
    const iid = oa.iid;
    switch (oa.action) {
      case 'open':
      case 'reopen':
        events.push({ kind: 'pr.opened', pr: pullRequestFromHook(payload) });
        break;
      case 'merge':
        events.push({
          kind: 'pr.merged',
          prNumber: iid,
          at: toIso(oa.updated_at),
          mergedBy: userRefFromUsername(payload.user?.username, payload.user?.name),
        });
        break;
      case 'close':
        events.push({ kind: 'pr.closed', prNumber: iid, at: toIso(oa.updated_at) });
        break;
      case 'update':
        for (const u of addedReviewers(payload)) {
          events.push({
            kind: 'pr.review_requested',
            prNumber: iid,
            reviewer: userRefFromUsername(u.username, u.name),
            at: toIso(oa.updated_at),
          });
        }
        break;
      case 'approved':
        events.push({
          kind: 'pr.review_submitted',
          review: {
            prNumber: iid,
            reviewer: userRefFromUsername(payload.user?.username, payload.user?.name),
            decision: 'approved',
            submittedAt: toIso(oa.updated_at),
          },
        });
        break;
      default:
        break;
    }
  } else if (eventType === 'Note Hook' || kind === 'note') {
    const oa = payload.object_attributes ?? {};
    if (oa.noteable_type === 'MergeRequest') {
      events.push({
        kind: 'pr.review_submitted',
        review: {
          prNumber: payload.merge_request?.iid,
          reviewer: userRefFromUsername(payload.user?.username, payload.user?.name),
          decision: 'commented',
          submittedAt: toIso(oa.created_at),
        },
      });
    }
  }
  return { repo, events };
}
