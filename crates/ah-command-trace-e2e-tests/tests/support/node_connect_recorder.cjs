// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

'use strict';

// Test double loaded with `--require` BEFORE scripts/ah_node_connect_redirect.cjs
// (tests/node_connect_redirect.rs). It replaces `net.Socket.prototype.connect`,
// so the shim captures it as the "original" connect and every connect the shim
// lets through lands here first.
//
// It records each destination it receives (globalThis.__ahReachedConnects) and
// then:
//   - forwards a connect to `127.0.0.1`, `localhost` or a Unix-domain path to
//     Node's real connect, so redirected and loopback connects reach the test's
//     loopback listeners;
//   - fails every other destination on the next tick with code EAHTESTSTUB,
//     without creating a handle or resolving a name.
//
// That gives the tests two proofs without any packet leaving the host: a
// connect the shim refused never reached Node's connect (nothing recorded),
// and a connect the shim let through reached it with its destination unchanged.

const net = require('node:net');

const realConnect = net.Socket.prototype.connect;
const reached = [];
globalThis.__ahReachedConnects = reached;

net.Socket.prototype.connect = function recordingConnect(...args) {
  const destination = destinationOf(args);
  reached.push(destination);
  if (destination.path || destination.host === '127.0.0.1' || destination.host === 'localhost') {
    return Reflect.apply(realConnect, this, args);
  }
  const err = new Error(`test stub: connect to ${destination.host}:${destination.port} not opened`);
  err.code = 'EAHTESTSTUB';
  process.nextTick(() => this.destroy(err));
  return this;
};

function destinationOf(args) {
  let first = args[0];
  if (Array.isArray(first)) first = first[0];
  if (first && typeof first === 'object') {
    if (first.path) return { path: String(first.path) };
    return { host: String(first.host || 'localhost'), port: Number(first.port) };
  }
  if (typeof first === 'string' && !(Number(first) >= 0)) return { path: first };
  return {
    host: typeof args[1] === 'string' ? args[1] : 'localhost',
    port: Number(first),
  };
}
