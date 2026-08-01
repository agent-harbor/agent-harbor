#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import assert from 'node:assert/strict';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ESLint } from 'eslint';
import { parse } from 'yaml';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const electronAppDir = resolve(scriptDir, '..');
const repoRoot = resolve(electronAppDir, '..');
const logDirectory = resolve(repoRoot, 'target/test-logs');
const logPath = resolve(logDirectory, `electron-eslint-coverage-${process.pid}-${Date.now()}.log`);
const evidence = [];

const coveredFiles = [
  'electron-app/src/main/index.ts',
  'electron-app/src/renderer/onboarding/app.tsx',
  'electron-app/src/main/__tests__/config.test.ts',
  'electron-app/tests/basic.spec.ts',
  'electron-app/scripts/capture-screenshots.ts',
  'electron-app/scripts/generate-build-info.mjs',
  'electron-app/build-resources/afterPack.cjs',
  'electron-app/playwright.config.ts',
];

async function verifyCoveredFiles(eslint, recordEvidence) {
  for (const relativePath of coveredFiles) {
    assert.equal(
      await eslint.isPathIgnored(resolve(repoRoot, relativePath)),
      false,
      `${relativePath} must be inspected by ESLint`,
    );
    if (recordEvidence) {
      evidence.push(`covered: ${relativePath}`);
    }
  }
}

async function verifyCoverage() {
  const eslint = new ESLint({ cwd: repoRoot });
  await verifyCoveredFiles(eslint, true);

  const blanketIgnoredEslint = new ESLint({
    cwd: repoRoot,
    overrideConfig: [{ ignores: ['electron-app/**'] }],
  });
  await assert.rejects(
    verifyCoveredFiles(blanketIgnoredEslint, false),
    /must be inspected by ESLint/,
    'the coverage contract must reject a blanket Electron ignore',
  );
  evidence.push('negative sentinel: blanket electron-app/** ignore rejected');

  const ignoredArtifacts = [
    'electron-app/node_modules/example.js',
    'electron-app/dist/example.js',
    'electron-app/dist-electron/example.js',
    'electron-app/release/example.js',
    'electron-app/resources/webui-static/example.js',
    'electron-app/test-results/example.js',
  ];

  for (const relativePath of ignoredArtifacts) {
    assert.equal(
      await eslint.isPathIgnored(resolve(repoRoot, relativePath)),
      true,
      `${relativePath} must remain excluded as a generated artifact`,
    );
    evidence.push(`ignored artifact: ${relativePath}`);
  }

  const [sentinelResult] = await eslint.lintText(
    'for (const index in [1, 2]) { console.log(index); }\n',
    { filePath: resolve(electronAppDir, 'src/main/index.ts') },
  );
  assert(
    sentinelResult.messages.some(
      message => message.ruleId === '@typescript-eslint/no-for-in-array' && message.severity === 2,
    ),
    'Electron source must execute a rule that requires TypeScript type information',
  );
  evidence.push('typed sentinel: @typescript-eslint/no-for-in-array severity 2');

  const preCommit = parse(await readFile(resolve(repoRoot, '.pre-commit-config.yaml'), 'utf8'));
  const eslintHook = preCommit.repos
    .flatMap(repo => repo.hooks ?? [])
    .find(hook => hook.id === 'eslint');
  assert(eslintHook, 'the pre-commit configuration must define an eslint hook');
  const hookCoveredFiles = [
    'electron-app/src/main/index.ts',
    'electron-app/src/renderer/onboarding/app.tsx',
    'electron-app/src/main/runtime.js',
    'electron-app/scripts/check-eslint-coverage.mjs',
    'electron-app/build-resources/afterPack.cjs',
    'electron-app/src/main/types.mts',
    'electron-app/src/main/types.cts',
  ];
  for (const relativePath of hookCoveredFiles) {
    assert(
      new RegExp(eslintHook.files).test(relativePath),
      `the eslint hook file selector must include ${relativePath}`,
    );
    assert(
      !eslintHook.exclude || !new RegExp(eslintHook.exclude).test(relativePath),
      `the eslint hook exclusion must not discard ${relativePath}`,
    );
    evidence.push(`pre-commit covered: ${relativePath}`);
  }
  assert.deepEqual(eslintHook.types, ['file'], 'the eslint hook must accept every matching file');

  const loadCommonJs = createRequire(import.meta.url);
  for (const relativePath of [
    'electron-app/build-resources/afterPack.cjs',
    'electron-app/build-resources/customSign.cjs',
    'electron-app/build-resources/msiWinFsp.cjs',
  ]) {
    const hook = loadCommonJs(resolve(repoRoot, relativePath));
    assert.deepEqual(
      Object.keys(hook).sort(),
      ['default'],
      `${relativePath} must retain electron-builder's expected CommonJS export shape`,
    );
    assert.equal(typeof hook.default, 'function', `${relativePath} must export a default hook`);
    evidence.push(`commonjs hook loadable: ${relativePath}`);
  }
}

await mkdir(logDirectory, { recursive: true });
try {
  await verifyCoverage();
  await writeFile(logPath, `${evidence.join('\n')}\n`, 'utf8');
  console.log('Electron ESLint coverage contract passed.');
} catch (error) {
  evidence.push('', error instanceof Error ? (error.stack ?? error.message) : String(error));
  await writeFile(logPath, `${evidence.join('\n')}\n`, 'utf8');
  const { size } = await stat(logPath);
  console.error(`Electron ESLint coverage contract failed. Log: ${logPath} (${size} bytes)`);
  process.exitCode = 1;
}
