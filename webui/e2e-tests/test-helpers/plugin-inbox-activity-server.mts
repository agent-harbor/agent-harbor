// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A standalone plugin-host server for the X7b WebUI e2e test (dashboard inbox
 * cards + commercial activity-feed cards).
 *
 * It runs REAL plugin workers over REAL `worker_threads` and exposes their
 * host-owned card snapshots to the browser over exactly the wire the production
 * `ah-rest-server` routes use (see crates/ah-rest-server/src/plugin_frames.rs +
 * tests/plugin_inbox_activity_route.rs, which prove those routes serve the frozen
 * `plugin.inbox.state` / `plugin.activity.state` snapshot format):
 *
 *   - `GET  /inbox`    — SSE of `plugin.inbox.state` host-ordered inbox card
 *     snapshots. The items come from the REAL X5 `repo-stats` worked example
 *     (github + ci-x providers composed over the broker), whose consumer upserts
 *     actionable inbox items; the host seeds one agent task card too, so the
 *     coexistence ordering (agent-before-plugin) + attribution is exercised.
 *   - `GET  /activity` — SSE of `plugin.activity.state` host-ordered, sanitized
 *     activity card snapshots. Served ONLY on a commercial deployment; on OSS the
 *     `work-activity` commercial plugin is never loaded and the route is 404.
 *   - `POST /event`    — an inbox action click; the host applies the closed
 *     action vocabulary's terminal semantics (dismiss → item drops out) via the
 *     frozen InboxModel and re-broadcasts the snapshot (the LiveView round-trip).
 *
 * Plugin code runs ONLY here (in the host / its workers), never in the browser —
 * the browser renders host-owned cards from typed fields. The host is told its
 * tier via `AH_PLUGIN_COMMERCIAL=1`; without it the deployment is OSS.
 */

import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { fileURLToPath } from 'node:url';
import { CapabilityBroker } from '../../../js-libs/plugin-host/src/capabilities.ts';
import { LiveServiceHost } from '../../../js-libs/plugin-host/src/live-services.ts';
import { InboxModel, type InboxItemData } from '../../../js-libs/plugin-host/src/inbox.ts';
import {
  buildActivityFeed,
  type ActivityItemData,
} from '../../../js-libs/plugin-host/src/activity.ts';

const INBOX_STATE_EVENT = 'plugin.inbox.state';
const ACTIVITY_STATE_EVENT = 'plugin.activity.state';
const TENANT = 't1';
const SECRET = 'ghp_provider_only_secret';
const COMMERCIAL = process.env['AH_PLUGIN_COMMERCIAL'] === '1';

function liveDir(name: string): string {
  return fileURLToPath(
    new URL(`../../../js-libs/plugin-host/tests/fixtures/plugins-live-x5/${name}`, import.meta.url),
  );
}
function tieredDir(name: string): string {
  return fileURLToPath(
    new URL(`../../../js-libs/plugin-host/tests/fixtures/plugins-tiered/${name}`, import.meta.url),
  );
}

function brokerWithInstalls(): CapabilityBroker {
  const caps = new CapabilityBroker();
  caps.installFromManifest(TENANT, 'repo-stats', { data: ['read'], timeseries: true });
  caps.installFromManifest(TENANT, 'github', {
    network: ['api.github.com'],
    secrets: ['forge_token'],
  });
  caps.installFromManifest(TENANT, 'ci-x', { network: ['ci.example.com'], secrets: ['ci_token'] });
  caps.installFromManifest(TENANT, 'work-activity', {});
  return caps;
}

const CORS_HEADERS: Record<string, string> = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
  'Access-Control-Allow-Headers': 'Content-Type',
};

async function main(): Promise<void> {
  const caps = brokerWithInstalls();
  const host = new LiveServiceHost({ caps });
  host.setSecret(TENANT, 'forge_token', SECRET);
  host.setSecret(TENANT, 'ci_token', 'ci_secret');

  // --- Inbox: run the REAL repo-stats worked example; collect its inbox items.
  await host.startProvider(liveDir('github'), TENANT);
  await host.startProvider(liveDir('ci-x'), TENANT);
  const repoStats = await host.startConsumer(liveDir('repo-stats'), TENANT);

  // The host owns the inbox model: attribution, ordering, terminal semantics.
  const inbox = new InboxModel();
  // A seeded agent task card (a session needing input) so the coexistence
  // ordering (agent-before-plugin within an urgency band) + the visible
  // distinction from plugin items is exercised on the real screen.
  inbox.upsertAgentTask({
    id: 'agent-session-42',
    kind: 'agent.needs-input',
    title: 'Session #42 needs your input',
    urgency: 'high',
    state: 'pending',
    ts: 1,
  } satisfies InboxItemData);
  for (const up of repoStats.inbox) {
    inbox.upsert(up.contributionId, up.item as InboxItemData);
  }

  // --- Activity (commercial only): the host NEVER loads the commercial plugin on
  // OSS, so its items are never fetched.
  const activityItems: { contributionId: string; item: ActivityItemData }[] = [];
  if (COMMERCIAL) {
    const workActivity = await host.startConsumer(tieredDir('work-activity'), TENANT);
    for (const a of workActivity.activity) {
      activityItems.push({ contributionId: a.contributionId, item: a.item as ActivityItemData });
    }
  }

  const inboxClients = new Set<ServerResponse>();
  const activityClients = new Set<ServerResponse>();

  const inboxSnapshot = (): string => JSON.stringify({ items: inbox.rendered() });
  const activitySnapshot = (): string | undefined => {
    const feed = buildActivityFeed(COMMERCIAL ? 'commercial' : 'oss', () => activityItems);
    return feed ? JSON.stringify({ items: feed }) : undefined;
  };

  const broadcastInbox = (): void => {
    const data = inboxSnapshot();
    for (const res of inboxClients) {
      res.write(`event: ${INBOX_STATE_EVENT}\n`);
      res.write(`data: ${data}\n\n`);
    }
  };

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

    if (req.method === 'GET' && url.startsWith('/inbox')) {
      res.writeHead(200, {
        ...CORS_HEADERS,
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      res.write(`retry: 1000\n\n`);
      res.write(`event: ${INBOX_STATE_EVENT}\n`);
      res.write(`data: ${inboxSnapshot()}\n\n`);
      inboxClients.add(res);
      req.on('close', () => inboxClients.delete(res));
      return;
    }

    if (req.method === 'GET' && url.startsWith('/activity')) {
      // Commercial-tier gate at the host boundary: on OSS the activity payload is
      // never served (never fetched), mirroring the Rust route's 404.
      const snap = activitySnapshot();
      if (!COMMERCIAL || snap === undefined) {
        res.writeHead(404, CORS_HEADERS);
        res.end();
        return;
      }
      res.writeHead(200, {
        ...CORS_HEADERS,
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
      });
      res.write(`retry: 1000\n\n`);
      res.write(`event: ${ACTIVITY_STATE_EVENT}\n`);
      res.write(`data: ${snap}\n\n`);
      activityClients.add(res);
      req.on('close', () => activityClients.delete(res));
      return;
    }

    if (req.method === 'POST' && url.startsWith('/event')) {
      try {
        const parsed = JSON.parse(await readBody(req)) as {
          contributionId?: string;
          itemId?: string;
          actionId?: string;
          name?: string;
        };
        if (parsed && typeof parsed.contributionId === 'string' && parsed.itemId) {
          const actionId = parsed.actionId ?? parsed.name ?? '';
          const outcome = inbox.onAction(parsed.contributionId, parsed.itemId, actionId, 'web');
          if (outcome) {
            // Forward the resolved contribution/event to the still-live consumer
            // worker (the plugin remains the source of truth) — best-effort.
            try {
              host.sendConsumerEvent('repo-stats', {
                contributionId: outcome.event.contributionId,
                surface: 'web',
                type: 'action',
                name: outcome.event.name,
                value: outcome.event.value,
              });
            } catch {
              /* the worker may have no handler for inbox events; the host model
                 already applied terminal semantics locally */
            }
            broadcastInbox();
          }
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
    for (const res of inboxClients) res.end();
    for (const res of activityClients) res.end();
    server.close();
    await host.shutdown();
    process.exit(0);
  };
  process.on('SIGTERM', () => void shutdown());
  process.on('SIGINT', () => void shutdown());
}

main().catch(err => {
  process.stderr.write(`plugin-inbox-activity-server failed: ${String(err)}\n`);
  process.exit(1);
});
