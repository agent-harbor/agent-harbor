// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `ci-x` CI provider (X5). Normalizes recorded run/job status + durations and
// serves the `.ah/metrics/*.jsonl` custom-metrics artifact (per-file records) via
// fetchMetrics. Owns its own token; runs in its own worker thread.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const raw = JSON.parse(
  readFileSync(fileURLToPath(new URL('./cix_runs.json', import.meta.url)), 'utf8'),
);
const metricsText = readFileSync(
  fileURLToPath(new URL('./ah_metrics.jsonl', import.meta.url)),
  'utf8',
);

const conclusion = s =>
  s === 'success' || s === 'passed'
    ? 'success'
    : s === 'failed' || s === 'failure'
      ? 'failure'
      : s === 'running'
        ? 'running'
        : 'queued';

function runs() {
  return (raw.runs ?? []).map(r => ({
    id: r.id,
    project: r.pipeline,
    commitSha: r.sha,
    conclusion: conclusion(r.status),
    startedAt: r.started_at,
    durationMs: r.duration_ms,
  }));
}
function jobs() {
  const out = [];
  for (const r of raw.runs ?? []) {
    for (const j of r.jobs ?? []) {
      out.push({
        runId: r.id,
        name: j.name,
        project: r.pipeline,
        conclusion: conclusion(j.status),
        durationMs: j.duration_ms,
      });
    }
  }
  return out;
}
function metrics() {
  return metricsText
    .split('\n')
    .map(l => l.trim())
    .filter(l => l.length > 0)
    .map(l => JSON.parse(l));
}

export function activate(ctx) {
  ctx.onServiceInvoke((method, _args) => {
    const meta = { threadId: ctx.threadId };
    switch (method) {
      case 'listRepositories':
        return { items: [], ...meta };
      case 'listRuns':
        return { items: runs(), ...meta };
      case 'listJobs':
        return { items: jobs(), ...meta };
      case 'fetchMetrics':
        return { items: metrics(), ...meta };
      default:
        throw new Error(`unknown ci method ${method}`);
    }
  });
}
