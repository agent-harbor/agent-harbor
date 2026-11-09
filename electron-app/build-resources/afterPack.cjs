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
//   @electron/osx-sign to skip AgentHarborFSKitExtension.appex entirely, preserving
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

// Electron Builder loads this hook as CommonJS; use the module-scoped loader explicitly.
const { execFileSync } = module.require('node:child_process');
const path = module.require('node:path');
const fs = module.require('node:fs');
const os = module.require('node:os');

const { electronBinaryPath, flipHardenedFuses, hardenedFuseWire } =
  module.require('./flip-fuses.cjs');

/** The shell dispatcher installed in place of the Linux Electron executable. */
const LINUX_DISPATCHER = path.join(__dirname, 'linux-dispatcher.sh');

exports.default = async function afterPack(context) {
  // SDS21 deliverable 4: flip the hardened Electron fuses (RunAsNode off, Node
  // inspector off, asar integrity on) on EVERY platform — the Linux GUI build
  // included — before the platform-specific signing below, so the flipped
  // fuses are covered by the final signature. See flip-fuses.cjs.
  const linuxExecutable =
    context.electronPlatformName === 'linux' ? electronBinaryPath(context) : null;
  const dispatcherInstalled = linuxExecutable !== null && isDispatcherInstalled(linuxExecutable);
  const fusedBinary = await flipHardenedFuses(
    context,
    dispatcherInstalled ? `${linuxExecutable}.bin` : electronBinaryPath(context),
  );
  console.log(`  Flipped hardened Electron fuses on ${fusedBinary}`);

  if (linuxExecutable !== null) {
    // After the fuse flip, so the renamed file is the fused one.
    if (!dispatcherInstalled) installLinuxDispatcher(linuxExecutable);
    console.log(`  Installed the AppImage dispatcher as ${linuxExecutable}`);
    // extraResources silently skips absent sources. Verify the assembled
    // helper and its full ELF runtime before producing any installer format.
    const architecture = { 1: 'x64', 3: 'arm64' }[context.arch];
    if (!architecture) throw new Error(`unsupported Linux architecture: ${context.arch}`);
    execFileSync(
      'python3',
      [
        path.resolve(context.packager.projectDir, '../scripts/linux-background-package.py'),
        'verify',
        '--package',
        path.join(context.appOutDir, 'resources'),
        '--launcher-directory',
        'cli',
        '--arch',
        architecture,
        '--app-directory',
        context.appOutDir,
        '--executable',
        path.basename(linuxExecutable),
        '--dispatcher',
        LINUX_DISPATCHER,
        '--electron-fuses',
        JSON.stringify(hardenedFuseWire()),
      ],
      { stdio: 'inherit' },
    );
  }

  if (context.electronPlatformName !== 'darwin') return;

  const appName = context.packager.appInfo.productFilename;
  const appPath = path.join(context.appOutDir, `${appName}.app`);

  // Bundle-fixup for the ONNX Runtime dylib closure that `ah` loads at launch.
  // Runs FIRST and independently of FSKit extension signing (it must apply even
  // to bundles without the extension), and BEFORE electron-builder's own signing
  // pass so the rpath we add is covered by the final signature.
  await fixupOnnxRuntimeDylibs(appPath);

  // Tier 1 runs from its own app bundle inside this one; see
  // assembleBackgroundProcessApp. Independent of the FSKit extension below.
  assembleBackgroundProcessApp(appPath, context.packager.appInfo.version);

  const extensionPath = path.join(
    appPath,
    'Contents',
    'Extensions',
    'AgentHarborFSKitExtension.appex',
  );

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
    'AgentHarborFSKitExtension',
    'AgentHarborFSKitExtension',
    'AgentHarborFSKitExtension.entitlements',
  );

  const keychain = process.env.CODESIGN_KEYCHAIN || '';
  configureKeychain(keychain);

  const identity = discoverSigningIdentity(keychain);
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
  const extensionBinary = path.join(
    extensionPath,
    'Contents',
    'MacOS',
    'AgentHarborFSKitExtension',
  );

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

/**
 * Install the AppImage dispatcher (specs/Agent-Harbor-GUI.md § "Background
 * Process Login Start From an AppImage", Option 1).
 *
 * electron-builder's AppRun `exec`s `$APPDIR/<executable>` and offers no way
 * to replace AppRun itself, so the file it runs becomes
 * build-resources/linux-dispatcher.sh and Electron moves to
 * `<executable>.bin`. The .deb and .rpm are built from the same tree and get
 * the dispatcher too; it hands every start without `--background-process`
 * first to Electron unchanged. Linux packages are not signed, and this runs
 * before any installer is built, so the AppImage's blockmap and
 * latest-linux.yml describe the final file.
 */
function installLinuxDispatcher(executable) {
  const electron = `${executable}.bin`;
  fs.renameSync(executable, electron);
  fs.copyFileSync(LINUX_DISPATCHER, executable);
  fs.chmodSync(executable, 0o755);
}

/**
 * Whether `executable` already is the dispatcher with Electron beside it,
 * which only a second run of this hook on the same tree finds.
 */
function isDispatcherInstalled(executable) {
  return (
    fs.existsSync(`${executable}.bin`) &&
    fs.readFileSync(executable).equals(fs.readFileSync(LINUX_DISPATCHER))
  );
}

/**
 * Discover the codesigning identity (env override first, else auto-discover an
 * "Apple Development" identity from the keychain). Returns the SHA-1 hash (to
 * avoid "ambiguous" errors when multiple certs share a common name) or undefined.
 */
function discoverSigningIdentity(keychain) {
  const explicit = process.env.CODESIGN_IDENTITY || process.env.CSC_NAME;
  if (explicit) return explicit;
  try {
    const args = ['find-identity', '-v', '-p', 'codesigning'];
    if (keychain) args.push(keychain);
    const out = execFileSync('security', args, { encoding: 'utf8' });
    const match = out.match(/^\s*\d+\)\s+([A-F0-9]+)\s+"(Apple Development:[^"]+)"/m);
    if (match) {
      console.log(`  Auto-discovered signing identity: ${match[2]} (${match[1]})`);
      return match[1];
    }
  } catch {
    // ignore — caller decides whether a missing identity is fatal
  }
  return undefined;
}

/** Return the LC_RPATH entries of a Mach-O binary. */
function machoRpaths(binary) {
  try {
    const lines = execFileSync('otool', ['-l', binary], { encoding: 'utf8' }).split('\n');
    const rpaths = [];
    for (let i = 0; i < lines.length; i++) {
      if (!lines[i].includes('cmd LC_RPATH')) continue;
      for (let j = i + 1; j < Math.min(i + 4, lines.length); j++) {
        const m = lines[j].match(/^\s*path (.+?) \(offset/);
        if (m) {
          rpaths.push(m[1]);
          break;
        }
      }
    }
    return rpaths;
  } catch {
    return [];
  }
}

/**
 * Make the ONNX Runtime dylib closure that `ah` loads self-contained.
 *
 * `ah` links ONNX Runtime dynamically (fastembed -> ah-semantic-index, plus the
 * voice neural-vad-onnx feature) as a load-time `@rpath/libonnxruntime.<ver>.dylib`
 * dependency, but carries no rpath. electron-builder stages the relocatable dylib
 * closure at Contents/Resources/cli/lib (see build-onnxruntime-portable-darwin).
 * Here we add a `@loader_path/lib` rpath to `ah` so `@rpath` resolves to that
 * colocated closure, sign the dylibs + re-sign `ah` with the app's Team ID
 * (hardened-runtime Library Validation requires same-Team signatures), and run a
 * guard that fails the build if any `@rpath` dylib is still unresolved.
 *
 * Without this, shipped `ah` aborts at launch on machines with no /nix/store:
 *   dyld: Library not loaded: @rpath/libonnxruntime.<ver>.dylib
 */
async function fixupOnnxRuntimeDylibs(appPath) {
  const cliDir = path.join(appPath, 'Contents', 'Resources', 'cli');
  const ahBin = path.join(cliDir, 'ah');
  const libDir = path.join(cliDir, 'lib');

  if (!fs.existsSync(ahBin)) {
    console.log('  No cli/ah in bundle, skipping ONNX Runtime dylib fixup');
    return;
  }

  // Drop any baked /nix/store rpath — the dev shell's RUSTFLAGS adds one so the
  // raw dev/CI binary resolves onnxruntime, but it is dead and unclean inside a
  // shipped bundle (the closure below is the real source).
  for (const rp of machoRpaths(ahBin)) {
    if (rp.startsWith('/nix/store/')) {
      console.log(`  Removing baked /nix/store rpath from cli/ah: ${rp}`);
      execFileSync('install_name_tool', ['-delete_rpath', rp, ahBin], { stdio: 'inherit' });
    }
  }

  // Add the rpath so @rpath/libonnxruntime.<ver>.dylib resolves to cli/lib.
  const RPATH = '@loader_path/lib';
  if (machoRpaths(ahBin).includes(RPATH)) {
    console.log(`  cli/ah already has rpath ${RPATH}`);
  } else {
    console.log(`  Adding rpath ${RPATH} to cli/ah for bundled ONNX Runtime...`);
    execFileSync('install_name_tool', ['-add_rpath', RPATH, ahBin], { stdio: 'inherit' });
  }

  // Sign the bundled dylibs and re-sign `ah` (the rpath edit invalidated its
  // signature). electron-builder re-signs `ah` afterward with entitlements; doing
  // it here keeps the bundle valid regardless and guarantees the dylibs — which
  // electron-builder's walk may not cover — carry a same-Team signature.
  if (process.env.SKIP_CODESIGN === '1') {
    console.log('  SKIP_CODESIGN=1, skipping ONNX Runtime dylib signing');
  } else {
    const keychain = process.env.CODESIGN_KEYCHAIN || '';
    configureKeychain(keychain);
    const identity = discoverSigningIdentity(keychain);
    if (!identity) {
      console.log(
        '  No signing identity found; skipping ONNX Runtime dylib signing ' +
          '(a later release step must sign the complete bundle).',
      );
    } else {
      verifySigningIdentity(identity, keychain);
      if (fs.existsSync(libDir)) {
        const dylibs = fs.readdirSync(libDir).filter(f => f.endsWith('.dylib'));
        console.log(`  Signing ${dylibs.length} bundled ONNX Runtime dylibs...`);
        for (const d of dylibs) {
          execFileSync(
            'codesign',
            codesignArgs(identity, keychain, ['--options', 'runtime', path.join(libDir, d)]),
            { stdio: 'pipe' },
          );
        }
      } else {
        console.log(`  WARNING: ${libDir} missing — ONNX Runtime closure not staged?`);
      }
      execFileSync('codesign', codesignArgs(identity, keychain, ['--options', 'runtime', ahBin]), {
        stdio: 'pipe',
      });
    }
  }

  // Guard: fail the build if `ah` still has an unresolved @rpath dylib (i.e. the
  // closure wasn't staged) or references /nix/store.
  const verifyScript = path.join(
    path.resolve(__dirname, '..', '..'),
    'scripts',
    'verify-macos-bundle-portable.sh',
  );
  console.log('  Verifying ONNX Runtime dylib closure is resolvable...');
  execFileSync(verifyScript, [ahBin], { stdio: 'inherit' });
}

/**
 * Move the resident Tier-1 launcher (`ah-background`, staged by extraResources at
 * Contents/Resources/cli) into its own bundle,
 * Contents/Library/LoginItems/Agent Harbor Background Process.app, and sign it.
 *
 * The bundle gives Tier 1 a notification identity (UNUserNotificationCenter
 * refuses unbundled processes), its own microphone prompt for hold-to-talk,
 * and no Dock icon (LSUIElement). It is signed here with its own entitlements
 * (crates/ah-background/macos/entitlements.plist) and excluded from
 * electron-builder's pass by signIgnore, like the FSKit extension; the host
 * signature then seals it. See specs/Auto-Daemonization.md § "Tier 1".
 */
function assembleBackgroundProcessApp(appPath, version) {
  const staged = path.join(appPath, 'Contents', 'Resources', 'cli', 'ah-background');
  if (!fs.existsSync(staged)) {
    console.log('  No ah-background in the bundle, skipping Agent Harbor Background Process.app');
    return;
  }
  const projectRoot = path.resolve(__dirname, '..', '..');
  const bundleSourceDir = path.join(projectRoot, 'crates', 'ah-background', 'macos');
  const loginItems = path.join(appPath, 'Contents', 'Library', 'LoginItems');
  fs.mkdirSync(loginItems, { recursive: true });
  execFileSync(
    path.join(bundleSourceDir, 'make-app-bundle.sh'),
    [staged, loginItems, version, path.join(__dirname, '..', 'assets', 'icon.icns')],
    { stdio: 'inherit' },
  );
  fs.rmSync(staged);
  const bundleApp = path.join(loginItems, 'Agent Harbor Background Process.app');

  if (process.env.SKIP_CODESIGN === '1') {
    console.log('  SKIP_CODESIGN=1, skipping Agent Harbor Background Process.app signing');
    return;
  }
  const keychain = process.env.CODESIGN_KEYCHAIN || '';
  configureKeychain(keychain);
  const identity = discoverSigningIdentity(keychain);
  if (!identity) {
    // electron-builder leaves the host unsigned too in this case.
    console.log('  No signing identity, leaving Agent Harbor Background Process.app unsigned');
    return;
  }
  console.log('  Signing Agent Harbor Background Process.app...');
  execFileSync(
    'codesign',
    codesignArgs(identity, keychain, [
      '--entitlements',
      path.join(bundleSourceDir, 'entitlements.plist'),
      '--options',
      'runtime',
      '--timestamp',
      bundleApp,
    ]),
    { stdio: 'inherit' },
  );
  execFileSync('codesign', ['--verify', '--deep', '--strict', bundleApp], {
    stdio: 'inherit',
  });
}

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
