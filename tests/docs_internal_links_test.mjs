/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Tests for scripts/verify-docs-internal-links.mjs: a broken route, a broken
// `#anchor` and a broken navigation href in a throw-away `app/` tree must
// each be reported, and links inside code must not be read as links.
//
// Run: node --test tests/docs_internal_links_test.mjs
// Each test logs its findings to $TMPDIR/docs-internal-links-tests/<name>.log.

import assert from 'node:assert/strict';
import { mkdir, mkdtemp, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import {
  anchorsOf,
  checkSite,
  internalLinks,
  slug,
} from '../scripts/verify-docs-internal-links.mjs';

const logDir = path.join(os.tmpdir(), 'docs-internal-links-tests');

/** Build a fixture site: `files` maps paths under `app/` to contents. */
async function site(files) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'docs-links-'));
  for (const [rel, content] of Object.entries(files)) {
    const file = path.join(root, 'app', rel);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content);
  }
  await mkdir(path.join(root, 'public'), { recursive: true });
  await writeFile(path.join(root, 'public', 'llms.txt'), 'x');
  return path.join(root, 'app');
}

async function run(name, files) {
  const { findings } = await checkSite(await site(files));
  await mkdir(logDir, { recursive: true });
  const log = path.join(logDir, `${name}.log`);
  await writeFile(log, `${findings.join('\n')}\n`);
  return { findings, log };
}

test('accepts routes, relative routes, anchors and public files', async () => {
  const { findings, log } = await run('accepts', {
    'page.mdx': '[a](/guides/x) [b](/guides/x#the---flag-table) [c](/llms.txt)',
    'guides/x/page.mdx': '# X\n\n## The `--flag` table\n\n[up](../y#custom)\n[self](#x)',
    'guides/y/page.mdx': '# Y\n\n## Something [#custom]\n',
    'guides/_meta.ts': "export default { ext: { href: '/guides/y' } };",
  });
  assert.deepEqual(findings, [], `see ${log}`);
});

test('reports a link to a route that does not exist', async () => {
  const { findings, log } = await run('missing-route', {
    'page.mdx': 'See [the guide](/guides/missing).',
  });
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /\/guides\/missing does not resolve to a docs route/);
});

test('reports an anchor the target page does not define', async () => {
  const { findings, log } = await run('missing-anchor', {
    'page.mdx': 'See [it](/a#no-such-heading).',
    'a/page.mdx': '# A\n\n## Some heading\n',
  });
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /names no heading #no-such-heading/);
});

test('reports a navigation href that is not a route', async () => {
  const { findings, log } = await run('bad-meta', {
    'page.mdx': '# Home',
    '_meta.ts': "export default { x: { title: 'X', href: '/nowhere' } };",
  });
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /navigation href \/nowhere is not a route/);
});

test('ignores links inside fenced and inline code', () => {
  const mdx = '```md\n[x](/nowhere)\n```\n`[y](/nowhere)` [z](/real)';
  assert.deepEqual(
    internalLinks(mdx).map(l => l.target),
    ['/real'],
  );
});

test('slugs headings the way Nextra does, repeats numbered', () => {
  assert.equal(slug('Exit Codes & Signals'), 'exit-codes--signals');
  assert.deepEqual(
    [...anchorsOf('## Usage\n\n## Usage\n\n## `--mode` values\n')],
    ['usage', 'usage-1', '--mode-values'],
  );
});
