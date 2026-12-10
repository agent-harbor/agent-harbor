#!/usr/bin/env node
/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { pathToFileURL } from 'node:url';
import path from 'node:path';
import { readFile } from 'node:fs/promises';
import process from 'node:process';

const scriptDir = path.dirname(new URL(import.meta.url).pathname);
const repoRoot = path.resolve(scriptDir, '..');
const docsRoot = path.join(repoRoot, 'apps/docs.agent-harbor.com');
const pagefindBundle = path.join(docsRoot, 'out/_pagefind/pagefind.js');
const pagefindBundleDir = path.dirname(pagefindBundle);
const bundleUrl = pathToFileURL(pagefindBundle).href;
const bundleBaseUrl = `${pathToFileURL(pagefindBundleDir).href}/`;

const requiredQueries = [
  {
    query: 'install vscode extension',
    expectedPath: '/editor-support/vscode/installation',
  },
  {
    query: 'agent-harbor emacs',
    expectedPath: '/editor-support/emacs',
  },
  {
    query: 'agent harbor vim neovim install',
    expectedPath: '/editor-support/vim',
  },
  // The sandboxing pages: the feature overview, its threat model, the
  // `ah sandbox` reference, the per-agent guides and the troubleshooting
  // recipes must each be reachable from the site search.
  {
    query: 'sandbox profile',
    expectedPath: '/features/sandboxing',
  },
  {
    query: 'sandbox threat model',
    expectedPath: '/features/sandboxing/threat-model',
  },
  {
    query: 'ah sandbox print-sandbox-spec',
    expectedPath: '/cli/commands/sandbox',
  },
  {
    query: 'run claude code sandboxed',
    expectedPath: '/guides/sandboxed-agents/claude-code',
  },
  {
    query: 'run codex sandboxed',
    expectedPath: '/guides/sandboxed-agents/codex',
  },
  {
    query: 'run goose sandboxed',
    expectedPath: '/guides/sandboxed-agents/goose',
  },
  {
    query: 'kvm acceleration sandbox',
    expectedPath: '/guides/troubleshooting/sandboxing',
  },
  {
    query: 'request-domain egress',
    expectedPath: '/guides/troubleshooting/sandboxing',
  },
];

function normalizeUrl(value) {
  return String(value ?? '')
    .replace(/\/index\.html$/, '')
    .replace(/\.html$/, '')
    .replace(/\/$/, '');
}

async function loadPagefind() {
  const nativeFetch = globalThis.fetch;
  globalThis.fetch = async (input, init) => {
    const value = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    if (value.startsWith('file://')) {
      return new Response(await readFile(new URL(value)));
    }
    return nativeFetch(input, init);
  };

  const pagefind = await import(`${bundleUrl}?mtime=${Date.now()}`);
  if (typeof pagefind.options === 'function') {
    await pagefind.options({
      basePath: bundleBaseUrl,
      baseUrl: '/',
    });
  }
  if (typeof pagefind.init === 'function') {
    await pagefind.init();
  }
  if (typeof pagefind.search !== 'function') {
    throw new Error(`Pagefind bundle at ${pagefindBundle} does not export search()`);
  }
  return pagefind;
}

async function main() {
  const pagefind = await loadPagefind();
  const failures = [];

  for (const { query, expectedPath } of requiredQueries) {
    const results = await pagefind.search(query);
    const data = await Promise.all(results.results.slice(0, 10).map(result => result.data()));
    const urls = data.map(result => normalizeUrl(result.url));
    const expected = normalizeUrl(expectedPath);
    const found = urls.some(url => url === expected || url.startsWith(`${expected}/`));
    if (!found) {
      failures.push(
        `${query}: expected ${expectedPath}, got ${urls.length ? urls.join(', ') : 'no results'}`,
      );
    }
  }

  if (failures.length > 0) {
    for (const failure of failures) {
      console.error(failure);
    }
    process.exit(1);
  }

  console.log('Docs search indexing verified for the editor-support and sandboxing queries.');
}

main().catch(error => {
  console.error(error);
  process.exit(1);
});
