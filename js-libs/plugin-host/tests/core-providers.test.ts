// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Core providers in the live broker (protocol 1.4, specs/Plugin-Framework.md
 * § Services and Composition, "Core providers"; the operator's decision (2)
 * of 2026-11-22, PMON-M4): the server's `core:github` is offered to a
 * consumer that requires `forge.provider` at minor 1.1 or later, and its calls
 * go to the core service source with the asking worker's own tenant; a `^1`
 * consumer (written against 1.0) is offered none and is refused one by name
 * (`not-granted`); with no route to the core a call is `unavailable`; no
 * consumer receives a secret. Real worker threads (`LiveServiceHost`) run the
 * `plugins-core-forge` fixtures (README.md there); the core is the recorded
 * `core:github` over the 2026-11-04 capture, its requests logged.
 */

import { appendFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { CapabilityBroker } from '../src/capabilities.js';
import {
  CORE_GITHUB_DECL,
  type CoreServiceRequest,
  type CoreServiceSource,
  coreProvidersFromEnv,
  loadCapture,
  recordedCoreGithub,
} from '../src/core-services.js';
import { type CollectedFrame, type FrameOrigin, LiveServiceHost } from '../src/live-services.js';
import { fixturePluginsDir } from './helpers.js';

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
    `ah-plugin-host-core-providers-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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

// ---- the host -----------------------------------------------------------------

const DIR = fixturePluginsDir('plugins-core-forge');
const REFS = join(DIR, 'refs-consumer');
const CARET = join(DIR, 'caret-consumer');
const CAPTURE = loadCapture(
  fileURLToPath(
    new URL('./fixtures/promotion-monitor/captured-2026-11-04/index.json', import.meta.url),
  ),
);

type Probe = {
  tenant: string | null;
  providers: string[];
  result: { ok: boolean; value?: unknown; code?: string | null; message?: string };
  secret: string | null;
};

function liveHost(opts: { route: boolean }) {
  const frames: { plugin: string; origin: FrameOrigin; probe: Probe }[] = [];
  const requests: CoreServiceRequest[] = [];
  const recorded = recordedCoreGithub(CAPTURE);
  const source: CoreServiceSource = async request => {
    log(`core asked: ${JSON.stringify(request)}`);
    requests.push(request);
    return recorded(request);
  };
  const caps = new CapabilityBroker();
  const host = new LiveServiceHost({
    caps,
    coreProviders: [CORE_GITHUB_DECL],
    ...(opts.route ? { coreServiceSource: source } : {}),
    onConsumerFrame: (plugin, frame: CollectedFrame, origin) => {
      log(`frame ${plugin} ${origin.tenant ?? '-'}: ${frame.html}`);
      frames.push({ plugin, origin, probe: JSON.parse(frame.html ?? '{}') as Probe });
    },
  });
  cleanups.push(() => void host.shutdown());
  return { caps, host, frames, requests };
}

describe('core providers in the live broker', () => {
  it('offers core:github to a 1.1 consumer and calls it with the worker tenant', async () => {
    const { caps, host, frames, requests } = liveHost({ route: true });
    caps.installFromManifest('org-a', 'refs-consumer', {});
    caps.installFromManifest('org-b', 'refs-consumer', {});
    await host.startConsumer(REFS, 'org-a');
    await host.startConsumer(REFS, 'org-b');
    const of = (t: string) => frames.find(f => f.origin.tenant === t)!.probe;
    for (const tenant of ['org-a', 'org-b']) {
      expect(of(tenant), tenant).toEqual({
        tenant,
        providers: ['core:github'],
        // nim-faststreams: agents == dev in the capture.
        result: { ok: true, value: { aheadBy: 0, behindBy: 0 } },
        secret: null,
      });
    }
    // The core was asked once per worker, with that worker's own tenant.
    expect(requests.map(r => [r.tenant, r.pluginId, r.provider, r.interface, r.method])).toEqual([
      ['org-a', 'refs-consumer', 'core:github', 'forge.provider@1.1', 'compareRefs'],
      ['org-b', 'refs-consumer', 'core:github', 'forge.provider@1.1', 'compareRefs'],
    ]);
    expect(host.callLog().filter(c => c.provider === 'core:github')).toEqual([
      expect.objectContaining({ tenant: 'org-a', outcome: 'delivered' }),
      expect.objectContaining({ tenant: 'org-b', outcome: 'delivered' }),
    ]);
  });

  it('a ^1 consumer is offered no core provider and is refused one by name', async () => {
    const { caps, host, frames, requests } = liveHost({ route: true });
    caps.installFromManifest('org-a', 'caret-consumer', {});
    await host.startConsumer(CARET, 'org-a');
    const probe = frames.find(f => f.plugin === 'caret-consumer')!.probe;
    expect(probe.providers).toEqual([]);
    expect(probe.result).toMatchObject({ ok: false, code: 'not-granted' });
    expect(probe.result.message).toMatch(/minor 1 or later/);
    expect(requests).toEqual([]);
  });

  it('a core provider with no route to the core answers unavailable', async () => {
    const { caps, host, frames } = liveHost({ route: false });
    caps.installFromManifest('org-a', 'refs-consumer', {});
    await host.startConsumer(REFS, 'org-a');
    const probe = frames.find(f => f.plugin === 'refs-consumer')!.probe;
    expect(probe.providers).toEqual(['core:github']);
    expect(probe.result).toMatchObject({ ok: false, code: 'unavailable' });
  });

  it('reads the core providers the supervisor names, and only core ids', () => {
    expect(
      coreProvidersFromEnv({
        AH_PLUGIN_HOST_CORE_PROVIDERS: JSON.stringify([
          { id: 'core:github', interface: 'forge.provider@1.1', forge: 'github' },
          { id: 'github', interface: 'forge.provider@1.1' },
          { interface: 'forge.provider@1.1' },
        ]),
      }),
    ).toEqual([CORE_GITHUB_DECL]);
    expect(coreProvidersFromEnv({ AH_PLUGIN_HOST_CORE_PROVIDERS: 'not json' })).toEqual([]);
    expect(coreProvidersFromEnv({})).toEqual([]);
  });
});
