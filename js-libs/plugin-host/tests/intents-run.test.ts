// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A plugin's intent request on the host side (protocol 1.5,
 * specs/Intents.md § Capabilities, "Using", D5):
 *
 * - `ctx.intents.run` in real worker threads (`LiveServiceHost` over the
 *   `plugins-intents` fixtures) reaches the host's intents source for a
 *   tenant-tier worker, with that worker's own tenant, its URL and the viewer
 *   it named; the core's refusal reaches the plugin with its code;
 * - the host refuses before asking: a shared-tier worker (`not-granted`), a
 *   URL that is not `agent-harbor://` or is longer than 2048 bytes and a
 *   viewer that is not a viewer id (`invalid`), and with no source
 *   (`unavailable`);
 * - the round-trip (`CoreRoundTrip`) accepts an answer only for a pending
 *   request of the same tenant and plugin, and answers `unavailable` at the
 *   timeout;
 * - the real `serve.ts` writes a tenant-tagged `intent/run` line that the
 *   shared schema accepts and applies the `intent/result` line the test (in
 *   the core's place) writes back.
 *
 * No mocks of the host: real worker threads and a real `serve.ts` process. The
 * test plays only the core, whose grant check is the core's own test.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { appendFileSync, existsSync, mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CapabilityBroker } from '../src/capabilities.js';
import { CoreRoundTrip } from '../src/core-round-trip.js';
import {
  LiveServiceHost,
  type CollectedFrame,
  type FrameOrigin,
  type IntentAnswer,
  type IntentRequest,
} from '../src/live-services.js';
import { validateMessage } from '../src/protocol.js';
import { fixturePluginsDir } from './helpers.js';

vi.setConfig({ testTimeout: 60_000 });

let logPath = '';
let failed = false;
const cleanups: (() => void)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-intents-run-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  for (const c of cleanups.splice(0)) c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

const DIR = fixturePluginsDir('plugins-intents');
const PROBE = join(DIR, 'intents-probe');
const SHARED = join(DIR, 'intents-shared');
const POPUP = 'agent-harbor://session/01JDX7Q3ABCDEF/popup/cost';
const VIEWER = 'v-3f9c2a7e51b04d6c8a1e0b7d2c4f6a90';

/** What a probe frame says: its tenant, which run, and the outcome. */
type ProbeFrame = { tenant: string; run: number; ok?: boolean; error?: string };

function parseProbe(html: string): ProbeFrame {
  const attr = (name: string) => new RegExp(`${name}="([^"]*)"`).exec(html)?.[1];
  const error = attr('data-error');
  return {
    tenant: attr('data-tenant') ?? '',
    run: Number(attr('data-run') ?? -1),
    ...(attr('data-ok') === 'true' ? { ok: true } : {}),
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

/** A live host over the fixtures with a recording intents source. */
function liveHost(source?: (r: IntentRequest) => Promise<IntentAnswer>) {
  const frames: { origin: FrameOrigin; plugin: string; frame: ProbeFrame }[] = [];
  const requests: IntentRequest[] = [];
  const host = new LiveServiceHost({
    caps: new CapabilityBroker(),
    onConsumerFrame: (plugin, frame: CollectedFrame, origin) => {
      log(`frame ${plugin} ${origin.scope}/${origin.tenant ?? '-'}: ${frame.html}`);
      frames.push({ origin, plugin, frame: parseProbe(frame.html ?? '') });
    },
    ...(source
      ? {
          intentsSource: async (r: IntentRequest) => {
            log(`source asked: ${JSON.stringify(r)}`);
            requests.push(r);
            return source(r);
          },
        }
      : {}),
  });
  cleanups.push(() => void host.shutdown());
  const run = (plugin: string, tenant: string | undefined, value: unknown) =>
    host.sendConsumerEvent(
      plugin,
      { contributionId: `${plugin}:panel`, surface: 'web', type: 'action', name: 'run', value },
      tenant,
    );
  const outcome = (plugin: string, n: number) =>
    frames.find(f => f.plugin === plugin && f.frame.run === n)?.frame;
  return { host, frames, requests, run, outcome };
}

describe('ctx.intents.run in live workers', () => {
  it('asks the source with the worker tenant, the URL and the viewer, and carries its answer', async () => {
    const answers: IntentAnswer[] = [
      { ok: true },
      { ok: false, code: 'not-granted', error: 'intents-probe: not allowed to switch accounts' },
    ];
    const live = liveHost(async () => answers.shift()!);
    await live.host.startConsumer(PROBE, 'org-a');
    live.run('intents-probe', 'org-a', { url: POPUP, viewer: VIEWER });
    await until(() => live.outcome('intents-probe', 1) !== undefined, 'the first run');
    expect(live.outcome('intents-probe', 1)).toEqual({ tenant: 'org-a', run: 1, ok: true });
    live.run('intents-probe', 'org-a', { url: 'agent-harbor://account/switch?session=01JDX7Q3' });
    await until(() => live.outcome('intents-probe', 2) !== undefined, 'the second run');
    expect(live.outcome('intents-probe', 2)).toEqual({
      tenant: 'org-a',
      run: 2,
      error: 'not-granted',
    });
    expect(live.requests).toEqual([
      { pluginId: 'intents-probe', tenant: 'org-a', url: POPUP, viewer: VIEWER },
      {
        pluginId: 'intents-probe',
        tenant: 'org-a',
        url: 'agent-harbor://account/switch?session=01JDX7Q3',
      },
    ]);
  });

  it('refuses a shared-tier worker, a bad URL or viewer, and without a source, asking nothing', async () => {
    const live = liveHost(async () => ({ ok: true }));
    await live.host.startConsumer(SHARED, undefined, 'shared');
    await live.host.startConsumer(PROBE, 'org-a');
    live.run('intents-shared', undefined, { url: POPUP });
    for (const value of [
      { url: 'https://example.com/' },
      { url: `agent-harbor://task/${'a'.repeat(2048)}` },
      { url: 42 },
      { url: POPUP, viewer: 'not a viewer id!' },
    ]) {
      live.run('intents-probe', 'org-a', value);
    }
    await until(() => live.outcome('intents-shared', 1) !== undefined, 'the shared run');
    await until(() => live.outcome('intents-probe', 4) !== undefined, 'the four runs');
    expect(live.outcome('intents-shared', 1)?.error).toBe('not-granted');
    expect([1, 2, 3, 4].map(n => live.outcome('intents-probe', n)?.error)).toEqual([
      'invalid',
      'invalid',
      'invalid',
      'invalid',
    ]);
    expect(live.requests, 'nothing reached the core').toEqual([]);

    const bare = liveHost();
    await bare.host.startConsumer(PROBE, 'org-a');
    bare.run('intents-probe', 'org-a', { url: POPUP });
    await until(() => bare.outcome('intents-probe', 1) !== undefined, 'the run without a source');
    expect(bare.outcome('intents-probe', 1)?.error).toBe('unavailable');
  });
});

describe('the core round-trip', () => {
  type Answer = { ok: boolean; via?: string };
  const spec = {
    requestMethod: 'intent/run',
    resultMethod: 'intent/result',
    params: (r: IntentRequest) => ({ url: r.url }),
    answerOf: (p: Record<string, unknown>): Answer => ({ ok: p['ok'] === true, via: 'core' }),
    timeoutAnswer: (): Answer => ({ ok: false, via: 'timeout' }),
  };

  it('settles a request only from its own tenant and plugin, and times out', async () => {
    const lines: { method: string; params: Record<string, unknown>; tenant: string }[] = [];
    const errors: string[] = [];
    const trip = new CoreRoundTrip(
      spec,
      {
        emit: (method, params, routing) => lines.push({ method, params, tenant: routing.tenant }),
        logErr: message => errors.push(message),
      },
      200,
    );
    const asked = trip.ask({ pluginId: 'p', tenant: 'org-a', url: POPUP });
    expect(lines).toHaveLength(1);
    const requestId = lines[0]!.params['requestId'];
    expect(lines[0]).toMatchObject({
      method: 'intent/run',
      tenant: 'org-a',
      params: { plugin: 'p', url: POPUP },
    });
    trip.answer({ tenant: 'org-b', params: { requestId, plugin: 'p', ok: true } });
    trip.answer({ tenant: 'org-a', params: { requestId, plugin: 'q', ok: true } });
    trip.answer({ tenant: 'org-a', params: { requestId: 'nobody', plugin: 'p', ok: true } });
    expect(trip.waiting, 'none of the three settled it').toBe(1);
    expect(errors).toHaveLength(3);
    trip.answer({ tenant: 'org-a', params: { requestId, plugin: 'p', ok: true } });
    await expect(asked).resolves.toEqual({ ok: true, via: 'core' });
    // A replayed answer for a settled request is dropped.
    trip.answer({ tenant: 'org-a', params: { requestId, plugin: 'p', ok: true } });
    expect(errors).toHaveLength(4);

    await expect(trip.ask({ pluginId: 'p', tenant: 'org-a', url: POPUP })).resolves.toEqual({
      ok: false,
      via: 'timeout',
    });
    expect(trip.waiting).toBe(0);
  });
});

type Line = { method: string; tenant?: string; scope?: string; params: Record<string, unknown> };

describe('serve.ts asks the core', () => {
  it('writes a tenant-tagged intent/run and applies the core’s intent/result', async () => {
    const repo = fileURLToPath(new URL('../../../', import.meta.url));
    const tsx = join(repo, 'node_modules/.bin/tsx');
    expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
    const dir = mkdtempSync(join(tmpdir(), 'ah-intents-run-'));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    const enablement = join(dir, 'enablement.json');
    writeFileSync(enablement, JSON.stringify({ tenants: { 'org-a': ['intents-probe'] } }));
    const child: ChildProcessWithoutNullStreams = spawn(
      tsx,
      [fileURLToPath(new URL('../src/serve.ts', import.meta.url))],
      {
        env: {
          ...process.env,
          AH_PLUGIN_HOST_PLUGINS_DIR: DIR,
          AH_PLUGIN_HOST_ENABLEMENT_FILE: enablement,
        },
        stdio: ['pipe', 'pipe', 'pipe'],
      },
    );
    cleanups.push(() => child.kill('SIGTERM'));
    child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
    const lines: Line[] = [];
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line}`);
      lines.push(JSON.parse(line) as Line);
    });
    const send = (msg: unknown) => {
      log(`stdin: ${JSON.stringify(msg)}`);
      child.stdin.write(`${JSON.stringify(msg)}\n`);
    };
    const frames = () =>
      lines
        .filter(
          l =>
            l.method === 'panel/web/frame' && l.params['contributionId'] === 'intents-probe:panel',
        )
        .map(l => parseProbe(String(l.params['html'])));
    await until(() => lines.some(l => l.method === 'ready'), 'ready');

    send({
      method: 'contribution/event',
      tenant: 'org-a',
      params: {
        contributionId: 'intents-probe:panel',
        surface: 'web',
        event: { type: 'action', name: 'run', value: { url: POPUP, viewer: VIEWER } },
      },
    });
    const runs = () => lines.filter(l => l.method === 'intent/run');
    await until(() => runs().length === 1, 'the intent/run line');
    const [run] = runs();
    expect(validateMessage({ method: run!.method, params: run!.params })).toEqual({
      valid: true,
      errors: [],
    });
    expect(run).toMatchObject({
      scope: 'tenant',
      tenant: 'org-a',
      params: { plugin: 'intents-probe', url: POPUP, viewer: VIEWER },
    });
    const refused = {
      method: 'intent/result',
      tenant: 'org-a',
      params: {
        requestId: run!.params['requestId'],
        plugin: 'intents-probe',
        ok: false,
        error: {
          code: 'not-granted',
          message: 'intents-probe: not allowed to open a session popup',
        },
      },
    };
    expect(validateMessage({ method: refused.method, params: refused.params }).valid).toBe(true);
    send(refused);
    await until(() => frames().some(f => f.run === 1), 'the plugin’s outcome');
    expect(frames().find(f => f.run === 1)).toEqual({
      tenant: 'org-a',
      run: 1,
      error: 'not-granted',
    });
  });
});
