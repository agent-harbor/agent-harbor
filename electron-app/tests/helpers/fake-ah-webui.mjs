#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A stand-in `ah` for the Electron startup tests (`tests/startup-timing.spec.ts`).
 *
 * `ah webui --host 127.0.0.1` waits FAKE_AH_DELAY_MS (the slow start the
 * operator saw), then serves like `ah webui`: `/api/v1/healthz` answers 200
 * and every other request is relayed to FAKE_AH_UPSTREAM (the Electron tests'
 * mock server, which serves the WebUI build). It writes `$AH_HOME/webui.pid`
 * once it listens, as the daemon writes its shim (specs/Agent-Harbor-GUI.md
 * § PID File and Port Discovery). `ah webui --gui-token` prints an invented
 * credential for that origin. The real `ah` needs the daemon, which these
 * tests must not touch.
 */

import { createServer, request } from 'node:http';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const args = process.argv.slice(2);
const home = process.env.AH_HOME;
if (!home) {
  console.error('fake ah: AH_HOME is required');
  process.exit(2);
}
const pidFile = join(home, 'webui.pid');

if (args[0] === 'webui' && args.includes('--gui-token')) {
  const { port } = JSON.parse(readFileSync(pidFile, 'utf8'));
  console.log(
    JSON.stringify({ url: `http://127.0.0.1:${port}/`, token: 'startup-timing-invented-token' }),
  );
  process.exit(0);
}
if (args[0] !== 'webui') {
  console.error(`fake ah: unsupported arguments: ${args.join(' ')}`);
  process.exit(2);
}

const upstream = new URL(process.env.FAKE_AH_UPSTREAM ?? '');
const delayMs = Number(process.env.FAKE_AH_DELAY_MS ?? '0');
await new Promise(resolve => setTimeout(resolve, delayMs));

const server = createServer((req, res) => {
  if (req.url === '/api/v1/healthz') {
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end('{"status":"ok"}');
    return;
  }
  const relayed = request(
    {
      hostname: upstream.hostname,
      port: upstream.port,
      path: req.url,
      method: req.method,
      headers: req.headers,
    },
    reply => {
      res.writeHead(reply.statusCode ?? 502, reply.headers);
      reply.pipe(res);
    },
  );
  relayed.on('error', () => {
    res.writeHead(502);
    res.end();
  });
  req.pipe(relayed);
});
server.listen(0, '127.0.0.1', () => {
  const { port } = server.address();
  writeFileSync(
    pidFile,
    JSON.stringify({
      pid: process.pid,
      port,
      host: '127.0.0.1',
      started_at: new Date().toISOString(),
    }),
  );
});
const stop = () => server.close(() => process.exit(0));
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
