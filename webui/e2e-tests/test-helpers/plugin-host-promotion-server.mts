// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A standalone plugin-host server for the PMON-M2 WebUI e2e test
 * (`tests/plugin-promotion-monitor.spec.ts`), in the pattern of
 * `plugin-host-server.mts` (the X7a one).
 *
 * It runs two reference plugins over REAL `worker_threads` in the
 * `LiveServiceHost`: the promotion monitor (`js-libs/plugin-host/plugins/
 * promotion-monitor`), configured through the host's plugin options (protocol
 * 1.2) with the 99 repositories of the 2026-11-04 capture and a 10 min refresh
 * interval, and `hello-panel`, a panel with no placement hint. The monitor
 * reads GitHub through `forge.provider@1.1`, which the host answers from the
 * recorded GitHub responses (`AH_PLUGIN_HTTP_FIXTURES`: its recorded
 * `core:github`, `js-libs/plugin-host/src/core-services.ts`, and the capture
 * clock, the plugin's `fixture-reader.mjs`), so no network is used.
 *
 * It serves the host's `panel/web/frame` output over the wire the production
 * `ah-rest-server` relay uses (`ah_plugin_protocol::relay::web_frame_to_sse`):
 *
 *   - `GET  /frames`: an SSE stream of `plugin.panel.web.frame` events,
 *     `{ contributionId, html, morph }` plus `span` when the frame carries
 *     one (the host copies `span: "row"` from the panel's declaration);
 *   - `POST /event`: a `contribution/event` from the browser runtime, forwarded
 *     to the plugin that owns the contribution, whose next frame streams back.
 *
 * It announces its port on stdout (`PLUGIN_HOST_PORT=<port>`) and shuts its
 * workers down on SIGTERM / SIGINT.
 */

import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { fileURLToPath } from 'node:url';
import { CapabilityBroker } from '../../../js-libs/plugin-host/src/capabilities.ts';
import {
  LiveServiceHost,
  type CollectedFrame,
} from '../../../js-libs/plugin-host/src/live-services.ts';
import type { ContributionEvent } from '../../../js-libs/plugin-host/src/plugin-api.ts';

const WEB_FRAME_EVENT = 'plugin.panel.web.frame';
const TENANT = 't1';
const PLUGINS = ['hello-panel', 'promotion-monitor'];

const pluginDir = (name: string): string =>
  fileURLToPath(new URL(`../../../js-libs/plugin-host/plugins/${name}`, import.meta.url));
const fixtures = (path: string): string =>
  fileURLToPath(
    new URL(
      `../../../js-libs/plugin-host/tests/fixtures/promotion-monitor/${path}`,
      import.meta.url,
    ),
  );

/** The capture's repositories, in batch order. */
function capturedRepos(): string[] {
  const index = JSON.parse(readFileSync(fixtures('captured-2026-11-04/index.json'), 'utf8')) as {
    batches: { repos: string[] }[];
  };
  return index.batches.flatMap(b => b.repos);
}

const CORS_HEADERS: Record<string, string> = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
  'Access-Control-Allow-Headers': 'Content-Type',
};

/** A web frame as the relay's SSE payload. */
function payload(frame: CollectedFrame): string {
  return JSON.stringify({
    contributionId: frame.contributionId,
    html: frame.html ?? '',
    morph: 'outer',
    ...(frame.span !== undefined ? { span: frame.span } : {}),
  });
}

async function main(): Promise<void> {
  // The host offers its recorded `core:github` over the capture, and the
  // workers inherit this environment: the monitor classifies at its clock.
  process.env['AH_PLUGIN_HTTP_FIXTURES'] = fixtures('live');

  const caps = new CapabilityBroker();
  for (const id of PLUGINS) {
    const manifest = JSON.parse(readFileSync(`${pluginDir(id)}/ah-plugin.json`, 'utf8')) as {
      capabilities?: Record<string, unknown>;
    };
    caps.installFromManifest(TENANT, id, manifest.capabilities ?? {});
  }

  const latest = new Map<string, CollectedFrame>();
  const clients = new Set<ServerResponse>();
  const send = (res: ServerResponse, frame: CollectedFrame): void => {
    res.write(`event: ${WEB_FRAME_EVENT}\n`);
    res.write(`data: ${payload(frame)}\n\n`);
  };
  const broadcast = (frame: CollectedFrame): void => {
    if (frame.html === undefined) return;
    latest.set(frame.contributionId, frame);
    for (const res of clients) send(res, frame);
  };

  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (_pluginId, frame) => broadcast(frame),
  });
  host.setConfiguredOptions(TENANT, 'promotion-monitor', {
    repos: capturedRepos(),
    'refresh-interval': '10m',
  });
  for (const id of PLUGINS) await host.startConsumer(pluginDir(id), TENANT);

  const readBody = (req: IncomingMessage): Promise<string> =>
    new Promise(resolve => {
      let body = '';
      req.on('data', chunk => (body += chunk));
      req.on('end', () => resolve(body));
    });

  const server = createServer(async (req, res) => {
    const url = req.url ?? '';
    if (req.method === 'OPTIONS') {
      res.writeHead(204, CORS_HEADERS);
      res.end();
      return;
    }
    if (req.method === 'GET' && url.startsWith('/frames')) {
      res.writeHead(200, {
        ...CORS_HEADERS,
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      res.write(`retry: 1000\n\n`);
      for (const frame of latest.values()) send(res, frame);
      clients.add(res);
      req.on('close', () => clients.delete(res));
      return;
    }
    if (req.method === 'POST' && url.startsWith('/event')) {
      try {
        const parsed = JSON.parse(await readBody(req)) as Partial<ContributionEvent>;
        const id = typeof parsed?.contributionId === 'string' ? parsed.contributionId : '';
        const plugin = id.split(':')[0] ?? '';
        if (PLUGINS.includes(plugin)) {
          host.sendConsumerEvent(
            plugin,
            {
              contributionId: id,
              surface: 'web',
              type: String(parsed.type ?? 'action'),
              name: parsed.name,
              value: parsed.value,
            },
            TENANT,
          );
        }
        res.writeHead(202, CORS_HEADERS);
        res.end('{"accepted":true}');
      } catch (err) {
        res.writeHead(400, CORS_HEADERS);
        res.end(String(err));
      }
      return;
    }
    res.writeHead(404, CORS_HEADERS);
    res.end();
  });

  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const addr = server.address();
  const port = typeof addr === 'object' && addr ? addr.port : 0;
  process.stdout.write(`PLUGIN_HOST_PORT=${port}\n`);

  const shutdown = async (): Promise<void> => {
    for (const res of clients) res.end();
    server.close();
    await host.shutdown();
    process.exit(0);
  };
  process.on('SIGTERM', () => void shutdown());
  process.on('SIGINT', () => void shutdown());
}

main().catch(err => {
  process.stderr.write(`plugin-host-promotion-server failed: ${String(err)}\n`);
  process.exit(1);
});
