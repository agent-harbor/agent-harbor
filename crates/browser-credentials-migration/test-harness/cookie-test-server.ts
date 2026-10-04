/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Minimal HTTP server that sets and checks cookies for E2E migration testing.
 *
 * Endpoints:
 *   GET /set-cookies   — Sets a comprehensive variety of cookies via Set-Cookie headers
 *   GET /check-cookies — Returns JSON listing all cookies the browser sent
 *   GET /health        — Readiness probe
 *
 * Usage:
 *   npx tsx cookie-test-server.ts [--port PORT]
 *
 * If no port is specified, a random available port is used.
 * The server prints the actual port to stdout as: PORT=<number>
 */

import * as http from 'node:http';
import * as net from 'node:net';

function getArg(name: string): string | undefined {
  const idx = process.argv.indexOf(name);
  return idx !== -1 && idx + 1 < process.argv.length ? process.argv[idx + 1] : undefined;
}

/** Generate a string of the given length for testing large cookie values. */
function generateLargeValue(length: number): string {
  const chars = 'abcdefghijklmnopqrstuvwxyz0123456789';
  return Array.from({ length }, (_, i) => chars[i % chars.length]).join('');
}

// All cookies use Max-Age so they persist to disk when the browser closes.
// Chromium deletes session cookies (no Max-Age/Expires) from SQLite on shutdown.
const MAX_AGE = 'Max-Age=86400';

const COOKIE_HEADERS = [
  // HttpOnly persistent cookie
  `session_tok=session_value_abc; Path=/; HttpOnly; ${MAX_AGE}`,
  // Basic persistent cookie
  `persistent_tok=persist_value_xyz; Path=/; ${MAX_AGE}`,
  // Secure cookie (browsers accept Secure on localhost)
  `secure_tok=secure_value_123; Path=/; Secure; ${MAX_AGE}`,
  // HttpOnly cookie
  `httponly_tok=httponly_value_456; Path=/; HttpOnly; ${MAX_AGE}`,
  // SameSite variants
  `samesite_none=ss_none_val; Path=/; SameSite=None; Secure; ${MAX_AGE}`,
  `samesite_lax=ss_lax_val; Path=/; SameSite=Lax; ${MAX_AGE}`,
  `samesite_strict=ss_strict_val; Path=/; SameSite=Strict; ${MAX_AGE}`,
  // Path-scoped cookie (only sent for /subpath/*)
  `path_scoped=path_val; Path=/subpath; ${MAX_AGE}`,
  // Special characters in value
  `special_chars=value%3Dwith%26special%3Bchars; Path=/; ${MAX_AGE}`,
  // Domain cookie (explicit domain)
  `domain_cookie=domain_val; Domain=localhost; Path=/; ${MAX_AGE}`,
  // Large value
  `long_value=${generateLargeValue(512)}; Path=/; ${MAX_AGE}`,
];

const server = http.createServer((req, res) => {
  const url = new URL(req.url ?? '/', `http://${req.headers.host}`);

  if (url.pathname === '/set-cookies') {
    // Set all test cookies
    res.writeHead(200, {
      'Content-Type': 'text/plain',
      'Set-Cookie': COOKIE_HEADERS,
    });
    res.end('Cookies set');
  } else if (url.pathname === '/check-cookies') {
    // Report all cookies received from the browser
    const cookieHeader = req.headers.cookie ?? '';
    const cookies: Record<string, string> = {};
    for (const pair of cookieHeader.split(';')) {
      const [name, ...rest] = pair.trim().split('=');
      if (name) {
        cookies[name] = rest.join('=');
      }
    }
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ cookies, raw: cookieHeader }));
  } else if (url.pathname === '/subpath/check') {
    // Same as check-cookies but under /subpath for path-scoped cookie testing
    const cookieHeader = req.headers.cookie ?? '';
    const cookies: Record<string, string> = {};
    for (const pair of cookieHeader.split(';')) {
      const [name, ...rest] = pair.trim().split('=');
      if (name) {
        cookies[name] = rest.join('=');
      }
    }
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ cookies, raw: cookieHeader }));
  } else if (url.pathname === '/session/app') {
    // M7 SessionBundle capture surface: establish an authenticated browser
    // session (a persistent HttpOnly cookie) and seed localStorage, so a
    // Playwright storageState capture picks up both. Optionally mark the
    // session device-bound (DBSC) via ?dbsc=1 so the migration gate can be
    // exercised end-to-end.
    const dbsc = url.searchParams.get('dbsc') === '1';
    const setCookies = [`ah_session_tok=authenticated-${Date.now()}; Path=/; HttpOnly; ${MAX_AGE}`];
    if (dbsc) {
      setCookies.push(`__Secure-DBSC-session=bound-${Date.now()}; Path=/; ${MAX_AGE}`);
    }
    res.writeHead(200, {
      'Content-Type': 'text/html',
      'Set-Cookie': setCookies,
    });
    res.end(
      '<!doctype html><html><head><title>mock app</title></head><body>' +
        '<div data-testid="app">signed in</div>' +
        "<script>localStorage.setItem('ah_session', 'authenticated');" +
        "localStorage.setItem('ah_user', 'mock-user');</script>" +
        '</body></html>',
    );
  } else if (url.pathname === '/session/protected') {
    // The "protected page": authenticated only when the session cookie the app
    // set is present. This is the verifyLogin target for injection.
    const cookieHeader = req.headers.cookie ?? '';
    const cookies: Record<string, string> = {};
    for (const pair of cookieHeader.split(';')) {
      const [name, ...rest] = pair.trim().split('=');
      if (name) cookies[name] = rest.join('=');
    }
    const authenticated = typeof cookies['ah_session_tok'] === 'string';
    res.writeHead(authenticated ? 200 : 401, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ authenticated, cookies }));
  } else if (url.pathname === '/health') {
    res.writeHead(200, { 'Content-Type': 'text/plain' });
    res.end('ok');
  } else {
    res.writeHead(404);
    res.end('Not found');
  }
});

const requestedPort = parseInt(getArg('--port') ?? '0', 10);

// Listen on all interfaces (dual-stack IPv4+IPv6) so both 127.0.0.1 and ::1 work.
// Windows resolves "localhost" to ::1 (IPv6) first, causing ERR_CONNECTION_REFUSED
// when the server only binds to 127.0.0.1.
server.listen(requestedPort, '::', () => {
  const addr = server.address() as net.AddressInfo;
  // Print port for the parent process to parse.
  // The parent (Rust test) may close the pipe after reading this line,
  // so ignore EPIPE errors on stdout.
  process.stdout.on('error', () => {});
  console.log(`PORT=${addr.port}`);
});

// Graceful shutdown
process.on('SIGTERM', () => server.close());
process.on('SIGINT', () => server.close());
