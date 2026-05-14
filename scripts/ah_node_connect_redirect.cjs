// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

'use strict';

// Process-scoped TCP connect redirection for Node-based agents.
//
// This is intentionally narrower than LD_PRELOAD/DYLD_INSERT_LIBRARIES. It
// patches Node's net.Socket.connect path before TLS is established, so the
// child still emits ordinary HTTPS traffic and TLS validation remains handled
// by the agent runtime through NODE_EXTRA_CA_CERTS.

const net = require('node:net');
const fs = require('node:fs');
const path = require('node:path');
const tls = require('node:tls');

const redirects = parseRedirects(process.env.AH_NODE_CONNECT_REDIRECTS || '');
const debugLog = debugLogPath();

debug('loaded', {
  pid: process.pid,
  redirects: [...redirects.entries()],
});

if (redirects.size > 0 && !net.Socket.prototype.__ahConnectRedirectPatched) {
  const originalConnect = net.Socket.prototype.connect;

  Object.defineProperty(net.Socket.prototype, '__ahConnectRedirectPatched', {
    value: true,
    configurable: false,
    enumerable: false,
    writable: false,
  });

  net.Socket.prototype.connect = function ahConnectRedirectConnect(...args) {
    return Reflect.apply(originalConnect, this, redirectConnectArgs(args));
  };
}

if (redirects.size > 0 && !tls.__ahConnectRedirectPatched) {
  const originalTlsConnect = tls.connect;

  Object.defineProperty(tls, '__ahConnectRedirectPatched', {
    value: true,
    configurable: false,
    enumerable: false,
    writable: false,
  });

  tls.connect = function ahConnectRedirectTlsConnect(...args) {
    return Reflect.apply(originalTlsConnect, this, redirectTlsConnectArgs(args));
  };
}

function parseRedirects(value) {
  const parsed = new Map();
  for (const rawRule of value.split(',')) {
    const rule = rawRule.trim();
    if (!rule) continue;

    const separator = rule.indexOf('=');
    if (separator === -1) continue;

    const from = parseEndpoint(rule.slice(0, separator));
    const to = parseEndpoint(rule.slice(separator + 1));
    if (!from || !to) continue;

    parsed.set(endpointKey(from.host, from.port), to);
  }
  return parsed;
}

function parseEndpoint(value) {
  const text = value.trim();
  if (!text) return null;

  if (text.startsWith('[')) {
    const close = text.indexOf(']');
    if (close === -1 || text[close + 1] !== ':') return null;
    const host = text.slice(1, close);
    const port = Number(text.slice(close + 2));
    return validPort(port) ? { host, port } : null;
  }

  const separator = text.lastIndexOf(':');
  if (separator === -1) return null;

  const host = text.slice(0, separator);
  const port = Number(text.slice(separator + 1));
  return host && validPort(port) ? { host, port } : null;
}

function validPort(port) {
  return Number.isInteger(port) && port > 0 && port <= 65535;
}

function endpointKey(host, port) {
  return `${String(host).trim().replace(/\.$/, '').toLowerCase()}:${port}`;
}

function redirectConnectArgs(args) {
  const callback =
    args.length > 0 && typeof args[args.length - 1] === 'function'
      ? args[args.length - 1]
      : undefined;
  const positional = callback ? args.slice(0, -1) : args.slice();
  if (positional.length === 0) return args;

  const first = positional[0];
  if (first && typeof first === 'object') {
    if (first.path) return args;

    const port = Number(first.port);
    const host = first.host || first.hostname || 'localhost';
    const target = lookupRedirect(host, port);
    debug('net.connect', { host, port, redirected: Boolean(target), target });
    if (!target) return args;

    const redirected = {
      ...first,
      host: target.host,
      hostname: target.host,
      port: target.port,
    };
    if (redirected.servername === undefined && host) {
      redirected.servername = String(host);
    }

    return callback ? [redirected, callback] : [redirected];
  }

  if (typeof first === 'number') {
    const port = first;
    const host = typeof positional[1] === 'string' ? positional[1] : 'localhost';
    const target = lookupRedirect(host, port);
    debug('net.connect', { host, port, redirected: Boolean(target), target });
    if (!target) return args;

    const redirected = [target.port, target.host];
    if (callback) redirected.push(callback);
    return redirected;
  }

  return args;
}

function redirectTlsConnectArgs(args) {
  const { positional, callback } = splitTrailingCallback(args);
  if (positional.length === 0) return args;

  const first = positional[0];
  if (first && typeof first === 'object') {
    if (first.path) return args;

    const port = Number(first.port);
    const host = first.host || first.hostname || first.servername || 'localhost';
    const target = lookupRedirect(host, port);
    debug('tls.connect', { host, port, redirected: Boolean(target), target });
    if (!target) return args;

    const redirected = redirectTlsOptions(first, host, target);
    return callback ? [redirected, callback] : [redirected];
  }

  if (typeof first === 'number') {
    const port = first;
    const host =
      typeof positional[1] === 'string'
        ? positional[1]
        : positional[1] && typeof positional[1] === 'object'
          ? positional[1].host || positional[1].hostname || positional[1].servername || 'localhost'
          : 'localhost';
    const target = lookupRedirect(host, port);
    debug('tls.connect', { host, port, redirected: Boolean(target), target });
    if (!target) return args;

    if (positional[1] && typeof positional[1] === 'object') {
      const redirected = redirectTlsOptions(positional[1], host, target);
      return callback ? [redirected, callback] : [redirected];
    }

    const redirected = [target.port, target.host];
    const optionIndex = typeof positional[1] === 'string' ? 2 : 1;
    if (positional[optionIndex] && typeof positional[optionIndex] === 'object') {
      redirected.push(redirectTlsOptions(positional[optionIndex], host, target));
      redirected.push(...positional.slice(optionIndex + 1));
    } else if (host) {
      redirected.push({ servername: String(host) });
      redirected.push(...positional.slice(optionIndex));
    } else {
      redirected.push(...positional.slice(optionIndex));
    }
    if (callback) redirected.push(callback);
    return redirected;
  }

  return args;
}

function splitTrailingCallback(args) {
  const callback =
    args.length > 0 && typeof args[args.length - 1] === 'function'
      ? args[args.length - 1]
      : undefined;
  return {
    callback,
    positional: callback ? args.slice(0, -1) : args.slice(),
  };
}

function redirectTlsOptions(options, originalHost, target) {
  const redirected = {
    ...options,
    host: target.host,
    hostname: target.host,
    port: target.port,
  };
  if (redirected.servername === undefined && originalHost) {
    redirected.servername = String(originalHost);
  }
  return redirected;
}

function lookupRedirect(host, port) {
  if (!validPort(Number(port))) return null;
  return redirects.get(endpointKey(host, Number(port))) || null;
}

function debugLogPath() {
  if (!process.env.AH_NODE_CONNECT_REDIRECT_DEBUG) return null;

  const explicit = process.env.AH_NODE_CONNECT_REDIRECT_LOG;
  if (explicit) return explicit;

  const outDir = process.env.AH_RAW_TLS_MITM_OUT_DIR;
  return outDir ? path.join(outDir, 'node-connect-redirect.log') : null;
}

function debug(event, fields) {
  if (!debugLog) return;
  try {
    fs.appendFileSync(
      debugLog,
      `${JSON.stringify({ event, ...fields, time: new Date().toISOString() })}\n`,
    );
  } catch {
    // Debug logging must never perturb the child agent.
  }
}
