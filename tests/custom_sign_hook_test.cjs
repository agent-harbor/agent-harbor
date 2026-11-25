// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-app/build-resources/customSign.cjs, the Windows signing hook that
// electron-builder calls for every file it signs (win.signtoolOptions.sign in
// electron-builder.yml): the app executable, every .exe/.dll/.node it copies
// into the package, elevate.exe, the NSIS uninstaller, and the NSIS and MSI
// installers themselves, each before it is packed or hashed. Decision MSI4 (a)
// of bpp-msi-only-question.md (Zahary Karadjov, 2026-11-25);
// specs/Packaging.md § "Code Signing".
//
// The hook decides; scripts/sign-windows-local.sh --sign-file signs (Azure
// Artifact Signing in CI, the self-signed development certificate of
// `just user-setup` locally and in tests). These cases pin the decision for
// each argument and environment electron-builder 26.18.1 can hand it
// (app-builder-lib out/codeSign/windowsSignToolManager.js `signFile`).
//
// Mock justification: `run` is replaced by a recorder in the decision cases,
// because the real signer needs Windows, signtool.exe and a certificate. The
// last case runs the real script through the real default export, which on
// this (non-Windows) host must refuse and make the hook throw; signing itself
// is covered on a Windows runner by the release job's signature checks.
//
//   node --test tests/custom_sign_hook_test.cjs

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const hook = require('../electron-app/build-resources/customSign.cjs');

const AZURE = {
  AZURE_CODE_SIGNING_ENDPOINT: 'https://eus.codesigning.azure.net',
  AZURE_CODE_SIGNING_NAME: 'account',
  AZURE_CERT_PROFILE_NAME: 'profile',
  AZURE_TENANT_ID: 'tenant',
  AZURE_CLIENT_ID: 'client',
  AZURE_CLIENT_SECRET: 'azure-secret-value',
};
const LOCAL = {
  WIN_CSC_LINK: 'C:\\Users\\dev\\codesign.pfx',
  WIN_CSC_KEY_PASSWORD: 'pfx-secret-value',
};
const FILE = 'C:\\build\\electron-app\\release\\0.7.0\\Agent Harbor Setup 0.7.0.exe';

/** The configuration electron-builder passes, with the fields the hook reads. */
function config(overrides = {}) {
  return { path: FILE, hash: 'sha256', isNest: false, name: 'Agent Harbor', ...overrides };
}

function recorder() {
  const calls = [];
  const run = (command, args, options) => {
    calls.push({ command, args, options });
  };
  return { calls, run };
}

test('Azure credentials sign through sign-windows-local.sh --sign-file', () => {
  const plan = hook.planSigning(config(), AZURE);
  assert.equal(plan.action, 'sign');
  assert.equal(plan.mode, 'azure');
  assert.equal(plan.command, 'bash');
  assert.deepEqual(plan.args, [hook.SIGN_SCRIPT, '--sign-file', FILE]);
});

test('the signing script the hook names exists', () => {
  assert.ok(fs.statSync(hook.SIGN_SCRIPT).isFile(), hook.SIGN_SCRIPT);
  assert.equal(path.basename(hook.SIGN_SCRIPT), 'sign-windows-local.sh');
});

test('the development certificate signs when Azure is not configured', () => {
  const plan = hook.planSigning(config(), LOCAL);
  assert.equal(plan.action, 'sign');
  assert.equal(plan.mode, 'local');
  assert.deepEqual(plan.args, [hook.SIGN_SCRIPT, '--sign-file', FILE]);
});

test('Azure wins when both are configured, as in sign-windows-local.sh', () => {
  assert.equal(hook.planSigning(config(), { ...LOCAL, ...AZURE }).mode, 'azure');
});

test('no credentials and signing not required: the file is left unsigned', () => {
  const plan = hook.planSigning(config(), {});
  assert.equal(plan.action, 'skip');
  assert.match(plan.reason, /no signing credentials/);
  assert.equal(hook.planSigning(config(), { AH_WINDOWS_SIGNING_REQUIRED: 'false' }).action, 'skip');
});

test('no credentials while the release requires signing is an error', () => {
  assert.throws(
    () => hook.planSigning(config(), { AH_WINDOWS_SIGNING_REQUIRED: 'true' }),
    /AH_WINDOWS_SIGNING_REQUIRED.*no signing credentials/s,
  );
});

test('only the SHA-256 pass signs; any other digest is a configuration error', () => {
  // electron-builder calls the hook once per entry of
  // win.signtoolOptions.signingHashAlgorithms (default ["sha1", "sha256"]
  // for .exe, ["sha1"] for .msi), so a SHA-1 call means the yml lost
  // `signingHashAlgorithms: [sha256]`, and an MSI would be signed with SHA-1.
  assert.throws(() => hook.planSigning(config({ hash: 'sha1' }), AZURE), /signingHashAlgorithms/);
  assert.throws(
    () => hook.planSigning(config({ hash: undefined }), AZURE),
    /signingHashAlgorithms/,
  );
  // The refusal does not depend on credentials being present.
  assert.throws(() => hook.planSigning(config({ hash: 'sha1' }), {}), /signingHashAlgorithms/);
});

test('a nested (second) signature is refused', () => {
  assert.throws(() => hook.planSigning(config({ isNest: true }), AZURE), /nested/);
});

test('a missing or empty path is an error', () => {
  assert.throws(() => hook.planSigning(config({ path: undefined }), AZURE), /path/);
  assert.throws(() => hook.planSigning(config({ path: '' }), AZURE), /path/);
  assert.throws(() => hook.planSigning(undefined, AZURE), /configuration/);
});

test('the path is one argument, and no secret is ever on the command line', () => {
  const plan = hook.planSigning(config(), { ...AZURE, ...LOCAL });
  assert.equal(plan.args.filter(a => a === FILE).length, 1);
  for (const arg of [plan.command, ...plan.args]) {
    assert.doesNotMatch(arg, /azure-secret-value|pfx-secret-value/);
  }
});

test('signFile runs the plan with the given environment, which carries the secrets', async () => {
  const { calls, run } = recorder();
  const env = { ...AZURE, PATH: '/usr/bin' };
  await hook.signFile(config(), { env, run });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].command, 'bash');
  assert.deepEqual(calls[0].args, [hook.SIGN_SCRIPT, '--sign-file', FILE]);
  assert.equal(calls[0].options.env, env);
});

test('signFile does nothing for a skipped file', async () => {
  const { calls, run } = recorder();
  await hook.signFile(config(), { env: {}, run });
  assert.equal(calls.length, 0);
});

test('a signer failure fails the build and names the file', async () => {
  const run = () => {
    throw new Error('signtool exited 1');
  };
  await assert.rejects(hook.signFile(config(), { env: AZURE, run }), e => {
    assert.match(e.message, /Agent Harbor Setup 0\.7\.0\.exe/);
    assert.match(e.message, /signtool exited 1/);
    return true;
  });
});

test('the default export runs the real script, which refuses to sign off Windows', async () => {
  if (process.platform === 'win32') return; // the Windows runner signs for real
  const saved = { ...process.env };
  Object.assign(process.env, AZURE);
  try {
    await assert.rejects(hook.default(config()), /sign-windows-local\.sh/);
  } finally {
    for (const k of Object.keys(AZURE)) {
      if (saved[k] === undefined) delete process.env[k];
      else process.env[k] = saved[k];
    }
  }
});
