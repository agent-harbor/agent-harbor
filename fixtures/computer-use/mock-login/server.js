#!/usr/bin/env node
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Mock authenticated website fixture for testing login continuation.
//
// Endpoints:
//   GET  /           — login form (HTML)
//   POST /login      — validate credentials, set session cookie
//   GET  /dashboard  — protected page (200 if authenticated, 302 to / if not)
//   GET  /status     — JSON: { authenticated: true/false }
//
// Valid credentials: user "agent", password "harbor".

const http = require('http');
const crypto = require('crypto');

const PORT = parseInt(process.env.MOCK_LOGIN_PORT || '9877', 10);
const VALID_USER = 'agent';
const VALID_PASS = 'harbor';

// In-memory session store: token → { user, created }
const sessions = new Map();

function makeToken() {
  return crypto.randomBytes(16).toString('hex');
}

function parseCookies(req) {
  const hdr = req.headers.cookie || '';
  const out = {};
  for (const part of hdr.split(';')) {
    const [k, ...v] = part.trim().split('=');
    if (k) out[k] = v.join('=');
  }
  return out;
}

function getSession(req) {
  const cookies = parseCookies(req);
  const token = cookies['session'];
  return token && sessions.has(token) ? sessions.get(token) : null;
}

function readBody(req) {
  return new Promise(resolve => {
    const chunks = [];
    req.on('data', c => chunks.push(c));
    req.on('end', () => resolve(Buffer.concat(chunks).toString()));
  });
}

const LOGIN_HTML = `<!DOCTYPE html>
<html><head><title>Mock Login</title></head>
<body>
<h1>Login</h1>
<form method="POST" action="/login">
  <label>Username: <input name="username" type="text"></label><br>
  <label>Password: <input name="password" type="password"></label><br>
  <button type="submit">Log in</button>
</form>
</body></html>`;

const server = http.createServer(async (req, res) => {
  const path = new URL(req.url, `http://${req.headers.host}`).pathname;

  if (path === '/' && req.method === 'GET') {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(LOGIN_HTML);
    return;
  }

  if (path === '/login' && req.method === 'POST') {
    const body = await readBody(req);
    const params = new URLSearchParams(body);
    const user = params.get('username');
    const pass = params.get('password');

    if (user === VALID_USER && pass === VALID_PASS) {
      const token = makeToken();
      sessions.set(token, { user, created: Date.now() });
      res.writeHead(302, {
        Location: '/dashboard',
        'Set-Cookie': `session=${token}; Path=/; HttpOnly`,
      });
      res.end();
    } else {
      res.writeHead(401, { 'Content-Type': 'text/html' });
      res.end('<h1>401 Unauthorized</h1><p>Invalid credentials.</p>');
    }
    return;
  }

  if (path === '/dashboard' && req.method === 'GET') {
    const session = getSession(req);
    if (!session) {
      res.writeHead(302, { Location: '/' });
      res.end();
      return;
    }
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(`<h1>Dashboard</h1><p>Welcome, ${session.user}.</p>`);
    return;
  }

  if (path === '/status' && req.method === 'GET') {
    const session = getSession(req);
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ authenticated: !!session }));
    return;
  }

  res.writeHead(404, { 'Content-Type': 'text/plain' });
  res.end('Not Found');
});

server.listen(PORT, '127.0.0.1', () => {
  console.log(`mock-login listening on http://127.0.0.1:${PORT}`);
});
