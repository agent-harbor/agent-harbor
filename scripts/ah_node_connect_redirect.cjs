// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

'use strict';

// Process-scoped TCP connect redirection for Node-based agents.
//
// This is intentionally narrower than LD_PRELOAD/DYLD_INSERT_LIBRARIES. It
// patches Node's net.Socket.connect path before TLS is established, so the
// child still emits ordinary HTTPS traffic and TLS validation remains handled
// by the agent runtime through NODE_EXTRA_CA_CERTS.
//
// Every TCP client in Node core ends in `net.Socket.prototype.connect`:
// `net.connect`/`net.createConnection` (which pass it one pre-normalized
// argument array), `tls.connect` (its TLSSocket inherits the method; a
// `socket:` option wraps a socket whose own connect was already checked, and
// connects nothing itself),
// `http`/`https` agents, `http2.connect` and the global `fetch` (undici, which
// calls `net.connect`/`tls.connect`; checked against Node 24.14 / undici 7.24).
// `tls.connect` is patched as well only so that a redirect keeps the original
// host as the TLS servername.
//
// Fail-closed mode. A connect that matches no rule normally proceeds to its
// own destination. With AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED set (the same
// variable, and the same decision, as the native command-trace shim's
// `net_redirect.rs`, so one setting makes a whole capture chain fail closed
// whichever shim each process carries), a TCP connect to a destination outside
// the host that matches no rule is refused instead: the socket is destroyed
// with an ECONNREFUSED error on the next tick, as Node reports a refused
// connect, and no handle is created and no DNS lookup is made. A hermetic run
// whose provider traffic is redirected to a local MITM then cannot fall through
// to a real host it did not redirect (specs/SSH-Remote-Sessions.md SRS-AREQ1).
//
// What counts as local: a literal loopback address (127.0.0.0/8, ::1, and an
// IPv4-mapped loopback such as ::ffff:127.0.0.1), the unspecified address
// (0.0.0.0, ::, and its IPv4-mapped form), which connect treats as this host,
// and the name `localhost`. Link-local addresses leave the host. Any other
// hostname is refused: whether it names this host is known only after DNS,
// and the lookup itself already leaves the host, so the shim does not resolve
// it. A redirect rule keyed on that hostname still applies first.
//
// Limits, as for the native shim: only TCP connects through net.Socket are
// covered. UDP (`dgram`), a socket wrapped around an inherited descriptor
// (`fd`/`handle` options) and native addons are not. A non-Node subprocess
// does not load this file; it carries the native command-trace shim instead
// when the capture wrapper does (the shim propagates to every descendant;
// see `Redirector::Node` in crates/llm-api-proxy/src/main.rs), except an
// image that drops the preload, such as a SIP-protected macOS binary. IPC
// and Unix-domain `path` connects pass through unchanged.

const net = require('node:net');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const tls = require('node:tls');

const FAIL_CLOSED_ENV = 'AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED';

const redirects = parseRedirects(process.env.AH_NODE_CONNECT_REDIRECTS || '');
const failClosed = isTruthy(process.env[FAIL_CLOSED_ENV]);
const localAddresses = buildLocalAddresses();
const debugLog = debugLogPath();

debug('loaded', {
  pid: process.pid,
  redirects: [...redirects.entries()],
  failClosed,
});

// With no rules and fail-closed off the shim changes nothing, so it leaves
// Node's functions untouched. Fail-closed needs the connect hook even with no
// rules: then every non-local connect is refused.
if ((redirects.size > 0 || failClosed) && !net.Socket.prototype.__ahConnectRedirectPatched) {
  const originalConnect = net.Socket.prototype.connect;

  Object.defineProperty(net.Socket.prototype, '__ahConnectRedirectPatched', {
    value: true,
    configurable: false,
    enumerable: false,
    writable: false,
  });

  net.Socket.prototype.connect = function ahConnectRedirectConnect(...args) {
    const decision = connectDecision(args);
    if (decision.refuse) {
      refuseConnect(this, decision.host, decision.port);
      return this;
    }
    return Reflect.apply(originalConnect, this, decision.args);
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

// The truthy spellings of the native shim (`net_redirect.rs` `is_truthy`).
function isTruthy(value) {
  return ['1', 'true', 'yes', 'on'].includes(
    String(value ?? '')
      .trim()
      .toLowerCase(),
  );
}

function buildLocalAddresses() {
  const list = new net.BlockList();
  list.addSubnet('127.0.0.0', 8, 'ipv4');
  list.addAddress('0.0.0.0', 'ipv4');
  list.addAddress('::1', 'ipv6');
  list.addAddress('::', 'ipv6');
  return list;
}

// Whether a connect to `host` stays on this host (see the header comment).
// BlockList checks an IPv4-mapped IPv6 address against the IPv4 rules.
// The host is matched exactly as Node will use it, not trimmed and not
// stripped of a trailing dot: Node passes `localhost.` or ` 127.0.0.1` to a
// DNS lookup, which may leave the host.
function isLocalHost(host) {
  const text = String(host);
  if (text.toLowerCase() === 'localhost') return true;
  const family = net.isIP(text);
  if (family === 0) return false;
  try {
    return localAddresses.check(text, family === 4 ? 'ipv4' : 'ipv6');
  } catch {
    // An address BlockList cannot parse (a zone-scoped IPv6 literal) is not a
    // loopback or unspecified address.
    return false;
  }
}

// Decide what one `Socket.prototype.connect(...args)` call does: connect with
// `args` (unchanged or redirected), or be refused (fail-closed mode only).
function connectDecision(args) {
  const target = connectTarget(args);
  if (!target) return { args };

  const redirected = lookupRedirect(target.host, target.port);
  if (redirected) {
    debug('net.connect', {
      host: target.host,
      port: target.port,
      redirected: true,
      target: redirected,
    });
    return { args: redirectedConnectArgs(target, redirected) };
  }

  if (failClosed && !isLocalHost(target.host)) {
    debug('net.connect', { host: target.host, port: target.port, refused: true });
    return { refuse: true, host: target.host, port: target.port };
  }

  debug('net.connect', { host: target.host, port: target.port, redirected: false });
  return { args };
}

// The TCP destination of a connect call, or null when it is not one (an IPC
// or Unix-domain `path`) or its arguments are not a form Node accepts, which
// the original connect then rejects itself. Three forms reach this method:
// `connect(options[, cb])`, `connect(port[, host][, cb])`, and the single
// pre-normalized `[options, cb]` array that `net.connect`/`net.createConnection`
// pass (`tls.connect` passes `(options, cb)`).
function connectTarget(args) {
  const { positional, callback } = splitTrailingCallback(args);
  if (positional.length === 0) return null;

  const first = positional[0];
  if (Array.isArray(first) && isPreNormalized(first)) {
    const options = first[0];
    const normalizedCallback = typeof first[1] === 'function' ? first[1] : undefined;
    return optionsTarget(options, normalizedCallback);
  }
  if (first && typeof first === 'object') return optionsTarget(first, callback);
  if (typeof first === 'number' || typeof first === 'string') {
    // Node reads a string that is not a non-negative number as a Unix-domain
    // socket or named pipe path (`isPipeName` in lib/net.js).
    if (typeof first === 'string' && !(Number(first) >= 0)) return null;
    const host = typeof positional[1] === 'string' ? positional[1] : 'localhost';
    return { options: null, host, port: first, callback };
  }
  return null;
}

// Whether `connect` receives `array` as its own normalized `[options, cb]`.
// Node marks that array with an internal symbol (`normalizedArgsSymbol` in
// lib/internal/net.js, description `normalizedArgs`) and reads `array[0]` as
// the options; any other array it reads as the options object itself. The
// symbol is not exported, so it is matched by description. Should a Node
// release rename it, an array whose element 0 is an object and which carries
// no destination of its own is still taken as normalized: read as options,
// it would name `localhost` port 0, which no caller means, so a renamed
// marker cannot turn a redirected or refused connect into an allowed one.
// An array that does carry its own destination is read as Node reads it.
function isPreNormalized(array) {
  const marked = Object.getOwnPropertySymbols(array).some(
    symbol => symbol.description === 'normalizedArgs' && array[symbol],
  );
  if (marked) return Boolean(array[0]) && typeof array[0] === 'object';
  return (
    Boolean(array[0]) &&
    typeof array[0] === 'object' &&
    !array.path &&
    !array.host &&
    !array.hostname &&
    array.port === undefined
  );
}

function optionsTarget(options, callback) {
  if (options.path) return null;
  // Node connects to `localhost` when no host is given.
  const host = options.host || options.hostname || 'localhost';
  return { options, host, port: options.port, callback };
}

function redirectedConnectArgs(target, redirected) {
  let args;
  if (target.options) {
    const options = {
      ...target.options,
      host: redirected.host,
      hostname: redirected.host,
      port: redirected.port,
    };
    if (options.servername === undefined && target.host) {
      options.servername = String(target.host);
    }
    args = [options];
  } else {
    args = [redirected.port, redirected.host];
  }
  if (target.callback) args.push(target.callback);
  return args;
}

// Fail `socket`'s connect the way Node fails a refused one: asynchronously,
// through destroy(), which emits 'error' then 'close'. The error carries the
// fields of Node's own (`exceptionWithHostPort`): code, errno, syscall,
// address, port. A port Node would reject (`ERR_SOCKET_BAD_PORT`, thrown
// from connect) is refused here like any other, asynchronously; a missing
// port is reported as 0, the port Node would dial.
function refuseConnect(socket, host, port) {
  const errno = os.constants.errno.ECONNREFUSED;
  const reportedPort = port === undefined ? 0 : Number(port);
  const err = new Error(`connect ECONNREFUSED ${host}:${reportedPort}`);
  err.errno = -errno;
  err.code = 'ECONNREFUSED';
  err.syscall = 'connect';
  err.address = String(host);
  err.port = reportedPort;
  process.nextTick(() => socket.destroy(err));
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
