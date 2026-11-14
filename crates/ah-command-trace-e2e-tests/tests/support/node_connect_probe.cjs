// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

'use strict';

// One client connect for tests/node_connect_redirect.rs, made through the API
// named by the scenario (argv[2], JSON). Prints one JSON line describing what
// happened, including the destinations the recorder double
// (node_connect_recorder.cjs) saw reach Node's connect.
//
// Scenario fields: `api` (see `connectWith`), `host`, `port`, `path`, `url`.

const net = require('node:net');
const tls = require('node:tls');
const https = require('node:https');

const scenario = JSON.parse(process.argv[2]);
const PAYLOAD = 'ah-node-connect-probe';
const started = process.hrtime.bigint();

function report(fields) {
  const elapsedMs = Number(process.hrtime.bigint() - started) / 1e6;
  process.stdout.write(
    `${JSON.stringify({ ...fields, elapsedMs, reached: globalThis.__ahReachedConnects ?? null })}\n`,
  );
  process.exit(0);
}

function errorFields(err) {
  return {
    outcome: 'error',
    code: err.code ?? null,
    syscall: err.syscall ?? null,
    address: err.address ?? null,
    port: err.port ?? null,
    message: String(err.message),
  };
}

// Watch a socket: a connect writes the payload and reports `connect`; an
// error reports it, noting whether the connect call had returned first (Node
// reports a failed connect asynchronously).
function watch(socket, connectEvent) {
  let returned = false;
  socket.on(connectEvent, () => {
    socket.end(PAYLOAD, () => report({ outcome: 'connect' }));
  });
  socket.on('error', err => report({ ...errorFields(err), afterReturn: returned }));
  returned = true;
}

async function connectWith(api) {
  const { host, port, path } = scenario;
  switch (api) {
    case 'net.connect(port, host)':
      return watch(net.connect(port, host), 'connect');
    case 'net.createConnection(options)':
      return watch(net.createConnection({ host, port }), 'connect');
    case 'socket.connect(port, host)':
      return watch(new net.Socket().connect(port, host), 'connect');
    case 'socket.connect(options)':
      return watch(new net.Socket().connect({ host, port }), 'connect');
    case 'net.connect(path)':
      return watch(net.connect({ path }), 'connect');
    case 'tls.connect(options)':
      return watch(tls.connect({ host, port, rejectUnauthorized: false }), 'secureConnect');
    case 'https.get': {
      const request = https.get(scenario.url, response => {
        response.resume();
        report({ outcome: 'response', status: response.statusCode });
      });
      request.on('error', err => report(errorFields(err)));
      return;
    }
    case 'fetch':
      try {
        const response = await fetch(scenario.url);
        await response.text();
        report({ outcome: 'response', status: response.status });
      } catch (err) {
        report(errorFields(err.cause ?? err));
      }
      return;
    default:
      throw new Error(`unknown api ${api}`);
  }
}

connectWith(scenario.api);
