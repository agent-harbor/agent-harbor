// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The **real** `github-actions` CI provider (X9c), implementing `ci.provider@1`.
// Makes genuine GitHub Actions REST calls through the injectable transport (owns
// the `github_token` secret): workflow runs + jobs with durations, current status
// per workflow, and the `.ah/metrics` custom-metrics scheme — which it ingests by
// downloading the run's artifact ZIP and parsing every `.ah/metrics/*.jsonl` file
// inside. Production hits `api.github.com`; tests replay recorded responses
// (JSON + a real zip artifact, base64-encoded) with no network.

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createActionsClient } from './client.mjs';
import { selectTransport } from './http.mjs';
import {
  currentStatusFromRuns,
  normalizeJob,
  normalizeRun,
  normalizeWebhookEvent,
  parseMetricsJsonl,
} from './normalize.mjs';
import { unzip } from './zip.mjs';

const CAPABILITIES = { jobTiming: true, customMetrics: true, events: true, perProject: true };
const METRICS_ARTIFACT = 'ah-metrics';

function parseRepoSpec(spec) {
  const [owner, name] = String(spec).split('/');
  return { provider: 'github', owner, name };
}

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

export function createProvider({ transport, token, baseUrl, defaultRepo }) {
  const client = createActionsClient({ transport, token, baseUrl });
  const fallback = typeof defaultRepo === 'string' ? parseRepoSpec(defaultRepo) : defaultRepo;

  // F3: live subscriptions. Each `subscribe(repo, sink)` records a `(repo, sink)`
  // binding; a delivered webhook is normalized into CiEvents and fanned to matches.
  const subscriptions = [];

  function resolveRepo(args) {
    const repo = args?.repo ?? fallback;
    if (!repo || !repo.owner || !repo.name)
      throw new Error('github-actions: no repo and no default');
    return repo;
  }

  async function allRuns(repo) {
    const raw = await client.listRunsRaw(repo.owner, repo.name);
    return raw.map(r => ({ raw: r, run: normalizeRun(r, repo) }));
  }

  return {
    id: () => 'github-actions',
    capabilities: () => CAPABILITIES,
    supportsRepo: repo => !repo || repo.provider === undefined || repo.provider === 'github',

    async currentStatus(args) {
      const repo = resolveRepo(args);
      const runs = (await allRuns(repo)).map(x => x.run);
      return { items: currentStatusFromRuns(runs, args?.ref) };
    },

    async listRuns(args) {
      const repo = resolveRepo(args);
      const runs = await allRuns(repo);
      return { items: runs.map(x => x.run) };
    },

    async listJobs(args) {
      const repo = resolveRepo(args);
      const runs = await allRuns(repo);
      const wanted =
        args?.runId !== undefined ? runs.filter(x => x.run.id === String(args.runId)) : runs;
      const out = [];
      for (const { raw, run } of wanted) {
        const rawJobs = await client.listJobsRaw(repo.owner, repo.name, raw.id);
        for (const j of rawJobs) out.push(normalizeJob(j, raw.id, run.project));
      }
      return { items: out };
    },

    async fetchMetrics(args) {
      const repo = resolveRepo(args);
      const runs = await allRuns(repo);
      const wanted =
        args?.run?.id !== undefined ? runs.filter(x => x.run.id === String(args.run.id)) : runs;
      const out = [];
      for (const { raw } of wanted) {
        const artifacts = await client.listArtifactsRaw(repo.owner, repo.name, raw.id);
        for (const art of artifacts) {
          if (art.name !== METRICS_ARTIFACT || !art.archive_download_url) continue;
          const zipBytes = await client.downloadArtifact(art.archive_download_url);
          const files = unzip(zipBytes);
          for (const [path, buf] of Object.entries(files)) {
            if (!path.endsWith('.jsonl')) continue;
            for (const rec of parseMetricsJsonl(buf.toString('utf8'))) out.push(rec);
          }
        }
      }
      return { items: out };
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
     * Deliver a verified inbound GitHub Actions webhook: normalize it into CiEvents
     * and emit each to every subscription whose repo matches. Returns the number of
     * (event → sink) deliveries. No sink match ⇒ no-op.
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

function readDefaultRepo() {
  try {
    const manifest = JSON.parse(
      readFileSync(fileURLToPath(new URL('./ah-plugin.json', import.meta.url)), 'utf8'),
    );
    return manifest?.config?.defaultRepo;
  } catch {
    return undefined;
  }
}

export function activate(ctx) {
  const token = ctx.secret('github_token');
  const authenticated = typeof token === 'string' && token.length > 0;
  const transport = selectTransport('github-actions');
  const provider = createProvider({
    transport,
    token,
    baseUrl: 'https://api.github.com',
    defaultRepo: readDefaultRepo(),
  });

  ctx.onServiceInvoke(async (method, args) => {
    const meta = { threadId: ctx.threadId, authenticated };
    switch (method) {
      case 'id':
        return { value: provider.id(), ...meta };
      case 'capabilities':
        return { value: provider.capabilities(), ...meta };
      case 'currentStatus':
        return { ...(await provider.currentStatus(args)), ...meta };
      case 'listRuns':
        return { ...(await provider.listRuns(args)), ...meta };
      case 'listJobs':
        return { ...(await provider.listJobs(args)), ...meta };
      case 'fetchMetrics':
        return { ...(await provider.fetchMetrics(args)), ...meta };
      default:
        throw new Error(`unknown ci method ${method}`);
    }
  });

  // F3: register the live-event seam. `onSubscribe` binds a consumer's sink to a
  // repo; `onWebhook` feeds a verified inbound payload through CI normalization and
  // emits to the matching sinks — all in THIS provider worker.
  if (typeof ctx.onSubscribe === 'function') {
    ctx.onSubscribe((repo, sink) => provider.subscribe(repo, sink));
  }
  if (typeof ctx.onWebhook === 'function') {
    ctx.onWebhook((eventType, payload) => provider.deliverWebhook(eventType, payload));
  }
}
