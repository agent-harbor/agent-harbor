// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// SDS21 deliverable 4 — the lighter, honestly-runnable check.
//
// Packaging and launching the Electron GUI is NOT feasible in the CI/dev
// environment this ran in (no network to install @electron/fuses or download
// Electron, the yarn workspace libs are unbuilt, and electron-builder is a
// heavy toolchain). The launch-based `test_electron_run_as_node_disabled` is
// therefore OUTSTANDING; see the SDS21 milestone block.
//
// What CAN be checked honestly without packaging: that the fuse configuration
// the build flips is set to the hardened values the spec requires
// (`specs/Sensitive-Store-Key-Custody.md` § Tier 1, "Client hardening"), and
// that the afterPack hook maps the binary path per platform. This script
// asserts exactly that and exits non-zero on any mismatch.
//
// Run:  node electron-app/build-resources/fuses.config.check.cjs

const assert = module.require('node:assert');

const { HARDENED_FUSES, SPEC_REQUIRED, FUSE_VERSION } = module.require('./fuses.config.cjs');
const { electronBinaryPath } = module.require('./flip-fuses.cjs');

let checks = 0;
function check(label, fn) {
  fn();
  checks += 1;
  console.log(`  ok  ${label}`);
}

check('targets @electron/fuses V1', () => {
  assert.strictEqual(FUSE_VERSION, '1');
});

check('RunAsNode is OFF', () => {
  assert.strictEqual(HARDENED_FUSES.RunAsNode, false);
});

check('the Node inspector is OFF (EnableNodeCliInspectArguments)', () => {
  assert.strictEqual(HARDENED_FUSES.EnableNodeCliInspectArguments, false);
});

check('NODE_OPTIONS is ignored (EnableNodeOptionsEnvironmentVariable)', () => {
  assert.strictEqual(HARDENED_FUSES.EnableNodeOptionsEnvironmentVariable, false);
});

check('asar integrity is ON (OnlyLoadAppFromAsar + EnableEmbeddedAsarIntegrityValidation)', () => {
  assert.strictEqual(HARDENED_FUSES.OnlyLoadAppFromAsar, true);
  assert.strictEqual(HARDENED_FUSES.EnableEmbeddedAsarIntegrityValidation, true);
});

check('the spec-required subset matches the applied hardened values', () => {
  for (const [name, value] of Object.entries(SPEC_REQUIRED)) {
    assert.strictEqual(
      HARDENED_FUSES[name],
      value,
      `fuse ${name} must be ${value} to satisfy the spec, got ${HARDENED_FUSES[name]}`,
    );
  }
});

check('the afterPack hook resolves the Linux Electron binary', () => {
  const linux = electronBinaryPath({
    electronPlatformName: 'linux',
    appOutDir: '/out/linux-unpacked',
    packager: { executableName: 'agent-harbor', appInfo: { productFilename: 'Agent Harbor' } },
  });
  assert.strictEqual(linux, '/out/linux-unpacked/agent-harbor');
});

check('the afterPack hook resolves the macOS and Windows binaries', () => {
  const mac = electronBinaryPath({
    electronPlatformName: 'darwin',
    appOutDir: '/out/mac',
    packager: { appInfo: { productFilename: 'Agent Harbor' } },
  });
  assert.strictEqual(mac, '/out/mac/Agent Harbor.app/Contents/MacOS/Agent Harbor');
  const win = electronBinaryPath({
    electronPlatformName: 'win32',
    appOutDir: '/out/win',
    packager: { appInfo: { productFilename: 'Agent Harbor' } },
  });
  assert.strictEqual(win, '/out/win/Agent Harbor.exe');
});

console.log(`\nfuses.config.check: ${checks} checks passed`);
