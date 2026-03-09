// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Custom signing hook for electron-builder that uses AzureSignTool
// to sign Windows executables with a certificate stored in Azure Key Vault.
//
// This file is NOT referenced in electron-builder.yml by default.
// It is activated only in CI via a CLI override:
//
//   electron-builder --win --x64 \
//     --config.win.signtoolOptions.sign=build-resources/customSign.js
//
// For local development, electron-builder uses WIN_CSC_LINK and
// WIN_CSC_KEY_PASSWORD directly (no custom hook needed).
//
// Required environment variables (set as GitHub Actions secrets):
//   AZURE_KEY_VAULT_URI    - Key Vault URL (https://xxx.vault.azure.net)
//   AZURE_CLIENT_ID        - Service principal application (client) ID
//   AZURE_CLIENT_SECRET    - Service principal client secret
//   AZURE_TENANT_ID        - Azure AD tenant ID
//   AZURE_CERT_NAME        - Certificate name in Key Vault

const { execSync } = require("child_process");

exports.default = async function (configuration) {
  if (!process.env.AZURE_KEY_VAULT_URI) {
    console.log(
      `Skipping signing (no AZURE_KEY_VAULT_URI): ${configuration.path}`
    );
    return;
  }

  console.log(`Signing: ${configuration.path}`);

  execSync(
    `AzureSignTool sign ` +
      `-kvu "${process.env.AZURE_KEY_VAULT_URI}" ` +
      `-kvi "${process.env.AZURE_CLIENT_ID}" ` +
      `-kvt "${process.env.AZURE_TENANT_ID}" ` +
      `-kvs "${process.env.AZURE_CLIENT_SECRET}" ` +
      `-kvc "${process.env.AZURE_CERT_NAME}" ` +
      `-tr http://timestamp.digicert.com ` +
      `-td sha256 ` +
      `-fd sha256 ` +
      `"${configuration.path}"`,
    { stdio: "inherit" }
  );
};
