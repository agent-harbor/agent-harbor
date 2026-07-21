// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Pure normalization: RECORDED GitHub Actions JSON + a `.ah/metrics` artifact ->
// the frozen `ci.provider@1` model (CiStatus / CiRun / CiJob / MetricRecord).

/** Map a GitHub Actions (status, conclusion) pair to the frozen CiConclusion. */
export function mapConclusion(status, conclusion) {
  if (status && status !== 'completed') {
    return status === 'queued' || status === 'waiting' || status === 'pending'
      ? 'queued'
      : 'running';
  }
  switch (conclusion) {
    case 'success':
      return 'success';
    case 'failure':
    case 'startup_failure':
      return 'failure';
    case 'cancelled':
      return 'cancelled';
    case 'timed_out':
      return 'timed_out';
    case 'neutral':
    case 'skipped':
    case 'success_with_warnings':
      return 'success';
    default:
      return 'failure';
  }
}

function durationMs(startIso, endIso) {
  if (!startIso || !endIso) return undefined;
  const d = Date.parse(endIso) - Date.parse(startIso);
  return Number.isFinite(d) && d >= 0 ? d : undefined;
}

/** Normalize a GitHub Actions webhook `repository` object to the frozen RepoRef. */
export function normalizeRepo(raw) {
  const owner = raw.owner?.login ?? raw.full_name?.split('/')[0];
  const ref = { provider: 'github', owner, name: raw.name };
  if (raw.id != null) ref.id = String(raw.id);
  return ref;
}

export function normalizeRun(raw, repo) {
  const startedAt = raw.run_started_at ?? raw.created_at;
  const completedAt = raw.status === 'completed' ? raw.updated_at : undefined;
  const run = {
    id: String(raw.id),
    url: raw.html_url,
    repo,
    ref: raw.head_branch ?? raw.head_sha,
    project: raw.name,
    conclusion: mapConclusion(raw.status, raw.conclusion),
    startedAt,
  };
  if (raw.head_sha) run.commitSha = raw.head_sha;
  if (completedAt) {
    run.completedAt = completedAt;
    const d = durationMs(startedAt, completedAt);
    if (d !== undefined) run.durationMs = d;
  }
  return run;
}

export function normalizeJob(raw, runId, project) {
  const job = {
    runId: String(runId),
    name: raw.name,
    conclusion: mapConclusion(raw.status, raw.conclusion),
    startedAt: raw.started_at,
  };
  if (project !== undefined) job.project = project;
  if (raw.completed_at) {
    job.completedAt = raw.completed_at;
    const d = durationMs(raw.started_at, raw.completed_at);
    if (d !== undefined) job.durationMs = d;
  }
  return job;
}

/** Latest run per project on a ref → the current CI status list. */
export function currentStatusFromRuns(runs, ref) {
  const byProject = new Map();
  for (const run of runs) {
    if (ref !== undefined && run.ref !== ref) continue;
    const cur = byProject.get(run.project);
    if (!cur || String(run.startedAt) >= String(cur.startedAt)) byProject.set(run.project, run);
  }
  const out = [];
  for (const run of byProject.values()) {
    out.push({
      repo: run.repo,
      ref: run.ref,
      project: run.project,
      conclusion: run.conclusion,
      updatedAt: run.completedAt ?? run.startedAt,
    });
  }
  out.sort((a, b) => String(a.project).localeCompare(String(b.project)));
  return out;
}

/**
 * Normalize a RECORDED GitHub Actions **webhook** payload (F3 Round 2) into frozen
 * `ci.provider@1` `CiEvent`s (see specs/Public/Forge-CI-Provider-Contracts.md
 * §Events). Pure — no I/O, no token. Delivered by GitHub with
 * `X-GitHub-Event: workflow_run` / `workflow_job`. Returns the payload's `repo`
 * (from `repository`, for subscription matching) plus the emitted events:
 *
 *   - `workflow_run` `completed`               → `run.completed` (final conclusion);
 *   - `workflow_run` `requested`/`in_progress` → `run.started` (queued/running);
 *   - `workflow_job` `completed`               → `job.completed` (with duration).
 *
 * Anything else (a non-completed job, an unmodeled event) yields an empty `events`
 * list — the payload is dropped, not an error. Reuses the SAME `normalizeRun` /
 * `normalizeJob` that pin the REST golden, so push and pull emit the identical shape.
 */
export function normalizeWebhookEvent(eventType, payload) {
  const repo = payload?.repository ? normalizeRepo(payload.repository) : undefined;
  const events = [];
  if (eventType === 'workflow_run' || payload?.workflow_run) {
    const wr = payload.workflow_run ?? {};
    const run = normalizeRun(wr, repo);
    if (payload.action === 'completed') events.push({ kind: 'run.completed', run });
    else if (payload.action === 'requested' || payload.action === 'in_progress')
      events.push({ kind: 'run.started', run });
  } else if (eventType === 'workflow_job' || payload?.workflow_job) {
    const wj = payload.workflow_job ?? {};
    if (payload.action === 'completed') {
      events.push({ kind: 'job.completed', job: normalizeJob(wj, wj.run_id, wj.workflow_name) });
    }
  }
  return { repo, events };
}

/** Parse one `.ah/metrics/*.jsonl` blob into validated MetricRecords. */
export function parseMetricsJsonl(text) {
  const out = [];
  for (const line of text.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let rec;
    try {
      rec = JSON.parse(trimmed);
    } catch {
      continue;
    }
    if (typeof rec.metric !== 'string' || typeof rec.value !== 'number') continue;
    const record = { metric: rec.metric, value: rec.value };
    if (rec.unit !== undefined) record.unit = rec.unit;
    if (rec.file !== undefined) record.file = rec.file;
    if (rec.labels !== undefined) record.labels = rec.labels;
    if (rec.ts !== undefined) record.ts = rec.ts;
    out.push(record);
  }
  return out;
}
