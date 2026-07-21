// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A standalone plugin-host server for the X7a WebUI e2e test.
 *
 * It runs the REAL X5 `repo-stats` worked example over REAL `worker_threads`
 * (the aggregator composing the `github` + `ci-x` provider workers through the
 * host broker) and exposes the host's `panel/web/frame` output to the browser
 * over exactly the wire the production `ah-rest-server` relay uses:
 *
 *   - `GET  /frames` — a multiplexed SSE stream of `plugin.panel.web.frame`
 *     events (`{ contributionId, html, morph }`), demuxed by contribution id on
 *     the client, matching `ah_plugin_protocol::relay::WEB_FRAME_EVENT`.
 *   - `POST /event`  — a `contribution/event` from the browser runtime, forwarded
 *     to the still-live consumer worker (the LiveView round-trip), whose new
 *     frame is streamed straight back out on `/frames`.
 *
 * Plugin code runs ONLY here (in the host / its workers), never in the browser —
 * the browser receives host-mediated HTML frames. This process stands in for the
 * server-side plugin host; the WebUI dev harness's Rust mock cannot run the
 * Node worker-thread host itself. It is launched as a child process by the spec
 * (via `tsx`), announces its port on stdout, and shuts its workers down on
 * SIGTERM/SIGINT.
 */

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
const SECRET = 'ghp_provider_only_secret';

function pluginDir(name: string): string {
  return fileURLToPath(
    new URL(`../../../js-libs/plugin-host/tests/fixtures/plugins-live-x5/${name}`, import.meta.url),
  );
}

/** Install every plugin the worked example uses (mirrors repo-stats-live.test.ts). */
function brokerWithInstalls(): CapabilityBroker {
  const caps = new CapabilityBroker();
  caps.installFromManifest(TENANT, 'repo-stats', { data: ['read'], timeseries: true });
  caps.installFromManifest(TENANT, 'github', {
    network: ['api.github.com'],
    secrets: ['forge_token'],
  });
  caps.installFromManifest(TENANT, 'ci-x', { network: ['ci.example.com'], secrets: ['ci_token'] });
  return caps;
}

const CORS_HEADERS: Record<string, string> = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
  'Access-Control-Allow-Headers': 'Content-Type',
};

async function main(): Promise<void> {
  const caps = brokerWithInstalls();

  // The latest frame per contribution, so a browser that connects AFTER
  // activation still gets the current panel; plus the live SSE subscribers.
  const latest = new Map<string, CollectedFrame>();
  const clients = new Set<ServerResponse>();

  const broadcast = (frame: CollectedFrame): void => {
    latest.set(frame.contributionId, frame);
    const data = JSON.stringify({
      contributionId: frame.contributionId,
      html: frame.html ?? '',
      morph: 'outer',
    });
    for (const res of clients) {
      res.write(`event: ${WEB_FRAME_EVENT}\n`);
      res.write(`data: ${data}\n\n`);
    }
  };

  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (_pluginId, frame) => broadcast(frame),
  });
  host.setSecret(TENANT, 'forge_token', SECRET);
  host.setSecret(TENANT, 'ci_token', 'ci_secret');

  // Real, separate worker threads exchanging real brokered service/invoke calls.
  await host.startProvider(pluginDir('github'), TENANT);
  await host.startProvider(pluginDir('ci-x'), TENANT);
  await host.startConsumer(pluginDir('repo-stats'), TENANT);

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
      // Replay the current frame(s) so a late subscriber renders immediately.
      for (const frame of latest.values()) {
        res.write(`event: ${WEB_FRAME_EVENT}\n`);
        res.write(
          `data: ${JSON.stringify({
            contributionId: frame.contributionId,
            html: frame.html ?? '',
            morph: 'outer',
          })}\n\n`,
        );
      }
      clients.add(res);
      req.on('close', () => clients.delete(res));
      return;
    }

    if (req.method === 'POST' && url.startsWith('/event')) {
      try {
        const parsed = JSON.parse(await readBody(req)) as Partial<ContributionEvent>;
        if (parsed && typeof parsed.contributionId === 'string') {
          host.sendConsumerEvent('repo-stats', {
            contributionId: parsed.contributionId,
            surface: 'web',
            type: String(parsed.type ?? 'action'),
            name: parsed.name,
            value: parsed.value,
          });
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
  // The spec scans stdout for this line.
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
  process.stderr.write(`plugin-host-server failed: ${String(err)}\n`);
  process.exit(1);
});
