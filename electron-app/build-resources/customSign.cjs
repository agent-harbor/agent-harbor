// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Custom signing hook for electron-builder that uses Azure Artifact Signing
// (formerly Azure Trusted Signing) to sign Windows executables.
//
// This file is NOT referenced in electron-builder.yml by default — wiring
// a custom hook into `win.signtoolOptions.sign` would make electron-builder
// use ONLY this hook and bypass the native WIN_CSC_LINK path. It is
// activated only in CI via a CLI override:
//
//   electron-builder --win --x64 \
//     --config.win.signtoolOptions.sign=build-resources/customSign.cjs
//
// The `.cjs` extension is required: electron-app/package.json declares
// `type: module`, so a `.js` file would be parsed as ESM and the
// `module.require(...)` calls below would fail to load.
//
// For local development, electron-builder uses WIN_CSC_LINK and
// WIN_CSC_KEY_PASSWORD directly (no custom hook needed).
//
// Required environment variables (set as GitHub Actions secrets):
//   AZURE_CODE_SIGNING_ENDPOINT  - e.g. https://eus.codesigning.azure.net
//   AZURE_CODE_SIGNING_NAME      - Artifact Signing Account name
//   AZURE_CERT_PROFILE_NAME      - Certificate Profile name
//   AZURE_TENANT_ID              - Microsoft Entra tenant ID
//   AZURE_CLIENT_ID              - App registration client ID
//   AZURE_CLIENT_SECRET          - App registration client secret
//
// The dlib (Azure.CodeSigning.Dlib.dll) must be installed via:
//   winget install -e --id Microsoft.Azure.ArtifactSigningClientTools
//
// See docs/contributors/how-to-set-up-production-code-signing.md

// Electron Builder loads this hook as CommonJS; use the module-scoped loader explicitly.
const { execSync } = module.require('node:child_process');
const path = module.require('node:path');
const fs = module.require('node:fs');
const os = module.require('node:os');

// Locate the Azure.CodeSigning.Dlib.dll
function findDlib() {
  // Check WinGet install location first (both arm64 and x64)
  for (const arch of ['arm64', 'x64']) {
    const wingetPath = path.join(
      process.env.LOCALAPPDATA || '',
      'Microsoft',
      'MicrosoftTrustedSigningClientTools',
      arch,
      'Azure.CodeSigning.Dlib.dll',
    );
    if (fs.existsSync(wingetPath)) return wingetPath;
  }

  // Check AZURE_DLIB_PATH override
  if (process.env.AZURE_DLIB_PATH && fs.existsSync(process.env.AZURE_DLIB_PATH)) {
    return process.env.AZURE_DLIB_PATH;
  }

  return null;
}

exports.default = async function (configuration) {
  if (!process.env.AZURE_CODE_SIGNING_ENDPOINT) {
    console.log(`Skipping signing (no AZURE_CODE_SIGNING_ENDPOINT): ${configuration.path}`);
    return;
  }

  const dlib = findDlib();
  if (!dlib) {
    throw new Error(
      'Azure.CodeSigning.Dlib.dll not found. ' +
        'Install via: winget install -e --id Microsoft.Azure.ArtifactSigningClientTools ' +
        'or set AZURE_DLIB_PATH to the dll location.',
    );
  }

  // Write a temporary metadata.json for this signing session
  const metadata = {
    Endpoint: process.env.AZURE_CODE_SIGNING_ENDPOINT,
    CodeSigningAccountName: process.env.AZURE_CODE_SIGNING_NAME,
    CertificateProfileName: process.env.AZURE_CERT_PROFILE_NAME,
  };
  const metadataPath = path.join(os.tmpdir(), 'ah-signing-metadata.json');
  fs.writeFileSync(metadataPath, JSON.stringify(metadata, null, 2));

  console.log(`Signing: ${configuration.path}`);

  execSync(
    `signtool.exe sign /v /fd SHA256 ` +
      `/tr "http://timestamp.acs.microsoft.com" /td SHA256 ` +
      `/dlib "${dlib}" ` +
      `/dmdf "${metadataPath}" ` +
      `"${configuration.path}"`,
    { stdio: 'inherit' },
  );
};
