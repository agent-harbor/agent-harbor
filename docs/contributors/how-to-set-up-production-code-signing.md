# How to Set Up Production Code Signing for GitHub CI

This guide explains how to configure production code signing for macOS and
Windows in GitHub Actions so that release builds of AgentHarbor are properly
signed and pass platform gatekeepers (macOS Gatekeeper, Windows SmartScreen)
on end-user machines.

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
Developers doing local development should see
[how-to-set-up-code-signing-for-fskit-development.md](how-to-set-up-code-signing-for-fskit-development.md)
instead (macOS-specific).

---

# Part 1 — macOS Code Signing and Notarization

## Overview

Production signing uses a **Developer ID Application** certificate (not the
"Apple Development" certificate used locally). From macOS 10.15 onward, all
Developer ID-signed software must also be **notarized** before Gatekeeper will
allow users to open it.

The entire signing pipeline runs in GitHub Actions — no developer machine is
involved in production signing:

```
 GitHub Actions macOS runner
┌───────────────────────────────────────────────────────────────────────┐
│ Import cert  →  Build  →  Sign (Dev ID)  →  Notarize  →  Staple  →  DMG │
│ from secrets    (M6)     inside-out         notarytool    stapler        │
└───────────────────────────────────────────────────────────────────────┘
```

## Prerequisites

| Requirement                          | Notes                                                                    |
| ------------------------------------ | ------------------------------------------------------------------------ |
| Apple Developer Program              | Paid membership ($99/year); Account Holder or Admin role                 |
| Developer ID Application certificate | For signing `.app` bundles                                               |
| App Store Connect API key            | For authenticating `notarytool` in CI                                    |
| Apple entitlement approvals          | `system-extension.install` (restricted); `fskit.fsmodule` (check portal) |
| GitHub repository admin access       | For managing repository secrets                                          |

## Step 1 — Obtain a Developer ID Certificate

> **Important:** Only one person (typically the team admin) needs to create and
> export this certificate. It is shared via GitHub Secrets — not distributed to
> individual developers.

### Create the Certificate

1. Open **Xcode > Settings > Accounts**.
2. Select the team account (`22N368X833`).
3. Click **Manage Certificates...**.
4. Click **+** and choose **Developer ID Application**.
5. Xcode creates the certificate and installs it in your login keychain.

Alternatively, create it via the
[Apple Developer Portal](https://developer.apple.com/account/resources/certificates/list):
select **Developer ID Application**, upload a CSR from Keychain Access, and
install the downloaded `.cer` file.

### Export the Certificate for CI

1. In **Keychain Access**, find the "Developer ID Application" certificate under
   **login > My Certificates**.
2. Expand it to reveal the private key, then select **both** the certificate and
   the private key.
3. Right-click > **Export 2 Items...** > save as `.p12` with a strong password.
4. **Re-package with modern encryption** (macOS defaults to deprecated RC2
   encryption that modern OpenSSL rejects):
   ```bash
   openssl pkcs12 -in original.p12 -out temp.pem -nodes -legacy
   openssl pkcs12 -in temp.pem -export -out modern.p12 -aes256
   rm temp.pem
   ```
5. Base64-encode the `.p12`:
   ```bash
   base64 -i modern.p12 | pbcopy
   ```
6. Delete the `.p12` and `.pem` files from disk.

> **Security:** The private key is extremely sensitive. Never share it via
> email, Slack, or unencrypted storage. Only store it in GitHub Secrets and
> in the login keychain of authorized machines.

Reference: [Apple — Signing Mac Software with Developer ID](https://developer.apple.com/developer-id/)

## Step 2 — Create an App Store Connect API Key

The API key authenticates `notarytool` in CI without requiring an Apple ID
password or interactive login.

1. Go to [App Store Connect > Users and Access > Integrations > Team Keys](https://appstoreconnect.apple.com/access/integrations/api).
2. Click **+** to generate a new API key with **Developer** access.
3. Download the `.p8` key file (**can only be downloaded once**).
4. Note the **Key ID** and **Issuer ID** displayed on the page.
5. Base64-encode the `.p8` file:
   ```bash
   base64 -i AuthKey_XXXXXXXX.p8 | pbcopy
   ```

## Step 3 — Request Apple Entitlements

The FSKit extension and host app require entitlements that may need Apple
approval before they can be used with Developer ID distribution.

### Required Entitlements

| Entitlement                                    | Component       | Status                                    |
| ---------------------------------------------- | --------------- | ----------------------------------------- |
| `com.apple.developer.fskit.fsmodule`           | FSKit extension | Check portal — may be standard or managed |
| `com.apple.developer.system-extension.install` | Host app        | **Restricted** — requires Apple approval  |
| `com.apple.security.app-sandbox`               | FSKit extension | Standard                                  |

### How to Request

1. **Check current status:** Go to
   [Certificates, Identifiers & Profiles > Identifiers](https://developer.apple.com/account/resources/identifiers/list).
   Select the App ID (`com.agentharbor.AgentHarbor`). Check which capabilities
   are listed and whether any show "Configurable" or a request link.

2. **Request `system-extension.install`:** Submit the
   [System Extension Request Form](https://developer.apple.com/contact/request/system-extension/).
   Provide:
   - App ID: `com.agentharbor.AgentHarbor`
   - Team ID: `22N368X833`
   - Description: "AgentHarbor hosts an FSKit filesystem extension
     (AgentFSKitExtension) that provides copy-on-write filesystem snapshots for
     AI coding agent sandboxing."
   - Apple typically responds within 1–2 weeks.

3. **Request `fskit.fsmodule` (if needed):** FSKit is new (macOS 15.4+). If the
   entitlement does not appear as available for Developer ID in the portal:
   - File a request via [Feedback Assistant](https://developer.apple.com/bug-reporting/)
   - Or contact [Apple Developer Support](https://developer.apple.com/contact/)
   - Reference: [Supported Capabilities (macOS)](https://developer.apple.com/help/account/reference/supported-capabilities-macos/)

> **Timeline:** Start the entitlement request process early — Apple approval can
> take 1–2 weeks or longer. Development builds with SIP/AMFI disabled do not
> require approved entitlements.

## Step 4 — Create Provisioning Profiles

Once entitlements are approved, create Developer ID provisioning profiles.

### For the FSKit Extension

1. Go to [Profiles](https://developer.apple.com/account/resources/profiles/list)
   in the developer portal.
2. Click **+** > select **Developer ID** profile type.
3. Select App ID: `com.agentharbor.AgentHarbor.AgentHarborFS`
4. Select the Developer ID Application certificate.
5. Verify the FSKit entitlements are included.
6. Download the `.provisionprofile` file.

### For the Host App

1. Create another Developer ID profile.
2. Select App ID: `com.agentharbor.AgentHarbor`
3. Verify the `system-extension.install` entitlement is included.
4. Download the `.provisionprofile` file.

### Store Profiles for CI

Base64-encode each profile and add to GitHub Secrets:

```bash
base64 -i AgentHarborFS.provisionprofile | pbcopy
# Add as PROVISION_PROFILE_EXTENSION secret

base64 -i AgentHarbor.provisionprofile | pbcopy
# Add as PROVISION_PROFILE_APP secret
```

### How Profiles Are Used in the Build

The build script (`scripts/build-macos-bundle.sh`) embeds provisioning profiles into
the app bundle at these locations:

- **Host app:** `AgentHarbor.app/Contents/embedded.provisionprofile`
- **FSKit extension:** `AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex/Contents/embedded.provisionprofile`

The profiles link the code signing identity to the entitlements approved by Apple.
Without embedded profiles, the app will build and sign successfully but Gatekeeper
may reject it on machines with SIP enabled.

**Development builds:** When `PROVISION_PROFILE_APP` and `PROVISION_PROFILE_EXTENSION`
environment variables are not set, the build script skips profile embedding. This
allows local development without requiring production profiles.

**Production builds:** The CI workflow decodes profiles from secrets and passes
their paths to the build script via environment variables. The script then copies
the profiles into the bundle before code signing.

## Step 5 — Configure GitHub Secrets

Add these secrets to the GitHub repository (Settings > Secrets and variables >
Actions):

| Secret                        | Value                                               |
| ----------------------------- | --------------------------------------------------- |
| `PROD_MACOS_CERTIFICATE`      | Base64-encoded Developer ID Application `.p12`      |
| `PROD_MACOS_CERTIFICATE_PWD`  | Password for the `.p12` file                        |
| `APPLE_TEAM_ID`               | `22N368X833`                                        |
| `NOTARY_API_KEY`              | Base64-encoded App Store Connect API key (`.p8`)    |
| `NOTARY_API_KEY_ID`           | Key ID from App Store Connect                       |
| `NOTARY_API_ISSUER_ID`        | Issuer ID from App Store Connect                    |
| `PROVISION_PROFILE_APP`       | Base64-encoded host app provisioning profile        |
| `PROVISION_PROFILE_EXTENSION` | Base64-encoded FSKit extension provisioning profile |

## Step 6 — GitHub Actions Release Workflow

The release workflow runs on `v*` tag pushes. Below is the macOS signing job.

```yaml
# .github/workflows/release.yml (macOS job excerpt)
build-macos:
  runs-on: macos-latest # Apple Silicon runner
  steps:
    - uses: actions/checkout@v4

    - name: Import Code Signing Certificate
      env:
        CERTIFICATE: ${{ secrets.PROD_MACOS_CERTIFICATE }}
        CERTIFICATE_PWD: ${{ secrets.PROD_MACOS_CERTIFICATE_PWD }}
        KEYCHAIN_PASSWORD: ${{ github.run_id }}
      run: |
        # Decode certificate
        echo "$CERTIFICATE" | base64 --decode > certificate.p12

        # Create temporary keychain
        security create-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
        security default-keychain -s build.keychain
        security unlock-keychain -p "$KEYCHAIN_PASSWORD" build.keychain

        # Import certificate
        security import certificate.p12 \
            -k build.keychain \
            -P "$CERTIFICATE_PWD" \
            -T /usr/bin/codesign

        # Allow codesign to access keychain without prompt
        security set-key-partition-list \
            -S apple-tool:,apple:,codesign: \
            -s -k "$KEYCHAIN_PASSWORD" build.keychain

        # Clean up certificate file
        rm certificate.p12

    - name: Install Provisioning Profiles
      env:
        PROFILE_APP: ${{ secrets.PROVISION_PROFILE_APP }}
        PROFILE_EXT: ${{ secrets.PROVISION_PROFILE_EXTENSION }}
      run: |
        mkdir -p ~/Library/MobileDevice/Provisioning\ Profiles
        echo "$PROFILE_APP" | base64 --decode \
            > ~/Library/MobileDevice/Provisioning\ Profiles/AgentHarbor.provisionprofile
        echo "$PROFILE_EXT" | base64 --decode \
            > ~/Library/MobileDevice/Provisioning\ Profiles/AgentHarborFS.provisionprofile

    - name: Prepare Notarization Key
      env:
        API_KEY: ${{ secrets.NOTARY_API_KEY }}
      run: |
        mkdir -p ~/private_keys
        echo "$API_KEY" | base64 --decode > ~/private_keys/AuthKey.p8

    - name: Build AgentHarbor (Release)
      env:
        CODESIGN_IDENTITY: 'Developer ID Application: Blocksense Network (22N368X833)'
      run: just build-agent-harbor-release

    - name: Create DMG
      run: |
        APP="apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarbor.app"
        hdiutil create -volname "AgentHarbor" \
            -srcfolder "$APP" \
            -ov -format UDZO \
            "AgentHarbor.dmg"
        codesign --sign "Developer ID Application: Blocksense Network (22N368X833)" \
            --timestamp "AgentHarbor.dmg"

    - name: Notarize
      run: |
        xcrun notarytool submit "AgentHarbor.dmg" \
            --key ~/private_keys/AuthKey.p8 \
            --key-id "${{ secrets.NOTARY_API_KEY_ID }}" \
            --issuer "${{ secrets.NOTARY_API_ISSUER_ID }}" \
            --wait

    - name: Staple Notarization Ticket
      run: xcrun stapler staple "AgentHarbor.dmg"

    - name: Verify
      run: |
        xcrun stapler validate "AgentHarbor.dmg"
        spctl --assess --type open --context context:primary-signature \
            --verbose "AgentHarbor.dmg"

    - name: Upload Artifact
      uses: actions/upload-artifact@v4
      with:
        name: AgentHarbor.dmg
        path: AgentHarbor.dmg

    - name: Clean Up Keychain
      if: always()
      run: |
        security delete-keychain build.keychain || true
        rm -f ~/private_keys/AuthKey.p8
```

## Signing Order

macOS code signing must proceed **inside-out** per
[Apple TN2206](https://developer.apple.com/library/archive/technotes/tn2206/_index.html):

1. Sign `AgentFSKitExtension.appex` (FSKit extension, with FSKit entitlements)
2. Sign `AgentHarbor.app` (host app, with system-extension entitlements)
3. Create DMG, sign the DMG

> **Do not use `--deep`.** Always sign each component explicitly. The
> `build-agent-harbor-release` Justfile target already implements inside-out
> signing.

## Entitlements to Review Before Production

The extension entitlements file currently includes a **temporary sandbox
exception** for development:

```xml
<!-- Remove or restrict for production -->
<key>com.apple.security.temporary-exception.files.absolute-path.read-write</key>
<array>
    <string>/</string>
</array>
```

This must be **removed or narrowed** before production distribution. Apple's
notarization may flag overly broad sandbox exceptions.

See:
`adapters/macos/xcode/AgentFSKitExtension/AgentFSKitExtension/AgentFSKitExtension.entitlements`

## Troubleshooting

### Notarization Failures

| Issue                               | Fix                                            |
| ----------------------------------- | ---------------------------------------------- |
| Missing `--timestamp` in `codesign` | Re-sign with `--timestamp`                     |
| Missing `--options runtime`         | Re-sign with hardened runtime enabled          |
| Unsigned nested binary              | Sign all binaries inside the bundle explicitly |
| Overly broad entitlements           | Narrow sandbox exceptions                      |

Check the notarization log for details:

```bash
xcrun notarytool log <submission-id> \
    --key ~/private_keys/AuthKey.p8 \
    --key-id "KEY_ID" \
    --issuer "ISSUER_ID"
```

### "Profile doesn't match entitlements"

The provisioning profile does not include the required entitlements. Verify
that the Apple entitlement approval (Step 3) is complete and the profile was
regenerated afterward.

### "No provisioning profile embedded"

If the verification script warns about missing provisioning profiles:

1. **For development builds:** This is expected. Development builds with Apple
   Development certificates don't require provisioning profiles when SIP is
   disabled.

2. **For production builds:** Ensure the GitHub secrets are configured:
   - `PROVISION_PROFILE_APP` - Base64-encoded host app profile
   - `PROVISION_PROFILE_EXTENSION` - Base64-encoded extension profile

   Verify the profiles were created correctly in the Apple Developer Portal:

   ```bash
   # Decode and inspect a profile
   base64 -d <<< "$PROVISION_PROFILE_APP" > /tmp/profile.provisionprofile
   security cms -D -i /tmp/profile.provisionprofile | less
   ```

   Look for the `Entitlements` section to verify the required capabilities are
   included.

### Inspecting Provisioning Profiles

To inspect an embedded provisioning profile:

```bash
# Extract profile contents (requires the app bundle)
security cms -D -i AgentHarbor.app/Contents/embedded.provisionprofile

# For the extension profile
security cms -D -i AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex/Contents/embedded.provisionprofile
```

Key fields to check:

- `Name`: Profile name from the Developer Portal
- `TeamIdentifier`: Should match your Team ID (22N368X833)
- `Entitlements`: Must include all required entitlements
- `ExpirationDate`: Profiles expire after 1 year and must be renewed

### Gatekeeper Rejection

```bash
# Verify the app passes Gatekeeper assessment
spctl --assess --type execute --verbose "AgentHarbor.app"
# Expected: "accepted source=Notarized Developer ID"
```

If the assessment fails, check that:

- The app was notarized (`xcrun stapler validate`)
- The provisioning profile is embedded (`Contents/embedded.provisionprofile`)
- All nested binaries are signed with the same Developer ID identity

## Verifying a Production Build Locally

After downloading a release DMG, verify the signatures using our verification script:

```bash
# Verify a DMG (mounts automatically, checks all signatures)
just verify-macos-signing AgentHarbor.dmg

# Or verify an app bundle directly
just verify-macos-signing /Volumes/AgentHarbor/AgentHarbor.app

# For local/development builds (skip notarization checks)
just verify-macos-signing-local AgentHarbor.app
```

The verification script (`scripts/verify-macos-signing.sh`) checks:

- Code signature validity (`codesign --verify`)
- Notarization ticket stapling (`stapler validate`)
- Gatekeeper acceptance (`spctl --assess`)
- Correct entitlements for FSKit extension
- Hardened runtime enabled
- DMG signature (if applicable)
- **Embedded provisioning profiles** (warns if missing, doesn't fail)

### Manual Verification Commands

For detailed inspection, you can also run individual verification commands:

```bash
# Mount the DMG
hdiutil attach AgentHarbor.dmg

# Check app signature
codesign -dvvv /Volumes/AgentHarbor/AgentHarbor.app

# Check extension signature
codesign -dvvv /Volumes/AgentHarbor/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex

# Check entitlements
codesign -d --entitlements - /Volumes/AgentHarbor/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex

# Gatekeeper assessment
spctl --assess --type execute --verbose /Volumes/AgentHarbor/AgentHarbor.app

# Notarization staple check
xcrun stapler validate /Volumes/AgentHarbor/AgentHarbor.app
```

---

# Part 2 — Windows Code Signing (Authenticode)

## Overview

Windows uses **Microsoft Authenticode** to sign executables (.exe), DLLs,
and installers (.msi, NSIS .exe). Unsigned installers trigger **Windows
SmartScreen** warnings that most users will not bypass.

The Windows signing pipeline runs in GitHub Actions using **AzureSignTool**
with a certificate stored in **Azure Key Vault** (HSM-backed):

```
 GitHub Actions Windows runner
┌───────────────────────────────────────────────────────────────────────────┐
│ Build Rust CLI  →  Build Electron (NSIS+MSI)  →  Sign with AzureSignTool │
│                    electron-builder signs via      (Azure Key Vault HSM)  │
│                    customSign.js hook                                     │
└───────────────────────────────────────────────────────────────────────────┘
```

## Prerequisites

| Requirement                      | Notes                                                           |
| -------------------------------- | --------------------------------------------------------------- |
| Code signing certificate         | OV or EV Authenticode certificate from a trusted CA             |
| Azure Key Vault (Premium tier)   | HSM-backed key storage; ~$5/month                               |
| Azure AD service principal       | For authenticating AzureSignTool in CI                          |
| GitHub repository admin access   | For managing repository secrets                                 |

## Certificate Types: OV vs EV

| Property              | OV (Organization Validation)       | EV (Extended Validation)                        |
| --------------------- | ---------------------------------- | ----------------------------------------------- |
| Validation            | Organization identity              | Rigorous: legal, operational, physical, phone   |
| SmartScreen trust     | Must build through user downloads  | Builds reputation faster (no longer instant)    |
| Price (typical/year)  | $65–420                            | $250–620                                        |
| Recommended for       | Internal tools, low-profile apps   | Public-facing software distribution             |

> **Important (March 2024 change):** EV certificates no longer provide
> _instant_ SmartScreen bypass. Reputation still builds faster with EV than
> OV, but warnings may appear for the first few weeks of a new certificate.

## Certificate Providers

| Provider       | OV/year     | EV/year     | Cloud Signing Option                  |
| -------------- | ----------- | ----------- | ------------------------------------- |
| DigiCert       | ~$409–420   | ~$560–620   | KeyLocker (cloud HSM)                 |
| Sectigo        | ~$226–290   | ~$280–380   | —                                     |
| GlobalSign     | ~$329–449   | ~$459–709   | —                                     |
| SSL.com        | ~$65–250    | ~$250–380   | eSigner (bundled cloud signing)       |
| Certum         | ~$55–100    | ~$150–250   | SimplySign (cloud signing)            |

**Alternative — Azure Trusted Signing:** Microsoft's own signing service.
$9.99/month for 5,000 signatures. Provides native SmartScreen trust. Limited
to US/Canadian businesses with 3+ years of history.

## Step 1 — Hardware Key Storage Requirement

Since **June 1, 2023**, the CA/Browser Forum requires all code signing
certificates (OV and EV) to store private keys on hardware meeting at least
**FIPS 140-2 Level 2** or **Common Criteria EAL 4+**.

You can **no longer** receive a `.pfx` file by email and import it to your
machine's certificate store. The private key must reside on certified hardware.

### Option A: USB Hardware Tokens

CAs typically ship a **Thales SafeNet eToken 5110** or offer a YubiKey:

- Physical USB device; requires PIN entry for signing
- **Not usable in cloud CI** (no USB port on GitHub Actions runners)
- Suitable for local/manual signing only

### Option B: Azure Key Vault (Recommended for CI)

Azure Key Vault Premium tier provides HSM-backed key storage that is accessible
from CI runners:

1. Create a Key Vault (Premium tier for HSM):
   ```bash
   az keyvault create \
     --name "ah-signing-vault" \
     --resource-group "agent-harbor-rg" \
     --location "eastus" \
     --sku "premium"
   ```

2. Generate a certificate signing request (CSR) in Key Vault:
   - Azure Portal → Key Vault → Certificates → Generate/Import
   - Key type: RSA-HSM, key size: 4096, exportable: No

3. Submit the CSR to your CA (DigiCert, Sectigo, SSL.com, etc.).

4. After the CA issues the certificate, merge it back:
   ```bash
   az keyvault certificate pending merge \
     --vault-name "ah-signing-vault" \
     --name "agent-harbor-code-signing" \
     --file "signed-cert-from-ca.cer"
   ```

## Step 2 — Create an Azure AD Service Principal

The service principal authenticates AzureSignTool from CI:

```bash
# Create service principal
az ad sp create-for-rbac --name "github-ah-signing"
# Note the output: appId (client_id), password (client_secret), tenant

# Grant Key Vault permissions
az keyvault set-policy \
  -n "ah-signing-vault" \
  --spn "<client-id>" \
  --key-permissions sign \
  --certificate-permissions get
```

## Step 3 — Configure electron-builder for Custom Signing

Agent Harbor uses electron-builder's custom `sign` hook to call AzureSignTool
instead of the default signtool.

Create `electron-app/build-resources/customSign.js`:

```javascript
const { execSync } = require("child_process");

exports.default = async function (configuration) {
  if (!process.env.AZURE_KEY_VAULT_URI) {
    console.log(`Skipping signing (no AZURE_KEY_VAULT_URI): ${configuration.path}`);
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
```

Reference this in `electron-builder.yml` under the `win` section:

```yaml
win:
  signtoolOptions:
    sign: build-resources/customSign.js
    certificateSubjectName: "Schelling Point Labs Inc"
```

> **Note:** electron-builder calls the sign function multiple times (~8 calls)
> for the main `.exe`, uninstaller, updater, DLLs, etc. This is expected.
> The `customSign.js` script gracefully skips signing when `AZURE_KEY_VAULT_URI`
> is not set, allowing unsigned local development builds.

## Step 4 — Configure GitHub Secrets

Add these secrets to the GitHub repository (Settings → Secrets and variables →
Actions):

| Secret                 | Value                                                       |
| ---------------------- | ----------------------------------------------------------- |
| `AZURE_KEY_VAULT_URI`  | `https://ah-signing-vault.vault.azure.net`                  |
| `AZURE_CLIENT_ID`      | Application (client) ID of the service principal            |
| `AZURE_CLIENT_SECRET`  | Client secret from the service principal                    |
| `AZURE_TENANT_ID`      | Azure AD tenant ID                                          |
| `AZURE_CERT_NAME`      | Certificate name in Key Vault (e.g. `agent-harbor-code-signing`) |

## Step 5 — GitHub Actions Release Workflow

```yaml
# .github/workflows/release.yml (Windows job excerpt)
build-windows:
  runs-on: windows-latest
  steps:
    - uses: actions/checkout@v4

    - name: Bootstrap Windows DIY environment
      run: |
        & powershell -NoProfile -ExecutionPolicy Bypass `
          -File .\scripts\bootstrap-windows-diy.ps1

    - name: Install AzureSignTool
      run: dotnet tool install --global AzureSignTool

    - name: Install JS dependencies
      run: |
        & powershell -NoProfile -ExecutionPolicy Bypass `
          -File .\scripts\env.ps1 "yarn install --immutable"

    - name: Build Windows Electron installers (NSIS + MSI)
      env:
        AZURE_KEY_VAULT_URI: ${{ secrets.AZURE_KEY_VAULT_URI }}
        AZURE_CLIENT_ID: ${{ secrets.AZURE_CLIENT_ID }}
        AZURE_CLIENT_SECRET: ${{ secrets.AZURE_CLIENT_SECRET }}
        AZURE_TENANT_ID: ${{ secrets.AZURE_TENANT_ID }}
        AZURE_CERT_NAME: ${{ secrets.AZURE_CERT_NAME }}
      run: |
        & powershell -NoProfile -ExecutionPolicy Bypass `
          -File .\scripts\env.ps1 "just build-electron-windows-x64"

    - name: Verify signatures
      run: |
        $exe = Get-ChildItem -Path electron-app\release -Filter "*.exe" -Recurse |
          Where-Object { $_.Name -match "Setup" } | Select-Object -First 1
        if ($exe) {
          signtool.exe verify /pa /v $exe.FullName
        }

    - name: Upload Windows artifacts
      uses: actions/upload-artifact@v4
      with:
        name: electron-windows-x64
        path: |
          electron-app/release/**/*.exe
          electron-app/release/**/*.msi
        retention-days: 7
```

## Timestamping

**Always timestamp every signature.** Without a timestamp, the signature
becomes invalid when the certificate expires.

electron-builder defaults to `http://timestamp.digicert.com` (RFC 3161). This
is configured in the `customSign.js` script above via the `-tr` and `-td`
parameters.

| Provider   | RFC 3161 URL                                          |
| ---------- | ----------------------------------------------------- |
| DigiCert   | `http://timestamp.digicert.com`                       |
| Sectigo    | `http://timestamp.sectigo.com`                        |
| GlobalSign | `http://timestamp.globalsign.com/tsa/r6advanced1`     |
| SSL.com    | `http://ts.ssl.com`                                   |

## SmartScreen Reputation

SmartScreen reputation is tied to the **certificate thumbprint**, not the
organization name. When you get a new certificate (or renew with a new key
pair), reputation resets.

Tips to accelerate reputation:

1. **Do not change certificates unnecessarily** — reputation is per-thumbprint
2. **Timestamp all signatures** — reputation persists after certificate expiry
3. **Submit your signed app** to Microsoft via the
   [SmartScreen reporting page](https://www.microsoft.com/en-us/wdsi/filesubmission)
4. **Use EV** — builds reputation faster than OV in practice
5. **Distribute through known channels** — GitHub Releases, your verified
   website

## Verifying a Signed Windows Build

```powershell
# Verify Authenticode signature
signtool.exe verify /pa /v "Agent Harbor Setup 0.2.0.exe"

# Check signature details in PowerShell
Get-AuthenticodeSignature "Agent Harbor Setup 0.2.0.exe" | Format-List *
```

Expected output for a properly signed build:

- `Status: Valid`
- `SignerCertificate`: Shows the certificate subject and thumbprint
- `TimeStamperCertificate`: Shows the timestamp authority

## Troubleshooting

### "Windows protected your PC" (SmartScreen)

This is expected for new certificates. Options:

- Wait for reputation to build through user downloads
- Submit the file to Microsoft for analysis
- Consider Azure Trusted Signing for native SmartScreen trust

### AzureSignTool fails with "Access denied"

Verify the service principal has the correct Key Vault permissions:

```bash
az keyvault set-policy -n "ah-signing-vault" \
  --spn "<client-id>" \
  --key-permissions sign \
  --certificate-permissions get
```

### electron-builder signs some files but not others

electron-builder calls the sign function for each file individually. If some
files are skipped, check the `customSign.js` script for errors in the console
output. Common causes:

- AzureSignTool not found on PATH (`dotnet tool install --global AzureSignTool`)
- Network timeout reaching Key Vault or timestamp server

---

# References

## macOS

- [Apple — Signing Mac Software with Developer ID](https://developer.apple.com/developer-id/)
- [Apple — Notarizing macOS Software Before Distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)
- [Apple — TN2206: macOS Code Signing In Depth](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)
- [Apple — TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)
- [Apple — Supported capabilities (macOS)](https://developer.apple.com/help/account/reference/supported-capabilities-macos/)
- [Apple — System Extension Request Form](https://developer.apple.com/contact/request/system-extension/)
- [Apple — FSKit Documentation](https://developer.apple.com/documentation/fskit)
- [GitHub Docs — Installing Apple certificates on macOS runners](https://docs.github.com/en/actions/deployment/deploying-xcode-applications/installing-an-apple-certificate-on-macos-runners-for-xcode-development)
- [Automatic Code-Signing and Notarization with GitHub Actions](https://federicoterzi.com/blog/automatic-code-signing-and-notarization-for-macos-apps-using-github-actions/)
- [MSicc — Exporting Apple Distribution Certificates for CI/CD](https://msicc.net/exporting-apple-distribution-certificates-for-cicd-the-right-way/)

## Windows

- [Microsoft — Authenticode Code Signing](https://learn.microsoft.com/en-us/windows/win32/seccrypto/cryptography-tools)
- [Microsoft — signtool.exe Reference](https://learn.microsoft.com/en-us/dotnet/framework/tools/signtool-exe)
- [AzureSignTool — GitHub](https://github.com/vcsjones/AzureSignTool)
- [Azure Key Vault — Certificate Management](https://learn.microsoft.com/en-us/azure/key-vault/certificates/about-certificates)
- [Azure Trusted Signing](https://azure.microsoft.com/en-us/products/artifact-signing)
- [electron-builder — Windows Signing Configuration](https://www.electron.build/win.html)
- [electron-builder — WindowsSigntoolConfiguration](https://www.electron.build/app-builder-lib.interface.windowssigntoolconfiguration)
- [CA/B Forum — Code Signing Key Protection Requirements (June 2023)](https://cabforum.org/working-groups/code-signing/requirements/)
- [DigiCert — SmartScreen FAQ](https://www.digicert.com/blog/ms-smartscreen-application-reputation)
- [Melatonin Blog — EV Code Signing on GitHub Actions](https://melatonin.dev/blog/how-to-code-sign-windows-installers-with-an-ev-cert-on-github-actions/)
