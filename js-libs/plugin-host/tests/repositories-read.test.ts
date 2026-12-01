// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The `repositories.read` capability on the host side (protocol 1.7,
 * specs/Plugin-Framework.md § Host Capabilities, "Repositories read";
 * specs/Repository-State-Fetcher.md § "Promotion monitor", milestone RSF-M3):
 *
 * - the grant is the manifest's explicit `"repositories": ["read"]`: nothing
 *   else implies it, a shared-tier context is denied it, another tenant has no
 *   install of it (`CapabilityBroker`), and install prompts for it;
 * - `ctx.repositories.query` in real worker threads (`LiveServiceHost` over
 *   the `plugins-repositories` fixtures) reaches the host's repository source
 *   only for a granted tenant-tier worker, with that worker's own tenant, and
 *   is refused with a `code` otherwise (`not-granted`, `shared-tier`,
 *   `invalid`, `unavailable` without a source);
 * - the real `serve.ts` asks the core with a `repositories/query` line tagged
 *   with the worker's tenant and applies the `repositories/result` line the
 *   test (in the core's place) writes back, keeping only the capability's
 *   fields; an answer for another tenant is dropped; no answer within the
 *   timeout (a core of protocol 1.6 or older drops the query) is
 *   `unavailable`.
 *
 * The repository source is a stand-in in the `LiveServiceHost` tests, and the
 * test plays the core in the `serve.ts` ones: what is under test is the
 * host's checks and its round-trip, and the core's side (the fetcher's model,
 * per tenant) has its own test in
 * crates/ah-rest-server/tests/plugin_repositories_read.rs.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { appendFileSync, existsSync, statSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CapabilityBroker, grantsFromManifest } from '../src/capabilities.js';
import {
  LiveServiceHost,
  relationsOf,
  type CollectedFrame,
  type FrameOrigin,
  type RepositoriesAnswer,
  type RepositoriesRequest,
  type RepositoryInterestRequest,
} from '../src/live-services.js';
import { requestedCapabilities } from '../src/marketplace.js';
import type { RepositoryState } from '../src/plugin-api.js';
import { validateMessage } from '../src/protocol.js';
import { fixturePluginsDir } from './helpers.js';

vi.setConfig({ testTimeout: 60_000 });

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;
const cleanups: (() => void)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-repositories-read-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(async () => {
  for (const c of cleanups.splice(0)) c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- fixtures ---------------------------------------------------------------

const DIR = fixturePluginsDir('plugins-repositories');
const PROBE = join(DIR, 'repositories-probe');
const NOGRANT = join(DIR, 'repositories-nogrant');
const SHARED = join(DIR, 'repositories-shared');
const INITIAL_URL = 'git@github.com:acme/widget.git';
const INITIAL_RELATIONS = [{ kind: 'ahead-behind', a: 'main', b: 'dev' }];

const stateOf = (tip: string): RepositoryState => ({
  canonical: 'github.com/acme/widget',
  fetched: true,
  remotes: [
    {
      state: 'ok',
      defaultBranch: 'main',
      defaultTip: tip,
      confirmedAt: '2026-11-30T09:00:00Z',
      branches: { main: tip },
      relations: [{ kind: 'ahead-behind', a: 'main', b: 'dev', known: false }],
    },
  ],
});

/** What a probe frame says: its tenant and scope, and the answer or the refusal code. */
type ProbeFrame = {
  tenant: string;
  scope: string;
  state?: RepositoryState;
  registered?: string;
  error?: string;
};

function parseProbe(html: string): ProbeFrame {
  const attr = (name: string) =>
    new RegExp(`${name}="([^"]*)"`)
      .exec(html)?.[1]
      ?.replace(/&quot;/g, '"')
      .replace(/&lt;/g, '<')
      .replace(/&gt;/g, '>')
      .replace(/&amp;/g, '&');
  const state = attr('data-state');
  const registered = attr('data-registered');
  const error = attr('data-error');
  return {
    tenant: attr('data-tenant') ?? '',
    scope: attr('data-scope') ?? '',
    ...(state !== undefined ? { state: JSON.parse(state) as RepositoryState } : {}),
    ...(registered !== undefined ? { registered } : {}),
    ...(error !== undefined ? { error } : {}),
  };
}

async function until(pred: () => boolean, what: string, ms = 30_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}; log: ${logPath}`);
    await new Promise(r => setTimeout(r, 10));
  }
}

// ---- the grant --------------------------------------------------------------

describe('repositories.read is its own explicit grant', () => {
  it('only "repositories": ["read"] grants it; nothing else, the shared tier or another tenant', () => {
    expect(grantsFromManifest({ repositories: ['read'] }).repositoriesRead).toBe(true);
    expect(
      grantsFromManifest({ data: ['read'], sessions: ['read'], network: ['github.com'] })
        .repositoriesRead,
    ).toBe(false);
    expect(grantsFromManifest({ repositories: true }).repositoriesRead).toBe(false);
    expect(grantsFromManifest({ repositories: ['write'] }).repositoriesRead).toBe(false);

    const broker = new CapabilityBroker();
    broker.installFromManifest('t1', 'reader', { repositories: ['read'] });
    broker.installFromManifest('t1', 'sessions-only', { sessions: ['read'] });
    broker.installSharedFromManifest('reader', { repositories: ['read'] });
    const cap = { kind: 'repositories.read' } as const;
    expect(broker.authorize({ tenant: 't1', plugin: 'reader' }, cap).ok).toBe(true);
    expect(broker.authorize({ tenant: 't1', plugin: 'sessions-only' }, cap)).toMatchObject({
      ok: false,
      reason: 'not-granted',
    });
    expect(broker.authorize({ plugin: 'reader' }, cap)).toMatchObject({
      ok: false,
      reason: 'shared-denied-tenant-resource',
    });
    expect(broker.authorize({ tenant: 't2', plugin: 'reader' }, cap)).toMatchObject({
      ok: false,
      reason: 'not-enabled-for-tenant',
    });
    expect(requestedCapabilities({ sessions: ['read'], repositories: ['read'] })).toEqual([
      'sessions.read',
      'repositories.read',
    ]);
  });

  it('a relation is ahead-behind or contains, with its two revisions, at most 64', () => {
    expect(relationsOf(undefined)).toEqual([]);
    expect(relationsOf([{ kind: 'contains', tip: 't', commit: 'c', extra: 1 }])).toEqual([
      { kind: 'contains', tip: 't', commit: 'c' },
    ]);
    expect(relationsOf([{ kind: 'contains', tip: 't' }])).toBeUndefined();
    expect(relationsOf([{ kind: 'ahead-behind', a: 'x', b: '' }])).toBeUndefined();
    expect(relationsOf([{ kind: 'diff', a: 'x', b: 'y' }])).toBeUndefined();
    expect(relationsOf('main')).toBeUndefined();
    const many = Array.from({ length: 65 }, () => ({ kind: 'ahead-behind', a: 'x', b: 'y' }));
    expect(relationsOf(many)).toBeUndefined();
    expect(relationsOf(many.slice(1))).toHaveLength(64);
  });
});

// ---- LiveServiceHost ----------------------------------------------------------

/** A live host over the fixtures with a recording repository source. */
function liveHost(source?: (r: RepositoriesRequest) => Promise<RepositoriesAnswer>) {
  const frames: { origin: FrameOrigin; plugin: string; frame: ProbeFrame }[] = [];
  const requests: RepositoriesRequest[] = [];
  const registrations: RepositoryInterestRequest[] = [];
  const caps = new CapabilityBroker();
  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (plugin, frame: CollectedFrame, origin) => {
      log(`frame ${plugin} ${origin.scope}/${origin.tenant ?? '-'}: ${frame.html}`);
      frames.push({ origin, plugin, frame: parseProbe(frame.html ?? '') });
    },
    ...(source
      ? {
          repositoriesSource: async (r: RepositoriesRequest) => {
            log(`source asked: ${JSON.stringify(r)}`);
            requests.push(r);
            return source(r);
          },
          repositoryInterestSource: async (r: RepositoryInterestRequest) => {
            registrations.push(r);
            return r.url.includes('unnamed')
              ? { ok: false, code: 'not-named', error: 'the options do not name it' }
              : { ok: true, canonical: 'github.com/acme/widget' };
          },
        }
      : {}),
  });
  cleanups.push(() => void host.shutdown());
  return { caps, host, frames, requests, registrations };
}

const BY_TENANT: Record<string, RepositoryState> = {
  'org-a': stateOf('a'.repeat(40)),
  'org-b': stateOf('b'.repeat(40)),
};
const tenantSource = async (r: RepositoriesRequest): Promise<RepositoriesAnswer> => ({
  ok: true,
  state: BY_TENANT[r.tenant]!,
});

describe('ctx.repositories.query in live workers', () => {
  it('a granted worker reads its own tenant only', async () => {
    const { caps, host, frames, requests } = liveHost(tenantSource);
    const manifest = { repositories: ['read'] };
    caps.installFromManifest('org-a', 'repositories-probe', manifest);
    caps.installFromManifest('org-b', 'repositories-probe', manifest);
    await host.startConsumer(PROBE, 'org-a');
    await host.startConsumer(PROBE, 'org-b');
    const of = (t: string) => frames.filter(f => f.origin.tenant === t).map(f => f.frame);
    expect(of('org-a')).toEqual([{ tenant: 'org-a', scope: 'tenant', state: BY_TENANT['org-a'] }]);
    expect(of('org-b')).toEqual([{ tenant: 'org-b', scope: 'tenant', state: BY_TENANT['org-b'] }]);
    expect(requests).toEqual([
      {
        pluginId: 'repositories-probe',
        tenant: 'org-a',
        url: INITIAL_URL,
        relations: INITIAL_RELATIONS,
      },
      {
        pluginId: 'repositories-probe',
        tenant: 'org-b',
        url: INITIAL_URL,
        relations: INITIAL_RELATIONS,
      },
    ]);
  });

  it('refuses without the grant, in the shared tier, for a bad query and without a source', async () => {
    const { caps, host, frames, requests } = liveHost(tenantSource);
    caps.installFromManifest('org-a', 'repositories-nogrant', {
      sessions: ['read'],
      data: ['read'],
      network: ['github.com'],
    });
    caps.installSharedFromManifest('repositories-shared', { repositories: ['read'] });
    caps.installFromManifest('org-a', 'repositories-probe', { repositories: ['read'] });
    await host.startConsumer(NOGRANT, 'org-a');
    await host.startConsumer(SHARED, undefined, 'shared');
    await host.startConsumer(PROBE, 'org-a');
    const last = (plugin: string) => frames.filter(f => f.plugin === plugin).at(-1)!.frame;
    expect(last('repositories-nogrant')).toEqual({
      tenant: 'org-a',
      scope: 'tenant',
      error: 'not-granted',
    });
    expect(last('repositories-shared')).toEqual({
      tenant: '',
      scope: 'shared',
      error: 'shared-tier',
    });
    const ask = async (value: unknown, reads: number) => {
      host.sendConsumerEvent(
        'repositories-probe',
        {
          contributionId: 'repositories-probe:panel',
          surface: 'web',
          type: 'action',
          name: 'query',
          value: JSON.stringify(value),
        },
        'org-a',
      );
      await until(
        () => frames.filter(f => f.plugin === 'repositories-probe').length === reads,
        `read ${reads}`,
      );
      return last('repositories-probe');
    };
    // A URL over 2048 bytes, a malformed relation: refused before the source.
    expect((await ask({ url: `https://github.com/${'a'.repeat(2048)}` }, 2)).error).toBe('invalid');
    expect(
      (await ask({ url: INITIAL_URL, relations: [{ kind: 'contains', tip: 'main' }] }, 3)).error,
    ).toBe('invalid');
    expect((await ask({ url: 7 }, 4)).error).toBe('invalid');
    expect(requests).toHaveLength(1);

    // A host with no repository source answers a granted plugin `unavailable`.
    const bare = liveHost();
    bare.caps.installFromManifest('org-a', 'repositories-probe', { repositories: ['read'] });
    await bare.host.startConsumer(PROBE, 'org-a');
    expect(bare.frames.at(-1)!.frame.error).toBe('unavailable');
  });
});

describe('ctx.repositories.registerInterest in live workers', () => {
  it('reaches the core for a granted worker only, with its own tenant', async () => {
    const { caps, host, frames, registrations } = liveHost(tenantSource);
    caps.installFromManifest('org-a', 'repositories-probe', { repositories: ['read'] });
    caps.installFromManifest('org-a', 'repositories-nogrant', { sessions: ['read'] });
    caps.installSharedFromManifest('repositories-shared', { repositories: ['read'] });
    await host.startConsumer(PROBE, 'org-a');
    await host.startConsumer(NOGRANT, 'org-a');
    await host.startConsumer(SHARED, undefined, 'shared');
    const last = (plugin: string) => frames.filter(f => f.plugin === plugin).at(-1)!.frame;
    const register = async (plugin: string, url: unknown, tenant: string | undefined) => {
      const before = frames.filter(f => f.plugin === plugin).length;
      host.sendConsumerEvent(
        plugin,
        {
          contributionId: `${plugin}:panel`,
          surface: 'web',
          type: 'action',
          name: 'register',
          value: url as string,
        },
        tenant,
      );
      await until(
        () => frames.filter(f => f.plugin === plugin).length > before,
        `${plugin} registration`,
      );
      return last(plugin);
    };
    expect(await register('repositories-probe', INITIAL_URL, 'org-a')).toMatchObject({
      registered: 'github.com/acme/widget',
    });
    expect((await register('repositories-probe', 'https://h/unnamed', 'org-a')).error).toBe(
      'not-named',
    );
    expect((await register('repositories-nogrant', INITIAL_URL, 'org-a')).error).toBe(
      'not-granted',
    );
    expect(registrations).toEqual([
      { pluginId: 'repositories-probe', tenant: 'org-a', url: INITIAL_URL },
      { pluginId: 'repositories-probe', tenant: 'org-a', url: 'https://h/unnamed' },
    ]);
  });
});

// ---- serve.ts -------------------------------------------------------------------

type Line = { method: string; tenant?: string; scope?: string; params: Record<string, unknown> };

/** The real host process over the fixtures, the test playing the core. */
function serveRepositories(tenants: Record<string, string[]>, env: Record<string, string> = {}) {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const dir = mkdtempSync(join(tmpdir(), 'ah-repositories-read-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  const enablement = join(dir, 'enablement.json');
  writeFileSync(enablement, JSON.stringify({ tenants }));
  const child: ChildProcessWithoutNullStreams = spawn(
    tsx,
    [fileURLToPath(new URL('../src/serve.ts', import.meta.url))],
    {
      env: {
        ...process.env,
        AH_PLUGIN_HOST_PLUGINS_DIR: DIR,
        AH_PLUGIN_HOST_ENABLEMENT_FILE: enablement,
        ...env,
      },
      stdio: ['pipe', 'pipe', 'pipe'],
    },
  );
  cleanups.push(() => child.kill('SIGTERM'));
  child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
  const lines: Line[] = [];
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line}`);
      const msg = JSON.parse(line) as Line;
      lines.push(msg);
      if (msg.method === 'ready') resolve();
    });
  });
  const frames = (plugin: string, tenant?: string) =>
    lines
      .filter(
        l =>
          l.method === 'panel/web/frame' &&
          l.params['contributionId'] === `${plugin}:panel` &&
          (tenant === undefined || l.tenant === tenant),
      )
      .map(l => parseProbe(String(l.params['html'])));
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  return { lines, frames, ready, send };
}

const queries = (lines: Line[]) => lines.filter(l => l.method === 'repositories/query');

describe('serve.ts asks the core for a granted plugin', () => {
  it('a tenant-tagged repositories/query, answered by the core during activation', async () => {
    const host = serveRepositories({ 'org-a': ['repositories-probe', 'repositories-nogrant'] });
    await until(() => queries(host.lines).length === 1, 'the repositories/query line');
    const [q] = queries(host.lines);
    // The wire shape: the shared schema's repositories/query, tagged with the tenant.
    expect(validateMessage({ method: q!.method, params: q!.params })).toEqual({
      valid: true,
      errors: [],
    });
    expect(q).toMatchObject({
      scope: 'tenant',
      tenant: 'org-a',
      params: { plugin: 'repositories-probe', url: INITIAL_URL, relations: INITIAL_RELATIONS },
    });
    const requestId = String(q!.params['requestId']);
    // An answer naming another tenant is dropped; the right one is applied.
    host.send({
      method: 'repositories/result',
      tenant: 'org-b',
      params: { requestId, plugin: 'repositories-probe', ...BY_TENANT['org-b'] },
    });
    const answered = BY_TENANT['org-a']!;
    host.send({
      method: 'repositories/result',
      tenant: 'org-a',
      params: {
        requestId,
        plugin: 'repositories-probe',
        ...answered,
        // A field the capability does not define (as if a core leaked a
        // mirror path or a URL) never reaches the plugin.
        remotes: [{ ...answered.remotes[0], mirrorPath: '/srv/mirror.git', fetchUrls: ['x'] }],
      },
    });
    await host.ready;
    expect(host.frames('repositories-probe', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', state: answered },
    ]);
    // The plugin without the grant was refused by the host: no query of its own.
    expect(host.frames('repositories-nogrant', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', error: 'not-granted' },
    ]);
    expect(queries(host.lines)).toHaveLength(1);

    // A refusal from the core reaches the plugin with its code, and a
    // "not fetched yet" answer is an answer.
    host.send({
      method: 'contribution/event',
      tenant: 'org-a',
      params: {
        contributionId: 'repositories-probe:panel',
        surface: 'web',
        event: { type: 'action', name: 'query', value: JSON.stringify({ url: '/srv/repo' }) },
      },
    });
    await until(() => queries(host.lines).length === 2, 'the second query');
    const second = queries(host.lines)[1]!;
    expect(second.params['relations']).toBeUndefined();
    host.send({
      method: 'repositories/result',
      tenant: 'org-a',
      params: {
        requestId: second.params['requestId'],
        plugin: 'repositories-probe',
        error: { code: 'invalid', message: 'not a forge URL' },
      },
    });
    await until(() => host.frames('repositories-probe').length === 2, 'the refused read');
    expect(host.frames('repositories-probe').at(-1)!.error).toBe('invalid');
    host.send({
      method: 'contribution/event',
      tenant: 'org-a',
      params: {
        contributionId: 'repositories-probe:panel',
        surface: 'web',
        event: { type: 'action', name: 'query', value: JSON.stringify({ url: INITIAL_URL }) },
      },
    });
    await until(() => queries(host.lines).length === 3, 'the third query');
    host.send({
      method: 'repositories/result',
      tenant: 'org-a',
      params: {
        requestId: queries(host.lines)[2]!.params['requestId'],
        plugin: 'repositories-probe',
        canonical: 'github.com/acme/widget',
        fetched: false,
        remotes: [],
      },
    });
    await until(() => host.frames('repositories-probe').length === 3, 'the not-fetched answer');
    expect(host.frames('repositories-probe').at(-1)!.state).toEqual({
      canonical: 'github.com/acme/widget',
      fetched: false,
      remotes: [],
    });

    // An interest registration: a tenant-tagged repositories/register line,
    // its register-result applied, and a refusal's code passed through.
    const registers = () => host.lines.filter(l => l.method === 'repositories/register');
    for (const [answer, want] of [
      [{ canonical: 'github.com/acme/widget' }, { registered: 'github.com/acme/widget' }],
      [{ error: { code: 'limit', message: 'already 200 for tenant org-a' } }, { error: 'limit' }],
    ] as const) {
      const n = registers().length;
      host.send({
        method: 'contribution/event',
        tenant: 'org-a',
        params: {
          contributionId: 'repositories-probe:panel',
          surface: 'web',
          event: { type: 'action', name: 'register', value: INITIAL_URL },
        },
      });
      await until(() => registers().length === n + 1, 'the repositories/register line');
      const r = registers()[n]!;
      expect(validateMessage({ method: r.method, params: r.params }).valid).toBe(true);
      expect(r).toMatchObject({
        scope: 'tenant',
        tenant: 'org-a',
        params: { plugin: 'repositories-probe', url: INITIAL_URL },
      });
      const frames = host.frames('repositories-probe').length;
      host.send({
        method: 'repositories/register-result',
        tenant: 'org-a',
        params: { requestId: r.params['requestId'], plugin: 'repositories-probe', ...answer },
      });
      await until(() => host.frames('repositories-probe').length === frames + 1, 'the answer');
      expect(host.frames('repositories-probe').at(-1)).toMatchObject(want);
    }
  });

  it('no answer within the timeout (a core of an older minor) is unavailable', async () => {
    const host = serveRepositories(
      { 'org-a': ['repositories-probe'] },
      { AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS: '300' },
    );
    await host.ready;
    expect(queries(host.lines)).toHaveLength(1);
    expect(host.frames('repositories-probe', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', error: 'unavailable' },
    ]);
  });
});
