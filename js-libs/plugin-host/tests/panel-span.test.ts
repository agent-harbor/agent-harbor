// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * "host copies span into web frames and the relay carries it" (PMON-M2,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org; PF-AREQ1 in
 * specs/Plugin-Framework.md).
 *
 * The `span-panels` fixture plugin declares `span` per panel in its manifest and
 * at `registerPanel`, with understood, unknown and absent values, and pushes two
 * web frames per panel. Every host path that emits web frames is driven with real
 * worker threads: the batch {@link PluginHost}, the {@link LiveServiceHost} the
 * deployed server's host runs on, the {@link LiveSession}, and the `serve.ts`
 * process itself (its NDJSON stdout, as `ah-rest-server` reads it). A panel that
 * declares `span: "row"` (in either place) has it on every frame; one with another
 * value or none has no `span` key. The promotion monitor's own manifest is checked
 * the same way. The Rust relay half is `web_frame_to_sse_carries_span` in
 * `crates/ah-plugin-protocol/src/relay.rs`.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { spawn } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PluginHost } from '../src/host.js';
import { LiveSession, defaultLiveWorkerFactory, DEFAULT_BUDGET } from '../src/live-host.js';
import { LiveServiceHost } from '../src/live-services.js';
import { CapabilityBroker } from '../src/capabilities.js';
import { PanelSpans, panelSpan } from '../src/panel-span.js';
import { validateMessage } from '../src/protocol.js';
import { fixturePluginsDir, referencePluginsDir } from './helpers.js';

// Real worker threads and a child process on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const ENABLED = { experimental: { plugins: true } };
const SPAN_DIR = fixturePluginsDir('plugins-span');
const PLUGIN_DIR = join(SPAN_DIR, 'span-panels');

/** The span every frame of each fixture panel must carry (`undefined`: no key). */
const EXPECTED: Record<string, 'row' | undefined> = {
  'span-panels:manifest-row': 'row',
  'span-panels:registered-row': 'row',
  'span-panels:unknown-string': undefined,
  'span-panels:unknown-number': undefined,
  'span-panels:none': undefined,
};

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-panel-span-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

/** A web frame as any host path hands it on: its contribution and its params. */
interface Frame {
  contributionId: string;
  params: Record<string, unknown>;
}

/**
 * Check frames against {@link EXPECTED}: two per panel, and on each exactly the
 * expected `span` (the key absent, not `undefined`, when there is none).
 */
function expectSpans(frames: Frame[]): void {
  for (const f of frames) log(`${f.contributionId}: ${JSON.stringify(f.params)}`);
  for (const [cid, span] of Object.entries(EXPECTED)) {
    const mine = frames.filter(f => f.contributionId === cid);
    expect(mine, cid).toHaveLength(2);
    for (const f of mine) {
      if (span) expect(f.params['span'], cid).toBe(span);
      else expect(Object.hasOwn(f.params, 'span'), `${cid} has no span key`).toBe(false);
    }
  }
}

describe('panelSpan: only "row" is understood', () => {
  it('reads "row" and ignores every other value', () => {
    expect(panelSpan({ span: 'row' })).toBe('row');
    for (const other of [{ span: 'column' }, { span: 2 }, { span: null }, { span: {} }, {}]) {
      expect(panelSpan(other), JSON.stringify(other)).toBeUndefined();
    }
    for (const notObject of [undefined, null, 'row', 2])
      expect(panelSpan(notObject)).toBeUndefined();
  });

  it('a registration with an understood span overrides the manifest; an ignored one does not', () => {
    const spans = new PanelSpans('p', {
      contributes: { panels: [{ id: 'a', span: 'row' }, { id: 'b' }, 'not-a-panel', null] },
    });
    expect(spans.spanOf('p:a')).toBe('row');
    expect(spans.spanOf('p:b')).toBeUndefined();
    spans.register({ id: 'a', span: 'column' });
    spans.register({ id: 'b', span: 'row' });
    expect(spans.spanOf('p:a'), 'an ignored value is treated as absent').toBe('row');
    expect(spans.spanOf('p:b')).toBe('row');
    // A malformed manifest or registration declares nothing and throws nothing.
    expect(new PanelSpans('p', { contributes: { panels: 'x' } }).spanOf('p:a')).toBeUndefined();
    spans.register(null);
    spans.register({ span: 'row' });
  });
});

describe('host copies span into web frames and the relay carries it', () => {
  it('PluginHost (batch): webFrameMessages', async () => {
    const host = new PluginHost({ config: ENABLED, pluginsDir: SPAN_DIR });
    await host.load();
    const messages = host.webFrameMessages();
    for (const m of messages) expect(validateMessage(m).valid).toBe(true);
    expectSpans(
      messages.map(m => {
        const params = m.params as Record<string, unknown>;
        return { contributionId: String(params['contributionId']), params };
      }),
    );
  });

  it('LiveServiceHost (the deployed host): onConsumerFrame', async () => {
    const frames: Frame[] = [];
    const host = new LiveServiceHost({
      caps: new CapabilityBroker(),
      onConsumerFrame: (_plugin, frame) =>
        frames.push({
          contributionId: frame.contributionId,
          params: frame as unknown as Record<string, unknown>,
        }),
    });
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
    } finally {
      await host.shutdown();
    }
    expectSpans(frames);
  });

  it('LiveSession: onFrame', async () => {
    const frames: Frame[] = [];
    const session = new LiveSession({
      discovered: {
        dir: PLUGIN_DIR,
        manifest: JSON.parse(readFileSync(join(PLUGIN_DIR, 'ah-plugin.json'), 'utf8')),
      },
      clock: { nowMs: 0, nowIso: '1970-01-01T00:00:00Z', seed: 0 },
      workerFactory: defaultLiveWorkerFactory(),
      budget: DEFAULT_BUDGET,
      onFrame: f =>
        frames.push({
          contributionId: f.contributionId,
          params: f as unknown as Record<string, unknown>,
        }),
    });
    try {
      await session.start();
    } finally {
      session.stop();
    }
    expectSpans(frames);
  });

  it('serve.ts: the NDJSON panel/web/frame lines ah-rest-server reads', async () => {
    const repo = fileURLToPath(new URL('../../../', import.meta.url));
    const tsx = join(repo, 'node_modules/.bin/tsx');
    expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
    const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
      env: { ...process.env, AH_PLUGIN_HOST_PLUGINS_DIR: SPAN_DIR },
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
    const frames: Frame[] = [];
    try {
      await new Promise<void>((resolve, reject) => {
        child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
        createInterface({ input: child.stdout }).on('line', line => {
          const msg = JSON.parse(line) as { method: string; params: Record<string, unknown> };
          if (msg.method === 'panel/web/frame') {
            frames.push({
              contributionId: String(msg.params['contributionId']),
              params: msg.params,
            });
          } else if (msg.method === 'ready') {
            resolve();
          }
        });
      });
    } finally {
      child.kill('SIGTERM');
    }
    for (const f of frames) {
      expect(validateMessage({ method: 'panel/web/frame', params: f.params }).valid).toBe(true);
    }
    expectSpans(frames);
  });
});

describe('the promotion monitor asks for the whole row', () => {
  it('its manifest declares span "row" and its web frames carry it', async () => {
    const host = new PluginHost({ config: ENABLED, pluginsDir: referencePluginsDir() });
    await host.load();
    const monitor = host.loadedPlugins().find(p => p.manifest.id === 'promotion-monitor');
    expect(monitor, 'the promotion monitor loads').toBeDefined();
    const contributes = monitor!.manifest['contributes'] as { panels: Record<string, unknown>[] };
    expect(contributes.panels).toEqual([
      expect.objectContaining({ id: 'promotions', span: 'row' }),
    ]);
    const frames = host
      .webFrameMessages()
      .map(m => m.params as Record<string, unknown>)
      .filter(p => p['contributionId'] === 'promotion-monitor:promotions');
    log(`promotion-monitor frames: ${frames.length}`);
    expect(frames.length).toBeGreaterThan(0);
    for (const p of frames) expect(p['span']).toBe('row');
    // The other reference plugin declares no span and gets none.
    const hello = host
      .webFrameMessages()
      .map(m => m.params as Record<string, unknown>)
      .filter(p => p['contributionId'] === 'hello-panel:hello');
    expect(hello.length).toBeGreaterThan(0);
    for (const p of hello) expect(Object.hasOwn(p, 'span')).toBe(false);
  });
});
