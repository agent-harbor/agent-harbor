// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Windows signing hook of electron-builder (`win.signtoolOptions.sign` in
// electron-builder.yml). electron-builder calls it for every file it signs,
// each at the point where that file is final and before anything packs or
// hashes it:
//   - every .exe, .dll and .node it copies into the package (extraResources
//     are signed as they are copied; win.signExts adds .dll and .node);
//   - the app executable, after its resources are edited;
//   - elevate.exe and the NSIS uninstaller;
//   - the NSIS installer, before electron-builder writes latest.yml and the
//     .blockmap from it, and the MSI.
// So the installers carry signed binaries and the update metadata hashes the
// signed installer (specs/Packaging.md § "Code Signing"; decision MSI4 (a) of
// bpp-msi-only-question.md, Zahary Karadjov, 2026-11-25).
//
// The hook only decides; `scripts/sign-windows-local.sh --sign-file <path>`
// signs, so CI and local builds share one signer and its credential checks:
//   AZURE_CODE_SIGNING_ENDPOINT set   Azure Artifact Signing (signtool.exe and
//                                     the Azure.CodeSigning.Dlib.dll), with
//                                     AZURE_CODE_SIGNING_NAME,
//                                     AZURE_CERT_PROFILE_NAME, AZURE_TENANT_ID,
//                                     AZURE_CLIENT_ID, AZURE_CLIENT_SECRET
//   else WIN_CSC_LINK set             the development certificate from
//                                     `just user-setup` (WIN_CSC_LINK,
//                                     WIN_CSC_KEY_PASSWORD)
//   else                              the file stays unsigned, unless
//                                     AH_WINDOWS_SIGNING_REQUIRED=true (the
//                                     release's signing gate), which fails
// The credentials reach the script through the environment only, never its
// command line.
//
// electron-builder calls the hook once per digest in
// `win.signtoolOptions.signingHashAlgorithms` (app-builder-lib 26.18.1,
// out/codeSign/windowsSignToolManager.js `signFile`). The yml sets
// [sha256]; any other call means that setting was lost, so the hook refuses
// it rather than sign an MSI with SHA-1 or an executable twice.
//
// The `.cjs` extension is required: electron-app/package.json declares
// `type: module`, so a `.js` file would be parsed as ESM and the
// `module.require(...)` calls below would fail to load.
//
// See docs/contributors/how-to-set-up-production-code-signing.md.
// Tested by tests/custom_sign_hook_test.cjs.

// Electron Builder loads this hook as CommonJS; use the module-scoped loader explicitly.
const { execFileSync } = module.require('node:child_process');
const path = module.require('node:path');

/**
 * The signer every mode goes through, with forward slashes: Git Bash opens
 * `C:/…/sign-windows-local.sh` as given, whatever it makes of backslashes.
 */
const SIGN_SCRIPT = path
  .resolve(__dirname, '..', '..', 'scripts', 'sign-windows-local.sh')
  .split(path.sep)
  .join('/');

/**
 * Decide what to do with one file electron-builder asks to sign.
 *
 * @param {{path?: string, hash?: string, isNest?: boolean}} configuration
 *   electron-builder's CustomWindowsSignTaskConfiguration.
 * @param {Record<string, string | undefined>} env The environment to read.
 * @returns {{action: 'skip', reason: string} |
 *   {action: 'sign', mode: 'azure' | 'local', command: string, args: string[]}}
 * @throws {Error} on a configuration electron-builder should never send, or
 *   when signing is required and no credentials are set.
 */
function planSigning(configuration, env) {
  if (configuration == null || typeof configuration !== 'object') {
    throw new Error('customSign: electron-builder passed no signing configuration');
  }
  const file = configuration.path;
  if (typeof file !== 'string' || file === '') {
    throw new Error('customSign: the signing configuration has no file path');
  }
  if (configuration.hash !== 'sha256') {
    throw new Error(
      `customSign: asked for a ${configuration.hash ?? 'unnamed'} signature of ${file}; ` +
        'win.signtoolOptions.signingHashAlgorithms in electron-builder.yml must be [sha256]',
    );
  }
  if (configuration.isNest) {
    throw new Error(
      `customSign: asked for a nested signature of ${file}; only one SHA-256 signature is made`,
    );
  }

  let mode = null;
  if (env.AZURE_CODE_SIGNING_ENDPOINT) mode = 'azure';
  else if (env.WIN_CSC_LINK) mode = 'local';

  if (mode === null) {
    const reason = `no signing credentials (AZURE_CODE_SIGNING_ENDPOINT or WIN_CSC_LINK) are set`;
    if (env.AH_WINDOWS_SIGNING_REQUIRED === 'true') {
      throw new Error(
        `customSign: AH_WINDOWS_SIGNING_REQUIRED=true, but ${reason}; cannot sign ${file}`,
      );
    }
    return { action: 'skip', reason };
  }
  return { action: 'sign', mode, command: 'bash', args: [SIGN_SCRIPT, '--sign-file', file] };
}

/**
 * Sign one file, or leave it unsigned when the plan says so.
 *
 * @param {object} configuration electron-builder's signing configuration.
 * @param {{env?: Record<string, string | undefined>,
 *   run?: (command: string, args: string[], options: object) => void}} [deps]
 *   The environment and the process runner (execFileSync by default).
 */
async function signFile(configuration, deps = {}) {
  const env = deps.env ?? process.env;
  const run = deps.run ?? ((command, args, options) => execFileSync(command, args, options));
  const plan = planSigning(configuration, env);
  if (plan.action === 'skip') {
    console.log(`  customSign: not signing ${configuration.path}: ${plan.reason}`);
    return;
  }
  console.log(`  customSign: signing ${configuration.path} (${plan.mode})`);
  try {
    run(plan.command, plan.args, { stdio: 'inherit', env });
  } catch (e) {
    throw new Error(
      `customSign: ${path.basename(SIGN_SCRIPT)} --sign-file failed for ${configuration.path}: ${e.message}`,
    );
  }
}

exports.planSigning = planSigning;
exports.signFile = signFile;
exports.SIGN_SCRIPT = SIGN_SCRIPT;
exports.default = configuration => signFile(configuration);
