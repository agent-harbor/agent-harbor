/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the built-site check (`yarn verify:site`). The check reads the static export in
 * `out/` and reports every internal link that names no exported file and every
 * legacy term or unbacked claim in the exported pages. These tests build small
 * export trees in a temporary directory, so they exercise the real check on
 * real files without running `next build`.
 */

// cspell:words securty

import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { verifyBuiltSite } from '../scripts/verify-built-site';

function exportTree(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), 'agent-harbor-com-out-'));
  for (const [path, body] of Object.entries(files)) {
    const full = join(root, path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
  return root;
}

const page = (body: string) => `<!DOCTYPE html><html><body>${body}</body></html>`;

test('a sound export has no problems', () => {
  const out = exportTree({
    'index.html': page(
      '<a href="/security">Security</a><a href="/security/secure-autonomy/">Brief</a>' +
        '<a href="#top" id="top">Top</a><img src="/logo.png"><a href="https://docs.agent-harbor.com">Docs</a>' +
        '<link rel="stylesheet" href="/_next/static/css/app.css"><a href="mailto:x@example.com">Mail</a>',
    ),
    'security.html': page(
      '<a href="/">Home</a><a href="/security#comparison">Matrix</a><div id="comparison"></div>',
    ),
    'security/secure-autonomy.html': page('<a href="/security">Back</a>'),
    'logo.png': 'png',
    '_next/static/css/app.css': 'body{}',
  });
  assert.deepEqual(verifyBuiltSite(out), []);
});

test('a link to a page that was not exported is reported with its source page', () => {
  const out = exportTree({
    'index.html': page('<a href="/securty">typo</a>'),
  });
  const problems = verifyBuiltSite(out);
  assert.equal(problems.length, 1);
  assert.equal(problems[0].kind, 'broken-link');
  assert.equal(problems[0].page, 'index.html');
  assert.match(problems[0].detail, /\/securty/);
});

test('an anchor that names no element of its target page is reported', () => {
  const out = exportTree({
    'index.html': page('<a href="/security#matrix">x</a><a href="#nowhere">y</a>'),
    'security.html': page('<div id="comparison"></div>'),
  });
  const details = verifyBuiltSite(out).map(p => `${p.kind} ${p.detail}`);
  assert.deepEqual(
    details.sort(),
    ['broken-anchor /security#matrix', 'broken-anchor #nowhere'].sort(),
  );
});

test('legacy terminology and unbacked claims in an exported page are reported', () => {
  const out = exportTree({
    'index.html': page('<p>Start it with --sandbox-type local.</p>'),
    'security.html': page('<p>Workspaces in microsecond time, with zero security compromises.</p>'),
  });
  const problems = verifyBuiltSite(out);
  assert.deepEqual(
    problems.map(p => p.kind),
    ['outdated-claim', 'outdated-claim', 'outdated-claim'],
  );
  assert.ok(problems.some(p => p.page === 'index.html' && /--sandbox-type/.test(p.detail)));
  assert.ok(problems.some(p => p.page === 'security.html' && /microsecond/i.test(p.detail)));
});

test('script and style bodies are not read as page copy', () => {
  const out = exportTree({
    'index.html': page('<script>self.__next_f.push("AgentFS")</script><p>fine</p>'),
  });
  assert.deepEqual(verifyBuiltSite(out), []);
});

test('an export directory that does not exist is an error, not a pass', () => {
  assert.throws(
    () => verifyBuiltSite(join(tmpdir(), 'agent-harbor-com-no-such-out')),
    /next build/,
  );
});

test('an export with no pages is an error, not a pass', () => {
  const out = exportTree({ 'logo.png': 'png' });
  assert.throws(() => verifyBuiltSite(out), /no exported pages/);
});
