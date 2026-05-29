// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-builder afterPack hook — FSKit extension signing & profile embedding
//
// WHY afterPack (not afterSign):
//   afterPack runs AFTER the .app directory is assembled but BEFORE
//   electron-builder invokes @electron/osx-sign. This lets us sign the
//   extension first, and then electron-builder signs the host app on top,
//   satisfying Apple's inside-out signing requirement (TN2206).
//   If we used afterSign instead, the host app would already be sealed and
//   any modification to the extension would invalidate the host signature.
//
// WHY signIgnore is critical:
//   electron-builder normally signs every nested binary with entitlementsInherit.
//   That would overwrite the extension's FSKit-specific entitlements (app-sandbox,
//   fskit.fsmodule) with Electron helper entitlements (allow-jit, allow-unsigned-
//   executable-memory). The signIgnore regex in electron-builder.yml tells
//   @electron/osx-sign to skip AgentFSKitExtension.appex entirely, preserving
//   the correct signature we apply here.
//
// WHY separate entitlements:
//   The FSKit extension MUST have com.apple.security.app-sandbox (Apple requires
//   sandbox for FSKit modules) and MUST NOT have allow-jit or allow-unsigned-
//   executable-memory. The host app needs the opposite set. electron-builder's
//   single entitlementsInherit cannot express per-component entitlements, hence
//   the signIgnore + afterPack pattern.
//
// Provisioning profiles:
//   Both the host app and extension need their own provisioning profile
//   (embedded.provisionprofile) for Developer ID distribution. For development
//   builds with Apple Development certs and SIP disabled, profiles are optional
//   but recommended. CI passes explicit paths via PROVISION_PROFILE_APP /
//   PROVISION_PROFILE_EXTENSION env vars; local dev uses find-provisioning-
//   profile.sh to discover installed profiles by name.
//
// See: docs/contributors/how-to-set-up-code-signing-for-fskit-development.md
// See: docs/contributors/how-to-set-up-production-code-signing.md

const { execFileSync } = require('child_process');
const path = require('path');
const fs = require('fs');
const os = require('os');

exports.default = async function afterPack(context) {
  if (context.electronPlatformName !== 'darwin') return;

  const appName = context.packager.appInfo.productFilename;
  const appPath = path.join(context.appOutDir, `${appName}.app`);
  const extensionPath = path.join(appPath, 'Contents', 'Extensions', 'AgentFSKitExtension.appex');

  if (!fs.existsSync(extensionPath)) {
    console.log('  No FSKit extension found in bundle, skipping extension signing');
    return;
  }

  if (process.env.SKIP_CODESIGN === '1') {
    console.log('  SKIP_CODESIGN=1, skipping FSKit extension signing');
    return;
  }

  const projectRoot = path.resolve(__dirname, '..', '..');
  const findProfile = path.join(projectRoot, 'scripts', 'find-provisioning-profile.sh');
  const extensionEntitlements = path.join(
    projectRoot,
    'adapters',
    'macos',
    'xcode',
    'AgentFSKitExtension',
    'AgentFSKitExtension',
    'AgentFSKitExtension.entitlements',
  );

  const keychain = process.env.CODESIGN_KEYCHAIN || '';
  configureKeychain(keychain);

  let identity = process.env.CODESIGN_IDENTITY || process.env.CSC_NAME;
  if (!identity) {
    // Auto-discover signing identity from keychain, matching electron-builder behaviour.
    // Use the SHA-1 hash instead of the name to avoid "ambiguous" errors when
    // multiple certificates share the same common name.
    try {
      const args = ['find-identity', '-v', '-p', 'codesigning'];
      if (keychain) args.push(keychain);
      const out = execFileSync('security', args, { encoding: 'utf8' });
      const match = out.match(/^\s*\d+\)\s+([A-F0-9]+)\s+"(Apple Development:[^"]+)"/m);
      if (match) {
        identity = match[1];
        console.log(`  Auto-discovered signing identity: ${match[2]} (${identity})`);
      }
    } catch {
      // ignore — will fall through to the skip below
    }
  }
  if (!identity) {
    throw new Error(
      'No FSKit signing identity found. Run `just user-setup` or set CODESIGN_IDENTITY/CSC_NAME. ' +
        'Use SKIP_CODESIGN=1 only when a later release step signs the complete app bundle.',
    );
  }

  verifySigningIdentity(identity, keychain);

  // --- Embed provisioning profiles ---

  // Extension profile
  embedProfile({
    label: 'extension',
    destPath: path.join(extensionPath, 'Contents', 'embedded.provisionprofile'),
    envVar: 'PROVISION_PROFILE_EXTENSION',
    profileName: 'AgentHarborFS_Provisioning_Profile',
    findProfile,
  });

  // Host app profile
  embedProfile({
    label: 'host app',
    destPath: path.join(appPath, 'Contents', 'embedded.provisionprofile'),
    envVar: 'PROVISION_PROFILE_APP',
    profileName: 'Agent_Harbor_Development',
    findProfile,
  });

  // --- Sign the extension with its own entitlements ---

  // Inside-out signing: sign the binary first, then the bundle.
  // codesign --deep doesn't properly bind the binary to the bundle's
  // Info.plist for appex bundles, producing a malformed signature where
  // the bundle "Executable" points to Info.plist instead of the Mach-O.
  const extensionBinary = path.join(extensionPath, 'Contents', 'MacOS', 'AgentFSKitExtension');

  console.log('  Signing FSKit extension binary...');
  execFileSync(
    'codesign',
    codesignArgs(identity, keychain, ['--options', 'runtime', extensionBinary]),
    { stdio: 'inherit' },
  );

  console.log('  Signing FSKit extension bundle...');
  execFileSync(
    'codesign',
    codesignArgs(identity, keychain, [
      '--entitlements',
      extensionEntitlements,
      '--options',
      'runtime',
      extensionPath,
    ]),
    { stdio: 'inherit' },
  );

  // Verify
  execFileSync('codesign', ['--verify', '--deep', '--strict', extensionPath], {
    stdio: 'inherit',
  });
  console.log('  FSKit extension signed and verified');
};

function configureKeychain(keychain) {
  if (!keychain) return;

  const password = process.env.CODESIGN_KEYCHAIN_PASSWORD || '';
  if (password) {
    execFileSync('security', ['unlock-keychain', '-p', password, keychain], { stdio: 'inherit' });
    execFileSync(
      'security',
      [
        'set-key-partition-list',
        '-S',
        'apple-tool:,apple:,codesign:',
        '-s',
        '-k',
        password,
        keychain,
      ],
      { stdio: 'inherit' },
    );
  }

  execFileSync(
    'security',
    ['list-keychains', '-d', 'user', '-s', keychain, '/Library/Keychains/System.keychain'],
    {
      stdio: 'inherit',
    },
  );
}

function codesignArgs(identity, keychain, args) {
  const fullArgs = ['--force', '--sign', identity];
  if (keychain) fullArgs.push('--keychain', keychain);
  fullArgs.push(...args);
  return fullArgs;
}

function verifySigningIdentity(identity, keychain) {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'agent-harbor-codesign-preflight-'));
  const probe = path.join(tmpDir, 'codesign-probe');
  try {
    fs.copyFileSync('/bin/echo', probe);
    execFileSync('codesign', codesignArgs(identity, keychain, ['--options', 'runtime', probe]), {
      stdio: 'pipe',
    });
  } catch (error) {
    const stderr = error.stderr ? error.stderr.toString().trim() : '';
    const detail = stderr ? `\n\ncodesign output:\n${stderr}` : '';
    throw new Error(
      `Signing identity '${identity}' is present but cannot sign binaries. ` +
        'On local machines this usually means the login keychain is locked or the private key ACL does not allow non-interactive codesign. ' +
        'Unlock the keychain, run `just user-setup`, or set CODESIGN_KEYCHAIN and CODESIGN_KEYCHAIN_PASSWORD for a build keychain.' +
        detail,
    );
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Embed a provisioning profile into the bundle.
 * Tries the explicit env var path first, then falls back to searching
 * installed profiles by name via find-provisioning-profile.sh.
 */
function embedProfile({ label, destPath, envVar, profileName, findProfile }) {
  // Try explicit env var first (used by CI)
  const envPath = process.env[envVar];
  if (envPath && fs.existsSync(envPath)) {
    fs.copyFileSync(envPath, destPath);
    console.log(`  Embedded ${label} provisioning profile (from ${envVar})`);
    return;
  }

  // Fall back to searching installed profiles by name
  if (fs.existsSync(findProfile)) {
    try {
      execFileSync(findProfile, ['--copy-to', destPath, profileName], {
        stdio: 'inherit',
      });
      console.log(`  Embedded ${label} provisioning profile (from system)`);
    } catch {
      console.log(`  No ${label} provisioning profile found, skipping embed`);
    }
  }
}
