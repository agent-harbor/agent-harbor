#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The service worker's notes bundle compiles its `t` tags (specs/Localization.md
// § Message API, specs/Phone-PWA.md § The Service Worker).
//
// webui/app/scripts/build-csr.sh builds the worker's AHNotes global from
// src/lib/notes/note-queue.ts with webui/app/sw-notes.config.ts. Built with
// plain esbuild it could not resolve @agent-harbor/webui-shared/l10n, which
// broke every hermetic WebUI build, and it would have kept the l10n runtime's
// own `t`, which throws at run time
// (issues/2026-12-14-the-service-workers-notes-bundle-cannot-resolve-the-l10n-runtime-so-every-hermetic-webui-build-fails.org).
//
// This builds that bundle with the real config through Vite's API, and again
// without the l10n plugin as the negative control: the text the uncompiled `t`
// throws must be absent from the first and present in the second, so the
// assertion is not vacuous. Needs the workspace's node_modules (yarn install).

import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build, loadConfigFromFile } from 'vite';

const appDir = resolve(dirname(fileURLToPath(import.meta.url)), '../webui/app');
const configPath = join(appDir, 'sw-notes.config.ts');
// The start of NOT_COMPILED in webui/shared/src/l10n/index.ts, the message of
// a `t` the plugin did not rewrite (and the text build-csr.sh refuses).
const UNCOMPILED = 'the l10n Vite plugin did not rewrite this call';

async function buildNotesBundle({ withL10nPlugin }) {
  const loaded = await loadConfigFromFile(
    { command: 'build', mode: 'production' },
    configPath,
    appDir,
    'silent',
  );
  assert.ok(loaded, `no config at ${configPath}`);
  const outDir = mkdtempSync(join(tmpdir(), 'ah-sw-notes-'));
  try {
    const config = loaded.config;
    await build({
      ...config,
      configFile: false,
      root: appDir,
      logLevel: 'silent',
      plugins: withL10nPlugin ? config.plugins : [],
      build: { ...config.build, outDir, emptyOutDir: true },
    });
    return readFileSync(join(outDir, 'sw-notes.js'), 'utf-8');
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

test('the notes bundle defines AHNotes and compiles its t tags', async () => {
  const bundle = await buildNotesBundle({ withL10nPlugin: true });
  assert.match(bundle, /^var AHNotes = /m, 'the worker calls the global AHNotes');
  assert.ok(
    bundle.includes('__msg("app"'),
    "the queue module's messages are compiled to __msg calls",
  );
  assert.ok(!bundle.includes(UNCOMPILED), 'an uncompiled t would throw in the worker');
});

test('without the l10n plugin the bundle keeps the throwing t (negative control)', async () => {
  const bundle = await buildNotesBundle({ withL10nPlugin: false });
  assert.ok(bundle.includes(UNCOMPILED), 'the control must show the text the first test looks for');
});
