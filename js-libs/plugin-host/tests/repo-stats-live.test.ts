// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X5 — the `repo-stats` worked example over **live worker_threads** (this is where
 * X4's deferred live delivery becomes real).
 *
 * Every assertion here is backed by real, separate worker threads exchanging real
 * `service/invoke` → `service/result` wire messages through the host broker — NOT
 * an in-process mock. The proof is threefold:
 *   1. the host audit log records each hop as a brokered `delivered` call
 *      consumer → [host] → provider;
 *   2. the provider workers occupy distinct, non-main thread ids, and each
 *      provider's answer carries the thread id it was computed on (embedded in the
 *      panel), which equals the host's record of that worker's thread;
 *   3. the aggregator holds no secret — the provider authenticated with a token
 *      injected only into ITS worker, and that token never appears in any frame.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { threadId as MAIN_THREAD } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import { readFileSync } from 'node:fs';
import { CapabilityBroker } from '../src/capabilities.js';
import { LiveServiceHost, type ConsumerArtifacts } from '../src/live-services.js';

const TENANT = 't1';

function pluginDir(name: string): string {
  return fileURLToPath(new URL(`./fixtures/plugins-live-x5/${name}`, import.meta.url));
}

/** Install every plugin used in the worked example for the tenant. */
function brokerWithInstalls(): CapabilityBroker {
  const caps = new CapabilityBroker();
  caps.installFromManifest(TENANT, 'repo-stats', { data: ['read'], timeseries: true });
  caps.installFromManifest(TENANT, 'github', {
    network: ['api.github.com'],
    secrets: ['forge_token'],
  });
  caps.installFromManifest(TENANT, 'gitlab', { network: ['gitlab.com'], secrets: ['forge_token'] });
  caps.installFromManifest(TENANT, 'gitea', {
    network: ['gitea.example.com'],
    secrets: ['forge_token'],
  });
  caps.installFromManifest(TENANT, 'ci-x', { network: ['ci.example.com'], secrets: ['ci_token'] });
  return caps;
}

const SECRET = 'ghp_provider_only_secret';

let host: LiveServiceHost | undefined;
afterEach(async () => {
  await host?.shutdown();
  host = undefined;
});

/** Start the given providers + the repo-stats consumer; return its artifacts. */
async function compose(providers: string[]): Promise<{
  h: LiveServiceHost;
  artifacts: ConsumerArtifacts;
}> {
  const caps = brokerWithInstalls();
  const h = new LiveServiceHost({ caps });
  h.setSecret(TENANT, 'forge_token', SECRET);
  h.setSecret(TENANT, 'ci_token', 'ci_secret');
  for (const p of providers) await h.startProvider(pluginDir(p), TENANT);
  const artifacts = await h.startConsumer(pluginDir('repo-stats'), TENANT);
  host = h;
  return { h, artifacts };
}

function panelHtml(a: ConsumerArtifacts): string {
  const frame = a.webFrames.find(f => f.contributionId === 'repo-stats:repo-overview');
  expect(frame).toBeDefined();
  return frame!.html ?? '';
}

describe('repo-stats over live worker_threads', () => {
  it('renders its panel + inbox composing providers ONLY through the registry, over real workers', async () => {
    const { h, artifacts } = await compose(['github', 'ci-x']);
    const html = panelHtml(artifacts);

    // Derived purely from the github + ci-x providers' normalized answers.
    expect(html).toContain('providers: github');
    expect(html).toContain('repos: acme/core');
    expect(html).toContain('merged commits: 2');
    expect(html).toContain('merged PRs: 1');
    expect(html).toContain('carol: 1'); // human reviewer
    expect(html).not.toContain('dependabot'); // bot reviews excluded
    expect(html).toContain('ci metrics: 3'); // .ah/metrics records crossed the wire

    // Inbox: PR 102 overdue → review item; core CI failed → ci-broken item.
    const kinds = artifacts.inbox.map(i => (i.item as { kind: string }).kind).sort();
    expect(kinds).toEqual(['ci.broken', 'pr.review-requested']);

    // --- Proof #1: every provider hop is a brokered, logged, host-mediated call.
    const delivered = h.callLog().filter(c => c.outcome === 'delivered');
    expect(delivered.length).toBeGreaterThan(0);
    for (const c of delivered) {
      expect(c.consumer).toBe('repo-stats');
      expect(c.consumer).not.toBe(c.provider); // never a self/peer call
    }
    expect(delivered.some(c => c.provider === 'github')).toBe(true);
    expect(delivered.some(c => c.provider === 'ci-x')).toBe(true);

    // --- Proof #2: the providers are REAL, distinct, non-main worker threads, and
    // each provider's answer was computed ON its own worker thread (the panel
    // embeds provider:threadId, which must match the host's record of that worker).
    const ghThread = h.threadIdOf('github')!;
    const ciThread = h.threadIdOf('ci-x')!;
    expect(ghThread).toBeGreaterThan(0);
    expect(ciThread).toBeGreaterThan(0);
    expect(ghThread).not.toBe(ciThread);
    expect(artifacts.threadId).toBeGreaterThan(0);
    expect(artifacts.threadId).not.toBe(ghThread);
    expect(artifacts.threadId).not.toBe(MAIN_THREAD); // consumer ran off the main thread
    expect(html).toContain(`github:${ghThread}`);

    // --- Proof #3: credential ownership across the thread boundary. The provider
    // authenticated with a token injected ONLY into its worker; the token never
    // appears in any frame or inbox item handed to the aggregator.
    const everything = JSON.stringify(artifacts);
    expect(everything).not.toContain(SECRET);
  });

  it('is unchanged when a second forge provider is added — the SAME panel grows', async () => {
    // Baseline: one forge.
    const one = await compose(['github', 'ci-x']);
    expect(panelHtml(one.artifacts)).toContain('merged PRs: 1');
    await host!.shutdown();
    host = undefined;

    // Add a second forge provider (gitlab) — repo-stats source is untouched.
    const two = await compose(['github', 'gitlab', 'ci-x']);
    const html = panelHtml(two.artifacts);
    expect(html).toContain('providers: github, gitlab');
    expect(html).toContain('acme/core, acme/infra');
    expect(html).toContain('merged commits: 3');
    expect(html).toContain('merged PRs: 2');
    expect(html).toContain('grace: 1'); // gitlab's human reviewer now appears
    // Both forge workers answered over the wire on distinct threads.
    expect(two.h.threadIdOf('github')).not.toBe(two.h.threadIdOf('gitlab'));
  });

  it('surfaces a brand-new forge with NO change to the byte-identical repo-stats source', async () => {
    // The literal, source-level guarantee: the aggregator names no platform.
    const src = readFileSync(pluginDir('repo-stats') + '/index.mjs', 'utf8').toLowerCase();
    for (const platform of ['github', 'gitlab', 'gitea', 'bitbucket', 'ci-x']) {
      expect(src.includes(platform), `repo-stats must not mention ${platform}`).toBe(false);
    }

    // Behaviorally: install a NEW gitea provider (a separate package) and its repo
    // surfaces with the same aggregator entrypoint.
    const { artifacts } = await compose(['github', 'gitea', 'ci-x']);
    const html = panelHtml(artifacts);
    expect(html).toContain('providers: gitea, github');
    expect(html).toContain('acme/core, acme/tools');
    // gitea's merged PR #7 is counted alongside github's PR #101.
    expect(html).toContain('merged PRs: 2');
    expect(html).toContain('ivan: 1'); // gitea's human reviewer
  });
});
