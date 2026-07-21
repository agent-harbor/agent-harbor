// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X9c — the **real**, live-API-shaped forge/CI provider plugins.
 *
 * Unlike the X5 fixtures (which returned hardcoded normalized data), the `github`,
 * `gitlab`, and `github-actions` packages here are production code that makes real
 * REST calls through an injectable HTTP transport: they authenticate with their own
 * secret, follow pagination, respect rate limits, and normalize genuine GitHub /
 * GitLab / GitHub-Actions response JSON into the frozen `forge.provider@1` /
 * `ci.provider@1` model. These tests drive that exact production code path with a
 * **replay transport** over RECORDED responses — no live network — and prove:
 *
 *   - T1 producer golden: recorded API JSON → normalized golden model, including a
 *     MULTI-PAGE result (pagination), a rate-limit response (backoff/retry), and
 *     the human-vs-bot reviewer distinction; github + gitlab collapse to one shape.
 *   - CI: recorded runs/jobs + a real `.ah/metrics` ZIP artifact → normalized
 *     status/durations + per-file metric series.
 *   - T0 conformance: every normalized item validates against the frozen schema.
 *   - Auth: the token is sent in the `Authorization` header and never leaks into
 *     normalized output.
 *   - Composition: the UNCHANGED X5 `repo-stats` aggregator runs over these real
 *     providers, host-brokered across real worker threads, with the transport
 *     replaying recordings inside each worker (still no network).
 */

import { afterEach, describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { threadId as MAIN_THREAD } from 'node:worker_threads';
import _Ajv2020 from 'ajv/dist/2020.js';
import { replayTransport } from './fixtures/plugins-live-x9c/github/http.mjs';
import { createProvider as createGithub } from './fixtures/plugins-live-x9c/github/index.mjs';
import { normalizeWebhookEvent } from './fixtures/plugins-live-x9c/github/normalize.mjs';
import { normalizeWebhookEvent as normalizeGitlabWebhook } from './fixtures/plugins-live-x9c/gitlab/normalize.mjs';
import { normalizeWebhookEvent as normalizeCiWebhook } from './fixtures/plugins-live-x9c/github-actions/normalize.mjs';
import { createProvider as createGitlab } from './fixtures/plugins-live-x9c/gitlab/index.mjs';
import { createProvider as createCi } from './fixtures/plugins-live-x9c/github-actions/index.mjs';
import { CapabilityBroker } from '../src/capabilities.js';
import { LiveServiceHost, type ConsumerArtifacts } from '../src/live-services.js';

const Ajv2020 = _Ajv2020 as unknown as typeof _Ajv2020.default;

const X9C = fileURLToPath(new URL('./fixtures/plugins-live-x9c', import.meta.url));
const RECORDINGS = `${X9C}/recordings`;

function recordings(name: string): unknown[] {
  return JSON.parse(readFileSync(`${RECORDINGS}/${name}.json`, 'utf8'));
}
function golden(name: string): any {
  return JSON.parse(readFileSync(`${X9C}/goldens/${name}.json`, 'utf8'));
}

// ---- T0 schema validators (one per normalized type) ------------------------
const SCHEMA = JSON.parse(readFileSync(`${X9C}/forge-ci-model.schema.json`, 'utf8'));
function validatorFor(type: string) {
  const ajv = new Ajv2020({ allErrors: true, strict: false });
  const validate = ajv.compile({ $ref: `#/$defs/${type}`, $defs: SCHEMA.$defs });
  return (item: unknown): string[] => {
    const ok = validate(item) as boolean;
    return ok ? [] : (validate.errors ?? []).map(e => `${e.instancePath || '(root)'} ${e.message}`);
  };
}
function expectAllValid(type: string, items: unknown[]) {
  const check = validatorFor(type);
  for (const item of items) {
    const errors = check(item);
    expect(errors, `${type} ${JSON.stringify(item)}`).toEqual([]);
  }
}

// ---- Direct (worker-less) provider construction over the replay transport ---
function githubForge(token = 'ghp_secret_token') {
  const transport = replayTransport(recordings('github'));
  return {
    transport,
    provider: createGithub({ transport, token, baseUrl: 'https://api.github.com' }),
  };
}
function gitlabForge(token = 'glpat_secret_token') {
  const transport = replayTransport(recordings('gitlab'));
  return {
    transport,
    provider: createGitlab({ transport, token, baseUrl: 'https://gitlab.com/api/v4' }),
  };
}
function ciProvider(token = 'ghp_ci_secret_token') {
  const transport = replayTransport(recordings('github-actions'));
  return {
    transport,
    provider: createCi({
      transport,
      token,
      baseUrl: 'https://api.github.com',
      defaultRepo: 'acme/core',
    }),
  };
}

async function collectForge(provider: any) {
  const repos = (await provider.listRepositories()).items;
  const repo = repos[0];
  const commits = (await provider.listCommits({ repo })).items;
  const pullRequests = (await provider.listPullRequests({ repo })).items;
  const reviews = (await provider.listReviews({ repo })).items;
  return { repos, commits, pullRequests, reviews };
}

describe('X9c github forge provider (real client, recorded transport)', () => {
  it('normalizes recorded GitHub REST JSON to the golden model', async () => {
    const { provider } = githubForge();
    const model = await collectForge(provider);
    expect(model).toEqual(golden('github-forge'));
  });

  it('paginates commits across multiple pages (Link header) and backs off on a rate limit', async () => {
    const { transport, provider } = githubForge();
    const commits = (await provider.listCommits({ repo: { owner: 'acme', name: 'core' } })).items;

    // 3 commits came from TWO pages — proves Link-header pagination.
    expect(commits.map((c: any) => c.sha)).toEqual(['c0ffee1', 'c0ffee2', 'c0ffee3']);
    // page 1, page 2 (rate-limited 403), page 2 (retry 200) = 3 requests to /commits.
    const commitReqs = transport.requests.filter((r: any) => r.url.includes('/commits'));
    expect(commitReqs.length).toBe(3);
    // The 403 X-RateLimit-Remaining:0 triggered a real Retry-After backoff.
    expect(transport.sleeps.length).toBe(1);
    expect(transport.sleeps[0]).toBeGreaterThan(0);
  });

  it('distinguishes human vs bot reviewers and excludes bots from decisions', async () => {
    const { provider } = githubForge();
    const reviews = (await provider.listReviews({ repo: { owner: 'acme', name: 'core' } })).items;
    const carol = reviews.find((r: any) => r.reviewer.login === 'carol');
    const bot = reviews.find((r: any) => r.reviewer.login === 'dependabot[bot]');
    expect(carol.reviewer.kind).toBe('human');
    expect(bot.reviewer.kind).toBe('bot');
    // PR 101's review decision is the human's APPROVED, not the bot's COMMENTED.
    const prs = (await provider.listPullRequests({ repo: { owner: 'acme', name: 'core' } })).items;
    expect(prs.find((p: any) => p.number === 101).reviewDecision).toBe('approved');
    // PR 102: requested but no review yet → anchors the waiting series.
    const pr102 = prs.find((p: any) => p.number === 102);
    expect(pr102.reviewRequestedAt).toBeTruthy();
    expect(pr102.firstReviewAt).toBeUndefined();
  });

  it('sends the token in the Authorization header and never leaks it into output', async () => {
    const SECRET = 'ghp_super_secret_value';
    const { transport, provider } = githubForge(SECRET);
    const model = await collectForge(provider);
    // Every request authenticated with the owned token.
    expect(transport.requests.length).toBeGreaterThan(0);
    for (const req of transport.requests) {
      expect(req.headers.authorization).toBe(`Bearer ${SECRET}`);
    }
    // The token appears in NO normalized output.
    expect(JSON.stringify(model)).not.toContain(SECRET);
  });
});

describe('X9c gitlab forge provider (real client, recorded transport)', () => {
  it('normalizes recorded GitLab REST JSON to the golden model', async () => {
    const { provider } = gitlabForge();
    const model = await collectForge(provider);
    expect(model).toEqual(golden('gitlab-forge'));
  });

  it('paginates commits (X-Next-Page) and backs off on a 429', async () => {
    const { transport, provider } = gitlabForge();
    const model = await collectForge(provider);
    expect(model.commits.map((c: any) => c.sha)).toEqual(['g1', 'g2', 'g3']);
    // The 429 on the merge_requests list triggered a Retry-After backoff.
    expect(transport.sleeps.length).toBe(1);
    expect(transport.sleeps[0]).toBeGreaterThan(0);
  });

  it('sends the token in the Authorization header and never leaks it', async () => {
    const SECRET = 'glpat_super_secret_value';
    const { transport, provider } = gitlabForge(SECRET);
    const model = await collectForge(provider);
    for (const req of transport.requests) {
      expect(req.headers.authorization).toBe(`Bearer ${SECRET}`);
    }
    expect(JSON.stringify(model)).not.toContain(SECRET);
  });
});

describe('X9c: github + gitlab normalize to the IDENTICAL frozen shape', () => {
  it('both providers emit forge.provider@1-conformant items (T0)', async () => {
    const gh = await collectForge(githubForge().provider);
    const gl = await collectForge(gitlabForge().provider);
    for (const model of [gh, gl]) {
      expectAllValid('RepoRef', model.repos);
      expectAllValid('Commit', model.commits);
      expectAllValid('PullRequest', model.pullRequests);
      expectAllValid('Review', model.reviews);
    }
    // The consumer-visible key sets of the shared shape agree across forges.
    const requiredPrKeys = [
      'number',
      'title',
      'url',
      'author',
      'state',
      'createdAt',
      'updatedAt',
      'reviewDecision',
      'requestedReviewers',
    ];
    for (const model of [gh, gl]) {
      for (const pr of model.pullRequests) {
        for (const k of requiredPrKeys) expect(pr).toHaveProperty(k);
      }
    }
  });
});

describe('X9c github-actions CI provider (real client, recorded transport)', () => {
  it('normalizes recorded runs/jobs + a real .ah/metrics ZIP artifact to the golden', async () => {
    const { provider } = ciProvider();
    const status = (await provider.currentStatus({ ref: 'main' })).items;
    const runs = (await provider.listRuns({})).items;
    const jobs = (await provider.listJobs({})).items;
    const metrics = (await provider.fetchMetrics({})).items;
    expect({ status, runs, jobs, metrics }).toEqual(golden('ci'));
  });

  it('reports per-job durations and current status per project', async () => {
    const { provider } = ciProvider();
    const jobs = (await provider.listJobs({})).items;
    const testJob = jobs.find((j: any) => j.runId === '501' && j.name === 'test');
    expect(testJob.durationMs).toBe(300000); // 16:02 → 16:07
    const status = (await provider.currentStatus({ ref: 'main' })).items;
    const ci = status.find((s: any) => s.project === 'CI');
    expect(ci.conclusion).toBe('failure'); // latest CI run (501) failed
    expect(status.find((s: any) => s.project === 'WebUI').conclusion).toBe('success');
  });

  it('ingests .ah/metrics into per-file time series keyed by (project, file, metric)', async () => {
    const { provider } = ciProvider();
    const metrics = (await provider.fetchMetrics({})).items;
    expect(metrics.length).toBe(3);
    const series = new Map<string, number[]>();
    for (const m of metrics) {
      const key = `${m.labels.project}|${m.file}|${m.metric}`;
      (series.get(key) ?? series.set(key, []).get(key)!).push(m.value);
    }
    // src/router.rs coverage is a 2-point series; the bundle is a 1-point series.
    expect(series.get('core|src/router.rs|coverage.line')).toEqual([87.4, 88.1]);
    expect(series.get('webui|webui/app/dist/index.js|bundle.bytes')).toEqual([148213]);
  });

  it('every CI item is ci.provider@1-conformant (T0)', async () => {
    const { provider } = ciProvider();
    expectAllValid('CiStatus', (await provider.currentStatus({ ref: 'main' })).items);
    expectAllValid('CiRun', (await provider.listRuns({})).items);
    expectAllValid('CiJob', (await provider.listJobs({})).items);
    expectAllValid('MetricRecord', (await provider.fetchMetrics({})).items);
  });

  it('sends the token in the Authorization header and never leaks it', async () => {
    const SECRET = 'ghp_ci_super_secret';
    const { transport } = ciProvider(SECRET);
    const p = createCi({
      transport,
      token: SECRET,
      baseUrl: 'https://api.github.com',
      defaultRepo: 'acme/core',
    });
    const runs = (await p.listRuns({})).items;
    for (const req of transport.requests) {
      expect(req.headers.authorization).toBe(`Bearer ${SECRET}`);
    }
    expect(JSON.stringify(runs)).not.toContain(SECRET);
  });
});

// ---------------------------------------------------------------------------
// Composition: the UNCHANGED X5 repo-stats aggregator over the real providers,
// host-brokered across real worker threads, with each worker's transport
// replaying recordings (AH_PLUGIN_HTTP_FIXTURES) — still zero live network.
// ---------------------------------------------------------------------------

const TENANT = 't1';
const GH_SECRET = 'ghp_provider_only_secret';
const GL_SECRET = 'glpat_provider_only_secret';

function x9cDir(name: string): string {
  return `${X9C}/${name}`;
}
function x5Dir(name: string): string {
  return fileURLToPath(new URL(`./fixtures/plugins-live-x5/${name}`, import.meta.url));
}

let host: LiveServiceHost | undefined;
let priorFixtures: string | undefined;
afterEach(async () => {
  await host?.shutdown();
  host = undefined;
  if (priorFixtures === undefined) delete process.env.AH_PLUGIN_HTTP_FIXTURES;
  else process.env.AH_PLUGIN_HTTP_FIXTURES = priorFixtures;
});

async function compose(forges: string[]): Promise<ConsumerArtifacts> {
  priorFixtures = process.env.AH_PLUGIN_HTTP_FIXTURES;
  // Every provider worker replays recordings from this directory (no network).
  process.env.AH_PLUGIN_HTTP_FIXTURES = RECORDINGS;

  const caps = new CapabilityBroker();
  caps.installFromManifest(TENANT, 'repo-stats', { data: ['read'], timeseries: true });
  caps.installFromManifest(TENANT, 'github', {
    network: ['api.github.com'],
    secrets: ['github_token'],
  });
  caps.installFromManifest(TENANT, 'gitlab', {
    network: ['gitlab.com'],
    secrets: ['gitlab_token'],
  });
  caps.installFromManifest(TENANT, 'github-actions', {
    network: ['api.github.com'],
    secrets: ['github_token'],
  });

  const h = new LiveServiceHost({ caps });
  h.setSecret(TENANT, 'github_token', GH_SECRET);
  h.setSecret(TENANT, 'gitlab_token', GL_SECRET);
  for (const f of forges) await h.startProvider(x9cDir(f), TENANT);
  await h.startProvider(x9cDir('github-actions'), TENANT);
  const artifacts = await h.startConsumer(x5Dir('repo-stats'), TENANT);
  host = h;
  return artifacts;
}

function panelHtml(a: ConsumerArtifacts): string {
  const frame = a.webFrames.find(f => f.contributionId === 'repo-stats:repo-overview');
  expect(frame).toBeDefined();
  return frame!.html ?? '';
}

describe('X9c: unchanged repo-stats composes the real providers over live workers', () => {
  it('renders its panel + inbox from the real github + github-actions providers', async () => {
    const artifacts = await compose(['github']);
    const html = panelHtml(artifacts);

    expect(html).toContain('providers: github');
    expect(html).toContain('repos: acme/core');
    expect(html).toContain('merged commits: 3'); // 3 default-branch commits, paginated
    expect(html).toContain('merged PRs: 1'); // PR 101 merged
    expect(html).toContain('carol: 1'); // human reviewer
    expect(html).not.toContain('dependabot'); // bot excluded
    expect(html).toContain('ci metrics: 3'); // .ah/metrics from the real zip artifact

    const kinds = artifacts.inbox.map(i => (i.item as { kind: string }).kind).sort();
    expect(kinds).toEqual(['ci.broken', 'pr.review-requested']);

    // The token was injected only into the provider worker; it never appears in
    // any artifact handed to the aggregator.
    const everything = JSON.stringify(artifacts);
    expect(everything).not.toContain(GH_SECRET);
    expect(everything).not.toContain(GL_SECRET);

    // Real, distinct, non-main worker threads answered over the broker.
    const ghThread = host!.threadIdOf('github')!;
    const ciThread = host!.threadIdOf('github-actions')!;
    expect(ghThread).toBeGreaterThan(0);
    expect(ciThread).toBeGreaterThan(0);
    expect(ghThread).not.toBe(ciThread);
    expect(artifacts.threadId).not.toBe(MAIN_THREAD);
    expect(html).toContain(`github:${ghThread}`);
  });

  it('grows the SAME panel when the real gitlab provider is added — no aggregator change', async () => {
    const artifacts = await compose(['github', 'gitlab']);
    const html = panelHtml(artifacts);
    expect(html).toContain('providers: github, gitlab');
    expect(html).toContain('acme/core, acme/infra');
    expect(html).toContain('merged commits: 6'); // 3 github + 3 gitlab
    expect(html).toContain('merged PRs: 2'); // PR 101 + MR 5
    expect(html).toContain('carol: 1');
    expect(html).toContain('grace: 1'); // gitlab's human reviewer
    expect(host!.threadIdOf('github')).not.toBe(host!.threadIdOf('gitlab'));
  });

  it('brokers every provider hop through the host (audit log), never peer-to-peer', async () => {
    await compose(['github', 'gitlab']);
    const delivered = host!.callLog().filter(c => c.outcome === 'delivered');
    expect(delivered.length).toBeGreaterThan(0);
    for (const c of delivered) {
      expect(c.consumer).toBe('repo-stats');
      expect(c.consumer).not.toBe(c.provider);
    }
    expect(delivered.some(c => c.provider === 'github')).toBe(true);
    expect(delivered.some(c => c.provider === 'gitlab')).toBe(true);
    expect(delivered.some(c => c.provider === 'github-actions')).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// F3 (Round 1) — LIVE GitHub forge events via signed webhooks. The provider now
// declares events:true and implements subscribe + webhook normalization; the host
// broker gains a PUSH path (subscribe/emit) and tenant-isolated webhook delivery.
// ---------------------------------------------------------------------------

function webhookPayload(name: string): any {
  return JSON.parse(readFileSync(`${X9C}/github/webhooks/${name}.json`, 'utf8'));
}
const WEBHOOK_GOLDEN: Record<string, { event: string; repo: unknown; events: any[] }> =
  golden('github-webhooks');

const WATCH_REPO = { provider: 'github', owner: 'acme', name: 'core' };

async function waitFor<T>(get: () => T | undefined, timeoutMs = 4000): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const v = get();
    if (v !== undefined && v !== null) return v;
    if (Date.now() > deadline) throw new Error('waitFor timed out');
    await new Promise(r => setTimeout(r, 10));
  }
}

describe('F3 github webhook normalization (producer golden)', () => {
  for (const name of Object.keys(WEBHOOK_GOLDEN)) {
    it(`normalizes ${name} to the golden ForgeEvent(s), schema-valid`, () => {
      const g = WEBHOOK_GOLDEN[name]!;
      const result = normalizeWebhookEvent(g.event, webhookPayload(name));
      expect(result).toEqual({ repo: g.repo, events: g.events });
      for (const ev of result.events as any[]) {
        if (ev.kind === 'pr.opened') expectAllValid('PullRequest', [ev.pr]);
        if (ev.kind === 'pr.review_submitted') expectAllValid('Review', [ev.review]);
      }
    });
  }

  it('declares events:true and drops an unmodeled event kind', () => {
    const { provider } = githubForge();
    expect(provider.capabilities().events).toBe(true);
    // `ping` (a real GitHub webhook we do not model) yields no events, not an error.
    expect(
      normalizeWebhookEvent('ping', { zen: 'hi', repository: { name: 'core' } }).events,
    ).toEqual([]);
  });
});

describe('F3 github provider subscribe(repo, sink) → deliverWebhook emits', () => {
  it('emits the normalized event to a matching sink and honors the Unsubscribe', () => {
    const { provider } = githubForge();
    const got: any[] = [];
    const unsub = provider.subscribe(WATCH_REPO, (ev: unknown) => got.push(ev));

    const delivered = provider.deliverWebhook(
      'pull_request',
      webhookPayload('pull_request.opened'),
    );
    expect(delivered).toBe(1);
    expect(got).toEqual(WEBHOOK_GOLDEN['pull_request.opened']!.events);

    // A payload for a DIFFERENT repo reaches no sink.
    provider.deliverWebhook('pull_request', {
      ...webhookPayload('pull_request.opened'),
      repository: { id: 999, name: 'other', owner: { login: 'acme' } },
    });
    expect(got.length).toBe(1);

    // After unsubscribe, nothing is delivered.
    unsub();
    provider.deliverWebhook('pull_request', webhookPayload('pull_request.opened'));
    expect(got.length).toBe(1);
  });
});

describe('F3 host: a delivered webhook surfaces LIVE on the subscribing consumer', () => {
  it('routes a webhook through the real broker/worker path to the consumer sink', async () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest(TENANT, 'github', {
      network: ['api.github.com'],
      secrets: ['github_token'],
      webhook: true,
    });
    caps.installFromManifest(TENANT, 'forge-watch', { data: ['read'] });

    const inbox: { tenant?: string; item: any }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) => inbox.push({ tenant: origin.tenant, item: item.item }),
    });
    host = h;
    h.setSecret(TENANT, 'github_token', GH_SECRET);
    await h.startProvider(x9cDir('github'), TENANT);
    await h.startConsumer(x9cDir('forge-watch'), TENANT);

    // NOT injected into the sink directly: this drives the provider worker, whose
    // normalize + emit crosses the wire back to the consumer worker's sink.
    const delivered = h.deliverWebhook(
      'github',
      TENANT,
      'pull_request',
      webhookPayload('pull_request.opened'),
    );
    expect(delivered).toBe(true);

    const got = await waitFor(() => inbox.find(i => i.item?.kind === 'pr.opened'));
    expect(got.tenant).toBe(TENANT);
    expect(got.item.title).toContain('PR #103 opened');
    // The provider-owned token never reached the consumer's live artifact.
    expect(JSON.stringify(inbox)).not.toContain(GH_SECRET);
  });
});

describe('F3 tenant isolation: a webhook for tenant A never reaches tenant B', () => {
  it('delivers only to the subscribing tenant; B reaches only B', async () => {
    const caps = new CapabilityBroker();
    for (const t of ['tenant-a', 'tenant-b']) {
      caps.installFromManifest(t, 'github', {
        network: ['api.github.com'],
        secrets: ['github_token'],
        webhook: true,
      });
      caps.installFromManifest(t, 'forge-watch', { data: ['read'] });
    }

    const inbox: { tenant?: string; kind: string }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) =>
        inbox.push({ tenant: origin.tenant, kind: (item.item as any).kind }),
    });
    host = h;
    for (const t of ['tenant-a', 'tenant-b']) {
      h.setSecret(t, 'github_token', GH_SECRET);
      await h.startProvider(x9cDir('github'), t);
      await h.startConsumer(x9cDir('forge-watch'), t);
    }

    // A webhook routed for tenant A ONLY.
    expect(
      h.deliverWebhook('github', 'tenant-a', 'pull_request', webhookPayload('pull_request.opened')),
    ).toBe(true);
    const a = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-a' && i.kind === 'pr.opened'),
    );
    expect(a).toBeTruthy();
    // Give any cross-tenant leak a generous window, then prove B is silent.
    await new Promise(r => setTimeout(r, 250));
    expect(inbox.some(i => i.tenant === 'tenant-b')).toBe(false);

    // B's OWN webhook reaches only B.
    expect(
      h.deliverWebhook(
        'github',
        'tenant-b',
        'pull_request',
        webhookPayload('pull_request.review_requested'),
      ),
    ).toBe(true);
    const b = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-b' && i.kind === 'pr.review_requested'),
    );
    expect(b).toBeTruthy();
    // Tenant A never received B's event.
    expect(inbox.filter(i => i.tenant === 'tenant-a').every(i => i.kind === 'pr.opened')).toBe(
      true,
    );
  });
});

// ===========================================================================
// F3 (Round 2) — the SAME live webhook mechanism extended to the GitLab
// (forge.provider) and github-actions (ci.provider) providers. GitLab's Merge
// Request / Note Hook shapes normalize to the SAME frozen ForgeEvent as GitHub;
// github-actions' workflow_run / workflow_job normalize to the frozen CiEvent.
// The server routing + host broker + worker wiring are provider-agnostic and
// unchanged from Round 1 — only the providers gained events:true + subscribe.
// ===========================================================================

function gitlabWebhookPayload(name: string): any {
  return JSON.parse(readFileSync(`${X9C}/gitlab/webhooks/${name}.json`, 'utf8'));
}
function ciWebhookPayload(name: string): any {
  return JSON.parse(readFileSync(`${X9C}/github-actions/webhooks/${name}.json`, 'utf8'));
}
const GITLAB_WEBHOOK_GOLDEN: Record<string, { event: string; repo: unknown; events: any[] }> =
  golden('gitlab-webhooks');
const CI_WEBHOOK_GOLDEN: Record<string, { event: string; repo: unknown; events: any[] }> =
  golden('github-actions-webhooks');

const GITLAB_WATCH_REPO = { provider: 'gitlab', owner: 'acme', name: 'core' };
const CI_WATCH_REPO = { provider: 'github', owner: 'acme', name: 'core' };

// ---- GitLab (forge.provider) ------------------------------------------------

describe('F3 gitlab webhook normalization (producer golden)', () => {
  for (const name of Object.keys(GITLAB_WEBHOOK_GOLDEN)) {
    it(`normalizes ${name} to the golden ForgeEvent(s), schema-valid`, () => {
      const g = GITLAB_WEBHOOK_GOLDEN[name]!;
      const result = normalizeGitlabWebhook(g.event, gitlabWebhookPayload(name));
      expect(result).toEqual({ repo: g.repo, events: g.events });
      // GitLab collapses to the IDENTICAL frozen shape as GitHub (T0).
      for (const ev of result.events as any[]) {
        if (ev.kind === 'pr.opened') expectAllValid('PullRequest', [ev.pr]);
        if (ev.kind === 'pr.review_submitted') expectAllValid('Review', [ev.review]);
      }
    });
  }

  it('declares events:true and drops an unmodeled GitLab hook', () => {
    const { provider } = gitlabForge();
    expect(provider.capabilities().events).toBe(true);
    // A Push Hook (we do not model it) yields no events, not an error.
    expect(
      normalizeGitlabWebhook('Push Hook', { object_kind: 'push', project: { id: 456 } }).events,
    ).toEqual([]);
  });

  it('emits NOTHING for a bare update with no reviewer delta (no spurious events)', () => {
    // A Merge Request Hook `update` that only touches the title / labels — the most
    // frequent GitLab webhook — carries a `changes` object WITHOUT a `reviewers`
    // delta. It must not synthesize a pr.review_requested (or any other) event.
    const base = gitlabWebhookPayload('merge_request.review_requested');
    const titleEdit = {
      ...base,
      object_attributes: { ...base.object_attributes, action: 'update' },
      changes: {
        title: { previous: 'Refactor store', current: 'Refactor the store' },
        labels: { previous: [], current: [{ id: 1, title: 'wip' }] },
      },
    };
    delete titleEdit.reviewers;
    expect(normalizeGitlabWebhook('Merge Request Hook', titleEdit).events).toEqual([]);

    // An update whose reviewers changed but only by REMOVAL (current ⊂ previous)
    // adds no reviewer, so still nothing is emitted.
    const reviewerRemoved = {
      ...base,
      object_attributes: { ...base.object_attributes, action: 'update' },
      changes: {
        reviewers: {
          previous: [{ id: 43, username: 'grace', name: 'Grace Hopper' }],
          current: [],
        },
      },
    };
    expect(normalizeGitlabWebhook('Merge Request Hook', reviewerRemoved).events).toEqual([]);
  });
});

describe('F3 gitlab provider subscribe(repo, sink) → deliverWebhook emits', () => {
  it('emits the normalized event to a matching sink and honors the Unsubscribe', () => {
    const { provider } = gitlabForge();
    const got: any[] = [];
    const unsub = provider.subscribe(GITLAB_WATCH_REPO, (ev: unknown) => got.push(ev));

    const delivered = provider.deliverWebhook(
      'Merge Request Hook',
      gitlabWebhookPayload('merge_request.open'),
    );
    expect(delivered).toBe(1);
    expect(got).toEqual(GITLAB_WEBHOOK_GOLDEN['merge_request.open']!.events);

    // A payload for a DIFFERENT project reaches no sink.
    provider.deliverWebhook('Merge Request Hook', {
      ...gitlabWebhookPayload('merge_request.open'),
      project: { id: 999, name: 'other', path_with_namespace: 'acme/other' },
    });
    expect(got.length).toBe(1);

    // After unsubscribe, nothing is delivered.
    unsub();
    provider.deliverWebhook('Merge Request Hook', gitlabWebhookPayload('merge_request.open'));
    expect(got.length).toBe(1);
  });
});

describe('F3 host: a delivered GitLab webhook surfaces LIVE on the subscribing consumer', () => {
  it('routes a Merge Request Hook through the real broker/worker path to the consumer sink', async () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest(TENANT, 'gitlab', {
      network: ['gitlab.com'],
      secrets: ['gitlab_token'],
      webhook: true,
    });
    caps.installFromManifest(TENANT, 'forge-watch', { data: ['read'] });

    const inbox: { tenant?: string; item: any }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) => inbox.push({ tenant: origin.tenant, item: item.item }),
    });
    host = h;
    h.setSecret(TENANT, 'gitlab_token', GL_SECRET);
    await h.startProvider(x9cDir('gitlab'), TENANT);
    await h.startConsumer(x9cDir('forge-watch'), TENANT);

    const delivered = h.deliverWebhook(
      'gitlab',
      TENANT,
      'Merge Request Hook',
      gitlabWebhookPayload('merge_request.open'),
    );
    expect(delivered).toBe(true);

    const got = await waitFor(() => inbox.find(i => i.item?.kind === 'pr.opened'));
    expect(got.tenant).toBe(TENANT);
    expect(got.item.title).toContain('PR #5 opened');
    expect(JSON.stringify(inbox)).not.toContain(GL_SECRET);
  });
});

describe('F3 gitlab tenant isolation: a webhook for tenant A never reaches tenant B', () => {
  it('delivers only to the subscribing tenant; B reaches only B', async () => {
    const caps = new CapabilityBroker();
    for (const t of ['tenant-a', 'tenant-b']) {
      caps.installFromManifest(t, 'gitlab', {
        network: ['gitlab.com'],
        secrets: ['gitlab_token'],
        webhook: true,
      });
      caps.installFromManifest(t, 'forge-watch', { data: ['read'] });
    }

    const inbox: { tenant?: string; kind: string }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) =>
        inbox.push({ tenant: origin.tenant, kind: (item.item as any).kind }),
    });
    host = h;
    for (const t of ['tenant-a', 'tenant-b']) {
      h.setSecret(t, 'gitlab_token', GL_SECRET);
      await h.startProvider(x9cDir('gitlab'), t);
      await h.startConsumer(x9cDir('forge-watch'), t);
    }

    // A webhook routed for tenant A ONLY.
    expect(
      h.deliverWebhook(
        'gitlab',
        'tenant-a',
        'Merge Request Hook',
        gitlabWebhookPayload('merge_request.open'),
      ),
    ).toBe(true);
    const a = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-a' && i.kind === 'pr.opened'),
    );
    expect(a).toBeTruthy();
    // Give any cross-tenant leak a generous window, then prove B is silent.
    await new Promise(r => setTimeout(r, 250));
    expect(inbox.some(i => i.tenant === 'tenant-b')).toBe(false);

    // B's OWN webhook (a merge) reaches only B.
    expect(
      h.deliverWebhook(
        'gitlab',
        'tenant-b',
        'Merge Request Hook',
        gitlabWebhookPayload('merge_request.merge'),
      ),
    ).toBe(true);
    const b = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-b' && i.kind === 'pr.merged'),
    );
    expect(b).toBeTruthy();
    // Tenant A never received B's event.
    expect(inbox.filter(i => i.tenant === 'tenant-a').every(i => i.kind === 'pr.opened')).toBe(
      true,
    );
  });
});

// ---- github-actions (ci.provider) ------------------------------------------

describe('F3 github-actions webhook normalization (producer golden)', () => {
  for (const name of Object.keys(CI_WEBHOOK_GOLDEN)) {
    it(`normalizes ${name} to the golden CiEvent(s), schema-valid`, () => {
      const g = CI_WEBHOOK_GOLDEN[name]!;
      const result = normalizeCiWebhook(g.event, ciWebhookPayload(name));
      expect(result).toEqual({ repo: g.repo, events: g.events });
      for (const ev of result.events as any[]) {
        if (ev.kind === 'run.started' || ev.kind === 'run.completed')
          expectAllValid('CiRun', [ev.run]);
        if (ev.kind === 'job.completed') expectAllValid('CiJob', [ev.job]);
      }
    });
  }

  it('declares events:true and drops unmodeled / non-terminal CI events', () => {
    const { provider } = ciProvider();
    expect(provider.capabilities().events).toBe(true);
    // An unmodeled event type yields nothing…
    expect(normalizeCiWebhook('check_run', { repository: { name: 'core' } }).events).toEqual([]);
    // …and a still-running job (only `completed` maps to job.completed) drops too.
    expect(
      normalizeCiWebhook('workflow_job', {
        action: 'in_progress',
        workflow_job: { run_id: 1, name: 'test', workflow_name: 'CI' },
        repository: { id: 123, name: 'core', owner: { login: 'acme' } },
      }).events,
    ).toEqual([]);
  });
});

describe('F3 github-actions provider subscribe(repo, sink) → deliverWebhook emits CiEvents', () => {
  it('emits the normalized CiEvent to a matching sink and honors the Unsubscribe', () => {
    const { provider } = ciProvider();
    const got: any[] = [];
    const unsub = provider.subscribe(CI_WATCH_REPO, (ev: unknown) => got.push(ev));

    const delivered = provider.deliverWebhook(
      'workflow_run',
      ciWebhookPayload('workflow_run.completed'),
    );
    expect(delivered).toBe(1);
    expect(got).toEqual(CI_WEBHOOK_GOLDEN['workflow_run.completed']!.events);

    // A payload for a DIFFERENT repo reaches no sink.
    provider.deliverWebhook('workflow_run', {
      ...ciWebhookPayload('workflow_run.completed'),
      repository: { id: 999, name: 'other', owner: { login: 'acme' } },
    });
    expect(got.length).toBe(1);

    unsub();
    provider.deliverWebhook('workflow_run', ciWebhookPayload('workflow_run.completed'));
    expect(got.length).toBe(1);
  });
});

describe('F3 host: a delivered github-actions webhook surfaces LIVE on the CI consumer', () => {
  it('routes a workflow_run webhook through the real broker/worker path to ci-watch', async () => {
    const caps = new CapabilityBroker();
    caps.installFromManifest(TENANT, 'github-actions', {
      network: ['api.github.com'],
      secrets: ['github_token'],
      webhook: true,
    });
    caps.installFromManifest(TENANT, 'ci-watch', { data: ['read'] });

    const inbox: { tenant?: string; item: any }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) => inbox.push({ tenant: origin.tenant, item: item.item }),
    });
    host = h;
    h.setSecret(TENANT, 'github_token', GH_SECRET);
    await h.startProvider(x9cDir('github-actions'), TENANT);
    await h.startConsumer(x9cDir('ci-watch'), TENANT);

    const delivered = h.deliverWebhook(
      'github-actions',
      TENANT,
      'workflow_run',
      ciWebhookPayload('workflow_run.completed'),
    );
    expect(delivered).toBe(true);

    const got = await waitFor(() => inbox.find(i => i.item?.kind === 'run.completed'));
    expect(got.tenant).toBe(TENANT);
    expect(got.item.title).toContain('run 601');
    expect(JSON.stringify(inbox)).not.toContain(GH_SECRET);
  });
});

describe('F3 github-actions tenant isolation: a CI webhook for tenant A never reaches tenant B', () => {
  it('delivers only to the subscribing tenant; B reaches only B', async () => {
    const caps = new CapabilityBroker();
    for (const t of ['tenant-a', 'tenant-b']) {
      caps.installFromManifest(t, 'github-actions', {
        network: ['api.github.com'],
        secrets: ['github_token'],
        webhook: true,
      });
      caps.installFromManifest(t, 'ci-watch', { data: ['read'] });
    }

    const inbox: { tenant?: string; kind: string }[] = [];
    const h = new LiveServiceHost({
      caps,
      onConsumerInbox: (_p, item, origin) =>
        inbox.push({ tenant: origin.tenant, kind: (item.item as any).kind }),
    });
    host = h;
    for (const t of ['tenant-a', 'tenant-b']) {
      h.setSecret(t, 'github_token', GH_SECRET);
      await h.startProvider(x9cDir('github-actions'), t);
      await h.startConsumer(x9cDir('ci-watch'), t);
    }

    expect(
      h.deliverWebhook(
        'github-actions',
        'tenant-a',
        'workflow_run',
        ciWebhookPayload('workflow_run.completed'),
      ),
    ).toBe(true);
    const a = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-a' && i.kind === 'run.completed'),
    );
    expect(a).toBeTruthy();
    await new Promise(r => setTimeout(r, 250));
    expect(inbox.some(i => i.tenant === 'tenant-b')).toBe(false);

    expect(
      h.deliverWebhook(
        'github-actions',
        'tenant-b',
        'workflow_run',
        ciWebhookPayload('workflow_run.requested'),
      ),
    ).toBe(true);
    const b = await waitFor(() =>
      inbox.find(i => i.tenant === 'tenant-b' && i.kind === 'run.started'),
    );
    expect(b).toBeTruthy();
    expect(inbox.filter(i => i.tenant === 'tenant-a').every(i => i.kind === 'run.completed')).toBe(
      true,
    );
  });
});
