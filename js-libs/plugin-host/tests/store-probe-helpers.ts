// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The live host the `timeseries` and `storage` capability tests share: a real
 * `LiveServiceHost` with real worker threads over `fixtures/plugins-store`
 * (see its README.md), and a helper that sends one request to a probe worker
 * and waits for its answer frame.
 */

import { join } from 'node:path';
import { CapabilityBroker } from '../src/capabilities.js';
import { LiveServiceHost, type CollectedFrame, type FrameOrigin } from '../src/live-services.js';
import type { TimeseriesStore } from '../src/timeseries-store.js';
import { fixturePluginsDir } from './helpers.js';

export const STORE_DIR = fixturePluginsDir('plugins-store');
export const PROBE = join(STORE_DIR, 'store-probe');
export const OTHER = join(STORE_DIR, 'store-other');
export const NOGRANT = join(STORE_DIR, 'store-nogrant');
export const SHARED = join(STORE_DIR, 'store-shared');

/** One answer frame: the worker's tenant and scope, and its result or refusal code. */
export interface ProbeAnswer {
  tenant: string;
  scope: string;
  seq: number;
  result?: unknown;
  error?: string;
  message: string;
}

const unescape = (s: string) =>
  s
    .replace(/&quot;/g, '"')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');

export function parseAnswer(html: string): ProbeAnswer {
  const attr = (name: string) => {
    const m = new RegExp(`${name}="([^"]*)"`).exec(html)?.[1];
    return m === undefined ? undefined : unescape(m);
  };
  const result = attr('data-result');
  const error = attr('data-error');
  const message = unescape(/>([^<]*)<\/p>/.exec(html)?.[1] ?? '');
  return {
    tenant: attr('data-tenant') ?? '',
    scope: attr('data-scope') ?? '',
    seq: Number(attr('data-seq') ?? '-1'),
    ...(result !== undefined ? { result: JSON.parse(result) as unknown } : {}),
    ...(error !== undefined ? { error } : {}),
    message,
  };
}

/** The manifests' capabilities, as `serve.ts` installs them per tenant. */
export const GRANTS: Record<string, unknown> = {
  'store-probe': { timeseries: true, storage: ['dir'] },
  'store-other': { timeseries: true, storage: ['dir'] },
  'store-nogrant': { data: ['read'] },
  'store-shared': { timeseries: true, storage: ['dir'] },
};

/**
 * A live host whose state root is `stateRoot` (`null`: none), and a `call`
 * that sends one request to a running probe and resolves with its answer.
 */
export function storeHost(
  stateRoot: string | null,
  opts: { store?: TimeseriesStore; log?: (line: string) => void } = {},
) {
  const answers: { plugin: string; origin: FrameOrigin; answer: ProbeAnswer }[] = [];
  const caps = new CapabilityBroker();
  const host = new LiveServiceHost({
    caps,
    stateRoot,
    ...(opts.store ? { timeseriesStore: opts.store } : {}),
    onConsumerFrame: (plugin, frame: CollectedFrame, origin) => {
      opts.log?.(`frame ${plugin} ${origin.scope}/${origin.tenant ?? '-'}: ${frame.html}`);
      answers.push({ plugin, origin, answer: parseAnswer(frame.html ?? '') });
    },
  });

  /** Start a probe for a tenant (or the shared tier), installing its manifest grants. */
  const start = async (dir: string, plugin: string, tenant?: string): Promise<void> => {
    if (tenant === undefined) {
      caps.installSharedFromManifest(plugin, GRANTS[plugin]);
      await host.startConsumer(dir, undefined, 'shared');
    } else {
      caps.installFromManifest(tenant, plugin, GRANTS[plugin]);
      await host.startConsumer(dir, tenant);
    }
  };

  const seqs = new Map<string, number>();
  /** Send `req` to `plugin`'s worker of `tenant` and wait for its next answer. */
  const call = async (
    plugin: string,
    tenant: string | undefined,
    req: unknown,
  ): Promise<ProbeAnswer> => {
    const key = `${plugin}@${tenant ?? '-'}`;
    const seq = (seqs.get(key) ?? 0) + 1;
    seqs.set(key, seq);
    host.sendConsumerEvent(
      plugin,
      {
        contributionId: `${plugin}:panel`,
        surface: 'web',
        type: 'action',
        name: 'op',
        value: JSON.stringify(req),
      },
      tenant,
    );
    const deadline = Date.now() + 30_000;
    for (;;) {
      const hit = answers.find(
        a => a.plugin === plugin && a.origin.tenant === tenant && a.answer.seq === seq,
      );
      if (hit) return hit.answer;
      if (Date.now() > deadline) throw new Error(`no answer ${seq} from ${key}`);
      await new Promise(r => setTimeout(r, 5));
    }
  };

  return { caps, host, start, call, answers };
}
