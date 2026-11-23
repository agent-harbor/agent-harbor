// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The `sessions.read` capability on the host side (protocol 1.3,
 * specs/Plugin-Framework.md § Host Capabilities, "Sessions read"; the operator's
 * decision of 2026-11-22, milestones/2026-11-04-Promotion-Monitor.milestones.org
 * PMON-M3):
 *
 * - the grant is the manifest's explicit `"sessions": ["read"]`: `data.read`
 *   does not imply it, a shared-tier context is denied it, another tenant has
 *   no install of it (`CapabilityBroker`);
 * - `ctx.sessions.list` in real worker threads (`LiveServiceHost` over the
 *   `plugins-sessions` fixtures) reaches the host's session source only for a
 *   granted tenant-tier worker, with that worker's own tenant, and is refused
 *   with a `code` otherwise (`not-granted`, `shared-tier`, `invalid`,
 *   `unavailable` without a source);
 * - the real `serve.ts` asks the core with a `sessions/query` line tagged with
 *   the worker's tenant and applies the `sessions/result` line the test (in
 *   the core's place) writes back, during the plugin's activation; an answer
 *   for another tenant is dropped; a plugin without the grant sends no query;
 *   no answer within the timeout is `unavailable`.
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
  type CollectedFrame,
  type FrameOrigin,
  type SessionsAnswer,
  type SessionsRequest,
} from '../src/live-services.js';
import { requestedCapabilities } from '../src/marketplace.js';
import type { PluginSession } from '../src/plugin-api.js';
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
    `ah-plugin-host-sessions-read-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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

const DIR = fixturePluginsDir('plugins-sessions');
const PROBE = join(DIR, 'sessions-probe');
const NOGRANT = join(DIR, 'sessions-nogrant');
const SHARED = join(DIR, 'sessions-shared');

const session = (id: string, extra: Partial<PluginSession> = {}): PluginSession => ({
  id,
  status: 'running',
  awaitingInput: false,
  updatedAt: '2026-11-22T09:00:00Z',
  ...extra,
});

/** What a probe frame says: its tenant and scope, and the sessions or the refusal code. */
type ProbeFrame = { tenant: string; scope: string; sessions?: string[]; error?: string };

function parseProbe(html: string): ProbeFrame {
  const attr = (name: string) =>
    new RegExp(`${name}="([^"]*)"`)
      .exec(html)?.[1]
      ?.replace(/&quot;/g, '"')
      .replace(/&lt;/g, '<')
      .replace(/&gt;/g, '>')
      .replace(/&amp;/g, '&');
  const listed = attr('data-sessions');
  const error = attr('data-error');
  return {
    tenant: attr('data-tenant') ?? '',
    scope: attr('data-scope') ?? '',
    ...(listed !== undefined ? { sessions: listed === '' ? [] : listed.split(',') } : {}),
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

describe('sessions.read is its own explicit grant', () => {
  it('only "sessions": ["read"] grants it; data.read, the shared tier and another tenant do not', () => {
    expect(grantsFromManifest({ sessions: ['read'] }).sessionsRead).toBe(true);
    expect(grantsFromManifest({ data: ['read'] }).sessionsRead).toBe(false);
    expect(grantsFromManifest({ sessions: true }).sessionsRead).toBe(false);
    expect(grantsFromManifest({ sessions: ['write'] }).sessionsRead).toBe(false);

    const broker = new CapabilityBroker();
    broker.installFromManifest('t1', 'reader', { sessions: ['read'] });
    broker.installFromManifest('t1', 'data-only', { data: ['read'] });
    broker.installSharedFromManifest('reader', { sessions: ['read'] });
    const cap = { kind: 'sessions.read' } as const;
    expect(broker.authorize({ tenant: 't1', plugin: 'reader' }, cap).ok).toBe(true);
    const dataOnly = broker.authorize({ tenant: 't1', plugin: 'data-only' }, cap);
    expect(dataOnly).toMatchObject({ ok: false, reason: 'not-granted' });
    expect(broker.authorize({ plugin: 'reader' }, cap)).toMatchObject({
      ok: false,
      reason: 'shared-denied-tenant-resource',
    });
    expect(broker.authorize({ tenant: 't2', plugin: 'reader' }, cap)).toMatchObject({
      ok: false,
      reason: 'not-enabled-for-tenant',
    });
    // Install prompts for it on its own.
    expect(requestedCapabilities({ data: ['read'], sessions: ['read'] })).toEqual([
      'data.read',
      'sessions.read',
    ]);
  });
});

// ---- LiveServiceHost ----------------------------------------------------------

/** A live host over the fixtures with a recording session source. */
function liveHost(source?: (r: SessionsRequest) => Promise<SessionsAnswer>) {
  const frames: { origin: FrameOrigin; plugin: string; frame: ProbeFrame }[] = [];
  const requests: SessionsRequest[] = [];
  const caps = new CapabilityBroker();
  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (plugin, frame: CollectedFrame, origin) => {
      log(`frame ${plugin} ${origin.scope}/${origin.tenant ?? '-'}: ${frame.html}`);
      frames.push({ origin, plugin, frame: parseProbe(frame.html ?? '') });
    },
    ...(source
      ? {
          sessionsSource: async (r: SessionsRequest) => {
            log(`source asked: ${JSON.stringify(r)}`);
            requests.push(r);
            return source(r);
          },
        }
      : {}),
  });
  cleanups.push(() => void host.shutdown());
  return { caps, host, frames, requests };
}

const BY_TENANT: Record<string, PluginSession[]> = {
  'org-a': [
    session('a-1', { description: 'w@m', awaitingInput: true, host: 'h1' }),
    session('a-2'),
  ],
  'org-b': [session('b-1')],
};
const tenantSource = async (r: SessionsRequest): Promise<SessionsAnswer> => ({
  ok: true,
  sessions: BY_TENANT[r.tenant] ?? [],
});

describe('ctx.sessions.list in live workers', () => {
  it('a granted worker reads its own tenant only, and each tenant sees only its sessions', async () => {
    const { caps, host, frames, requests } = liveHost(tenantSource);
    const manifest = { sessions: ['read'] };
    caps.installFromManifest('org-a', 'sessions-probe', manifest);
    caps.installFromManifest('org-b', 'sessions-probe', manifest);
    await host.startConsumer(PROBE, 'org-a');
    await host.startConsumer(PROBE, 'org-b');
    // Activation awaited the first read, so its frame is there.
    const of = (t: string) => frames.filter(f => f.origin.tenant === t).map(f => f.frame);
    expect(of('org-a')).toEqual([
      {
        tenant: 'org-a',
        scope: 'tenant',
        sessions: ['a-1|running|awaiting|w@m|h1', 'a-2|running|idle||'],
      },
    ]);
    expect(of('org-b')).toEqual([
      { tenant: 'org-b', scope: 'tenant', sessions: ['b-1|running|idle||'] },
    ]);
    // The source was asked for each worker's own tenant, with its status filter.
    expect(requests).toEqual([
      { pluginId: 'sessions-probe', tenant: 'org-a', query: { status: 'running' } },
      { pluginId: 'sessions-probe', tenant: 'org-b', query: { status: 'running' } },
    ]);
    // A later read with no filter asks for every status.
    host.sendConsumerEvent(
      'sessions-probe',
      { contributionId: 'sessions-probe:panel', surface: 'web', type: 'action', name: 'list' },
      'org-b',
    );
    await until(() => requests.length === 3, 'the second read');
    expect(requests[2]).toEqual({ pluginId: 'sessions-probe', tenant: 'org-b', query: {} });
  });

  it('refuses without the grant, in the shared tier, for a bad status and without a source', async () => {
    const { caps, host, frames, requests } = liveHost(tenantSource);
    caps.installFromManifest('org-a', 'sessions-nogrant', { data: ['read'] });
    caps.installSharedFromManifest('sessions-shared', { sessions: ['read'] });
    caps.installFromManifest('org-a', 'sessions-probe', { sessions: ['read'] });
    await host.startConsumer(NOGRANT, 'org-a');
    await host.startConsumer(SHARED, undefined, 'shared');
    await host.startConsumer(PROBE, 'org-a');
    const last = (plugin: string) => frames.filter(f => f.plugin === plugin).at(-1)!.frame;
    expect(last('sessions-nogrant')).toEqual({
      tenant: 'org-a',
      scope: 'tenant',
      error: 'not-granted',
    });
    expect(last('sessions-shared')).toEqual({ tenant: '', scope: 'shared', error: 'shared-tier' });
    // A status that is not a status word is refused before the source is asked.
    host.sendConsumerEvent(
      'sessions-probe',
      {
        contributionId: 'sessions-probe:panel',
        surface: 'web',
        type: 'action',
        name: 'list',
        value: 'Running; drop',
      },
      'org-a',
    );
    await until(() => last('sessions-probe').error !== undefined, 'the invalid refusal');
    expect(last('sessions-probe').error).toBe('invalid');
    // Only the granted worker's valid read reached the source.
    expect(requests).toEqual([
      { pluginId: 'sessions-probe', tenant: 'org-a', query: { status: 'running' } },
    ]);

    // A host with no session source answers a granted plugin `unavailable`.
    const bare = liveHost();
    bare.caps.installFromManifest('org-a', 'sessions-probe', { sessions: ['read'] });
    await bare.host.startConsumer(PROBE, 'org-a');
    expect(bare.frames.at(-1)!.frame.error).toBe('unavailable');
  });

  it("the core's refusal reaches the plugin with its code", async () => {
    const { caps, host, frames } = liveHost(async () => ({
      ok: false,
      code: 'failed',
      error: 'reading the sessions failed',
    }));
    caps.installFromManifest('org-a', 'sessions-probe', { sessions: ['read'] });
    await host.startConsumer(PROBE, 'org-a');
    expect(frames.at(-1)!.frame.error).toBe('failed');
  });
});

// ---- serve.ts -------------------------------------------------------------------

type Line = { method: string; tenant?: string; scope?: string; params: Record<string, unknown> };

/** The real host process over the fixtures, the test playing the core. */
function serveSessions(
  tenants: Record<string, string[]>,
  env: Record<string, string> = {},
): {
  child: ChildProcessWithoutNullStreams;
  lines: Line[];
  frames: (plugin: string, tenant?: string) => ProbeFrame[];
  ready: Promise<void>;
  send: (msg: unknown) => void;
} {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const dir = mkdtempSync(join(tmpdir(), 'ah-sessions-read-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  const enablement = join(dir, 'enablement.json');
  writeFileSync(enablement, JSON.stringify({ tenants }));
  const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
    env: {
      ...process.env,
      AH_PLUGIN_HOST_PLUGINS_DIR: DIR,
      AH_PLUGIN_HOST_ENABLEMENT_FILE: enablement,
      ...env,
    },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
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
  return { child, lines, frames, ready, send };
}

const queries = (lines: Line[]) => lines.filter(l => l.method === 'sessions/query');

describe('serve.ts asks the core for a granted plugin', () => {
  it('a tenant-tagged sessions/query, answered by the core during activation', async () => {
    const host = serveSessions({ 'org-a': ['sessions-probe', 'sessions-nogrant'] });
    await until(() => queries(host.lines).length === 1, 'the sessions/query line');
    const [q] = queries(host.lines);
    // The wire shape: the shared schema's sessions/query, tagged with the tenant.
    expect(validateMessage({ method: q!.method, params: q!.params })).toEqual({
      valid: true,
      errors: [],
    });
    expect(q).toMatchObject({
      scope: 'tenant',
      tenant: 'org-a',
      params: { plugin: 'sessions-probe', status: 'running' },
    });
    const requestId = String(q!.params['requestId']);
    // An answer naming another tenant is dropped; the right one is applied.
    host.send({
      method: 'sessions/result',
      tenant: 'org-b',
      params: { requestId, plugin: 'sessions-probe', sessions: [session('b-1')] },
    });
    const result = {
      method: 'sessions/result',
      tenant: 'org-a',
      params: {
        requestId,
        plugin: 'sessions-probe',
        sessions: [
          // A field the capability does not define (as if a core leaked the
          // prompt) never reaches the plugin: the host keeps only its fields.
          {
            ...session('a-1', { awaitingInput: true, host: 'h1', description: 'w@m' }),
            prompt: 'p',
          },
          { id: 7 },
        ],
      },
    };
    expect(validateMessage({ method: result.method, params: result.params }).valid).toBe(false);
    host.send(result);
    await host.ready;
    // The malformed entry was dropped; the session came through with its fields.
    expect(host.frames('sessions-probe', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', sessions: ['a-1|running|awaiting|w@m|h1'] },
    ]);
    const probeHtml = host.lines
      .filter(
        l =>
          l.method === 'panel/web/frame' && l.params['contributionId'] === 'sessions-probe:panel',
      )
      .map(l => String(l.params['html']));
    expect(probeHtml).toHaveLength(1);
    expect(probeHtml[0]).toContain(
      'data-fields="awaitingInput,description,host,id,status,updatedAt"',
    );
    // The plugin without the grant was refused by the host: no query of its own.
    expect(host.frames('sessions-nogrant', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', error: 'not-granted' },
    ]);
    expect(queries(host.lines)).toHaveLength(1);

    // A refusal from the core reaches the plugin with its code.
    host.send({
      method: 'contribution/event',
      tenant: 'org-a',
      params: {
        contributionId: 'sessions-probe:panel',
        surface: 'web',
        event: { type: 'action', name: 'list' },
      },
    });
    await until(() => queries(host.lines).length === 2, 'the second query');
    const second = queries(host.lines)[1]!;
    expect(second.params['status']).toBeUndefined();
    host.send({
      method: 'sessions/result',
      tenant: 'org-a',
      params: {
        requestId: second.params['requestId'],
        plugin: 'sessions-probe',
        error: { code: 'failed', message: 'reading the sessions failed' },
      },
    });
    await until(() => host.frames('sessions-probe').length === 2, 'the refused read');
    expect(host.frames('sessions-probe').at(-1)!.error).toBe('failed');
  });

  it('no answer within the timeout is unavailable', async () => {
    const host = serveSessions(
      { 'org-a': ['sessions-probe'] },
      { AH_PLUGIN_HOST_SESSIONS_TIMEOUT_MS: '300' },
    );
    await host.ready;
    expect(queries(host.lines)).toHaveLength(1);
    expect(host.frames('sessions-probe', 'org-a')).toEqual([
      { tenant: 'org-a', scope: 'tenant', error: 'unavailable' },
    ]);
  });
});
