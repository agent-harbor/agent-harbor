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
