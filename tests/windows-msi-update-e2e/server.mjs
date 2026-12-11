#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The local static server of windows_msi_update_e2e (run.ps1, whose header
// says why the test serves the feed itself). It answers GET and HEAD for the
// files under --root, exactly as a static bucket does: 200 with the bytes
// and Content-Length, 404 for anything else, nothing generated. Every request
// is appended to --log as one JSON line, so the test can tell which files
// the helper fetched, and that it fetched none at all when it must not.
//
// run.ps1 changes what is served by replacing files under --root between
// cases; the server reads each file at request time.
//
// Usage: node server.mjs --root <dir> --port <port> --log <file>
// Prints "listening <port>" on stdout once it accepts connections.

import { createReadStream, appendFileSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { resolve, sep } from 'node:path';
import process from 'node:process';

function option(name) {
  const i = process.argv.indexOf(name);
  if (i < 0 || i + 1 >= process.argv.length) {
    process.stderr.write(`server.mjs: ${name} is required\n`);
    process.exit(2);
  }
  return process.argv[i + 1];
}

const root = resolve(option('--root'));
const port = Number(option('--port'));
const logFile = option('--log');

function record(entry) {
  appendFileSync(logFile, `${JSON.stringify({ time: new Date().toISOString(), ...entry })}\n`);
}

// The file a request path names, or null when it names none under root.
function fileFor(urlPath) {
  let decoded;
  try {
    decoded = decodeURIComponent(urlPath.split('?')[0]);
  } catch {
    return null;
  }
  const full = resolve(root, `.${decoded}`);
  if (full !== root && !full.startsWith(root + sep)) return null;
  try {
    const st = statSync(full);
    return st.isFile() ? { full, size: st.size } : null;
  } catch {
    return null;
  }
}

const server = createServer((req, res) => {
  const file = req.method === 'GET' || req.method === 'HEAD' ? fileFor(req.url) : null;
  const status = file ? 200 : req.method === 'GET' || req.method === 'HEAD' ? 404 : 405;
  record({ method: req.method, url: req.url, status, bytes: file ? file.size : 0 });
  if (!file) {
    res.writeHead(status, { 'Content-Type': 'text/plain', 'Cache-Control': 'no-cache' });
    res.end(status === 404 ? 'not found\n' : 'method not allowed\n');
    return;
  }
  res.writeHead(200, {
    'Content-Type': 'application/octet-stream',
    'Content-Length': String(file.size),
    'Cache-Control': 'no-cache',
  });
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  createReadStream(file.full)
    .on('error', () => res.destroy())
    .pipe(res);
});

server.listen(port, '127.0.0.1', () => {
  process.stdout.write(`listening ${port}\n`);
});
server.on('error', error => {
  process.stderr.write(`server.mjs: ${error.message}\n`);
  process.exit(1);
});
