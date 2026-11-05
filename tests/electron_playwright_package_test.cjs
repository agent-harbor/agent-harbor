#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Exercise Electron's real dependency collection and ASAR writer with the
 * production files/asarUnpack rules and the actual workspace dependency graph.
 * The archive's main metadata points at Playwright's own entry point so this
 * test needs no prebuilt GUI. No dependency, matcher, packager,
 * archive reader or module loader is mocked, and no browser is launched.
 *
 * This isolates the JavaScript archive stage from unrelated native resources
 * and signing hooks. Full installer/GUI acceptance remains a separate gate.
 */

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const asar = require('@electron/asar');
const { build, Platform, Arch } = require('electron-builder');
const yaml = require('yaml');

const root = path.resolve(__dirname, '..');
const cases = ['production', 'without-core-inclusion', 'without-runtime-unpacking'];

function importPackage(directory) {
  const environment = { ...process.env };
  delete environment.NODE_OPTIONS;
  delete environment.NODE_PATH;
  const result = spawnSync(
    process.execPath,
    [
      '--input-type=module',
      '--eval',
      `
    import assert from 'node:assert/strict';
    import fs from 'node:fs';
    import path from 'node:path';
    import { createRequire } from 'node:module';
    import { pathToFileURL } from 'node:url';
    const directory = process.argv[1];
    const entry = path.join(directory, 'node_modules/playwright/index.mjs');
    const api = await import(pathToFileURL(entry));
    for (const name of ['chromium', 'firefox', 'webkit']) {
      assert.equal(typeof api[name].launch, 'function');
    }
    const core = fs.realpathSync(createRequire(entry).resolve('playwright-core'));
    assert.ok(core.startsWith(directory + path.sep), 'dependency escaped the archive extraction');
    console.log(JSON.stringify({ imported: entry, resolvedCore: core }));
  `,
      directory,
    ],
    { cwd: path.dirname(directory), env: environment, encoding: 'utf8', timeout: 30000 },
  );
  console.log('ESM import:', directory, 'exit:', result.status);
  process.stdout.write(result.stdout || '');
  process.stderr.write(result.stderr || '');
  if (result.error) throw result.error;
  return result;
}

async function runCase(name, scratch) {
  const production = yaml.parse(
    fs.readFileSync(path.join(root, 'electron-app/electron-builder.yml'), 'utf8'),
  );
  const config = { files: production.files, asarUnpack: production.asarUnpack };
  // Mutations operate on the actual production patterns, never on a second
  // copy of the packaging algorithm or a hand-written expected file list.
  if (name === 'without-core-inclusion') {
    config.files = config.files.filter(
      pattern => !pattern.includes('node_modules/playwright-core'),
    );
  } else if (name === 'without-runtime-unpacking') {
    // The collector may nest core under Playwright. Remove both applicable
    // rules, otherwise the parent's unpack rule correctly covers nested core.
    config.asarUnpack = config.asarUnpack.filter(
      pattern => !pattern.includes('node_modules/playwright'),
    );
  }

  const electron = require('electron/package.json');
  const output = path.join(scratch, 'output');
  const configFile = path.join(scratch, 'archive-stage.json');
  // An explicit config path prevents electron-builder from also auto-loading
  // unrelated native resources and signing hooks from the default YAML.
  fs.writeFileSync(
    configFile,
    JSON.stringify({
      ...config,
      appId: 'com.agentharbor.packaging-regression',
      directories: { output },
      // Use the real application's manifest and workspace dependency graph.
      // Only the archive entry-point check is redirected to an existing real
      // dependency, avoiding an unrelated GUI compilation prerequisite.
      extraMetadata: { main: 'node_modules/playwright/index.mjs' },
      electronVersion: electron.version,
      electronDist: path.join(path.dirname(require.resolve('electron/package.json')), 'dist'),
      // These real packages are JavaScript-only; no installation, download or
      // native rebuild is needed to exercise production archive assembly.
      npmRebuild: false,
    }),
  );
  await build({
    projectDir: path.join(root, 'electron-app'),
    targets: Platform.LINUX.createTarget('dir', Arch.x64),
    publish: 'never',
    config: configFile,
  });

  const archive = path.join(output, 'linux-unpacked/resources/app.asar');
  const coreEntries = asar
    .listPackage(archive)
    .filter(entry => entry.includes('/node_modules/playwright-core/'));
  console.log('Packaged playwright-core entries:', coreEntries.length);
  const extracted = path.join(scratch, 'extracted');
  asar.extractAll(archive, extracted);
  const imported = importPackage(extracted);
  if (name === 'without-core-inclusion') {
    assert.equal(coreEntries.length, 0, 'negative control still packaged playwright-core');
    assert.notEqual(imported.status, 0, 'missing core resolved from outside the artifact');
    assert.match(imported.stderr, /ERR_MODULE_NOT_FOUND/);
    assert.match(imported.stderr, /Cannot find package 'playwright-core'/);
    return;
  }
  const manifests = coreEntries.filter(entry =>
    entry.endsWith('/node_modules/playwright-core/package.json'),
  );
  assert.equal(manifests.length, 1, 'expected exactly one actual core package');
  const coreRoot = path.posix.dirname(manifests[0]);
  for (const required of [
    'package.json',
    'index.mjs',
    'index.js',
    'browsers.json',
    'lib/server/registry/index.js',
  ]) {
    assert.ok(coreEntries.includes(`${coreRoot}/${required}`), `missing core payload: ${required}`);
  }
  assert.equal(imported.status, 0, 'real packaged Playwright ESM import failed');

  const files = coreEntries
    .map(entry => ({ entry, stat: asar.statFile(archive, entry.slice(1)) }))
    .filter(({ stat }) => !stat.files && !stat.link);
  assert.ok(files.length > 0);
  const packed = files.filter(({ stat }) => !stat.unpacked);
  const unpackedImport = importPackage(`${archive}.unpacked`);
  if (name === 'without-runtime-unpacking') {
    assert.ok(packed.length > 0, 'negative control did not remove core unpacking');
    assert.notEqual(
      unpackedImport.status,
      0,
      'core unexpectedly available in the unpacked payload',
    );
    assert.match(unpackedImport.stderr, /ERR_MODULE_NOT_FOUND/);
    return;
  }
  assert.equal(packed.length, 0, 'core files must be marked unpacked in the actual ASAR header');
  for (const { entry, stat } of files) {
    const unpacked = path.join(`${archive}.unpacked`, entry);
    assert.ok(fs.statSync(unpacked).isFile(), `missing unpacked core file: ${entry}`);
    const hash = crypto.createHash('sha256').update(fs.readFileSync(unpacked)).digest('hex');
    assert.equal(stat.integrity.algorithm, 'SHA256');
    assert.equal(hash, stat.integrity.hash, `unpacked core bytes differ: ${entry}`);
  }
  assert.equal(unpackedImport.status, 0, 'real unpacked Playwright ESM import failed');
}

async function main() {
  if (process.argv[2] === '--worker') {
    await runCase(process.argv[3], process.argv[4]);
    return;
  }
  const selected = process.argv.slice(2);
  for (const name of selected) assert.ok(cases.includes(name), `unknown case: ${name}`);
  const logRoot = path.join(root, '.result/test-logs');
  fs.mkdirSync(logRoot, { recursive: true });
  const logs = fs.mkdtempSync(path.join(logRoot, 'electron-playwright-package-'));
  let failed = 0;
  for (const name of selected.length ? selected : cases) {
    // Outside the repository: Node must not find the workspace's core package
    // by walking upward from a broken extracted archive.
    const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'bpp-playwright-package-'));
    const log = path.join(logs, `${name}.log`);
    const fd = fs.openSync(log, 'w');
    let result;
    try {
      result = spawnSync(process.execPath, [__filename, '--worker', name, scratch], {
        stdio: ['ignore', fd, fd],
        timeout: 180000,
      });
    } finally {
      fs.closeSync(fd);
      fs.rmSync(scratch, { recursive: true, force: true });
    }
    if (result.status !== 0 || result.error) {
      failed++;
      console.error(`FAIL ${name}: ${log} (${fs.statSync(log).size} bytes)`);
      if (result.error) console.error(result.error.message);
    } else {
      console.log(`PASS ${name}`);
    }
  }
  console.log(`Electron Playwright archive: ${failed ? 'FAILED' : 'passed'}; logs: ${logs}`);
  process.exitCode = failed ? 1 : 0;
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
