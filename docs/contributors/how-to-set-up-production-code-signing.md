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
> email, Slack, or unencrypted storage. Store it only as an age file in the
> infra repository, from which Terraform renders the GitHub secret
> ([How to Add the macOS Signing Secrets](how-to-add-macos-signing-secrets.md)).
> Once the age file exists, remove it from the Keychain where it was created.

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
     (AgentHarborFSKitExtension) that provides copy-on-write filesystem snapshots for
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
- **FSKit extension:** `AgentHarbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile`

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

Do not type these values into GitHub's web form. They are written as
age-encrypted files in the infra repository, and Terraform renders them into
the repository's Actions secrets. Follow
[How to Add the macOS Signing Secrets](how-to-add-macos-signing-secrets.md),
which also covers the Apple Development profiles of the emergency lane. The
secrets that the release workflow reads are:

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

1. Sign `AgentHarborFSKitExtension.appex` (FSKit extension, with FSKit entitlements)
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
`adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements`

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
security cms -D -i AgentHarbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile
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
codesign -dvvv /Volumes/AgentHarbor/AgentHarbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex

# Check entitlements
codesign -d --entitlements - /Volumes/AgentHarbor/AgentHarbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex

# Gatekeeper assessment
spctl --assess --type execute --verbose /Volumes/AgentHarbor/AgentHarbor.app

# Notarization staple check
xcrun stapler validate /Volumes/AgentHarbor/AgentHarbor.app
```

---

# Part 2 — Windows Code Signing (Authenticode via Azure Artifact Signing)

## Overview

Windows uses **Microsoft Authenticode** to sign executables (.exe), DLLs,
and installers (.msi, NSIS .exe). Unsigned installers trigger **Windows
SmartScreen** warnings that most users will not bypass.

We use **Azure Artifact Signing** (formerly Azure Trusted Signing) —
Microsoft's managed code signing service. It provides FIPS 140-2 Level 3
HSM-backed signing at $9.99/month (Basic tier, 5,000 signatures) with
**immediate SmartScreen base reputation** — no waiting period for new
certificates to be trusted.

```
 GitHub Actions Windows runner
┌───────────────────────────────────────────────────────────────────────────┐
│ Build Rust CLI  →  Build Electron  →  Sign with azure/artifact-signing   │
│                    (NSIS + MSI)       -action (Azure Artifact Signing)    │
└───────────────────────────────────────────────────────────────────────────┘
```

For **local development** signing, developers use `just user-setup` to
generate a self-signed Authenticode certificate. See
[getting-started-on-windows.md](getting-started-on-windows.md).

## Prerequisites

| Requirement                    | Notes                                                 |
| ------------------------------ | ----------------------------------------------------- |
| Azure subscription (paid)      | Free/Trial subscriptions cannot register the provider |
| Microsoft Entra tenant         | For identity and app registrations                    |
| GitHub repository admin access | For managing repository secrets                       |
| Verifiable business (3+ years) | Required for Public Trust certificates (US/CA/EU/UK)  |

## Pricing

| Tier        | Monthly Cost | Signatures/month | Overage     |
| ----------- | ------------ | ---------------- | ----------- |
| **Basic**   | $9.99        | 5,000            | $0.005/each |
| **Premium** | $99.99       | 100,000          | $0.005/each |

## Step 1 — Register the Resource Provider

```bash
az provider register --namespace "Microsoft.CodeSigning"
az provider show --namespace "Microsoft.CodeSigning" --query "registrationState"
```

Wait until `registrationState` shows `"Registered"`.

## Step 2 — Create an Artifact Signing Account

**Azure Portal:**

1. Search for **Artifact Signing Accounts** in the portal
2. Select **Create**
3. Choose subscription, resource group, region, and pricing tier (Basic)
4. Enter a unique account name (3–24 alphanumeric chars)
5. **Review + Create**

**Azure CLI:**

```bash
az extension add --name artifact-signing

az group create --name agent-harbor-rg --location eastus

az artifact-signing create \
  -n ah-code-signing \
  -l eastus \
  -g agent-harbor-rg \
  --sku Basic
```

Note the **region** — it determines the signing endpoint. For East US:
`https://eus.codesigning.azure.net`

## Step 3 — Assign Required Roles

On the Artifact Signing Account, go to **Access Control (IAM)** and assign:

1. **Artifact Signing Identity Verifier** — to the person who will create
   identity validations (Step 4)
2. **Artifact Signing Certificate Profile Signer** — to the app registration
   that will sign in CI (Step 5)

> Without the Identity Verifier role, the "New identity" button will be
> grayed out. This is the most common setup mistake.

## Step 4 — Create an Identity Validation

1. In the Artifact Signing Account, go to **Identity validations**
2. Select **New identity** → **Public** (for publicly distributed software)
3. Fill in the required fields:
   - **Organization Name**: Legal business entity name (will appear in
     certificate CN/O)
   - **Website URL**: Business entity's website
   - **Primary Email**: Individual's email (receives verification link,
     expires in 7 days)
   - **Secondary Email**: Must be a different email, domain must match
     primary for organizations
   - **Business Identifier**: Tax ID (EIN) or DUNS number
   - **Address**: Legal business address
   - **Name**: First/last name of the representative (must match
     government ID exactly)
4. Submit and wait for verification — typically **1–7 business days**

The status transitions: In Progress → Action Required → Completed.

## Step 5 — Create a Certificate Profile

1. Go to **Certificate profiles** → **Create**
2. Select **Public Trust** (for production releases)
3. Enter a profile name (e.g., `agent-harbor-release`)
4. Link the completed identity validation from Step 4
5. Optionally include street address and/or postal code

> CN and O values are set automatically from the validated identity and
> cannot be customized (CA/Browser Forum requirement).

## Step 6 — Create an App Registration (for CI)

1. In **Microsoft Entra ID** → **App registrations** → **New registration**
2. Record the **Client ID** (Application ID) and **Tenant ID**
3. Under **Certificates & secrets**, create a **Client Secret** and record
   the **secret value**
4. Go back to the Artifact Signing Account's **Access Control (IAM)** and
   assign **Artifact Signing Certificate Profile Signer** to this app
   registration

For OpenID Connect (OIDC) authentication from GitHub Actions (recommended):

1. In the app registration, go to **Certificates & secrets** →
   **Federated credentials** → **Add credential**
2. Select **GitHub Actions deploying Azure resources**
3. Set the organization, repository, and entity type (branch or tag)

## Step 7 — Configure GitHub Secrets

Add these secrets to the GitHub repository (Settings → Secrets and variables →
Actions):

| Secret                        | Value                                                   |
| ----------------------------- | ------------------------------------------------------- |
| `AZURE_TENANT_ID`             | Microsoft Entra tenant ID                               |
| `AZURE_CLIENT_ID`             | App registration client ID                              |
| `AZURE_CLIENT_SECRET`         | App registration client secret                          |
| `AZURE_SUBSCRIPTION_ID`       | Azure subscription ID (needed for OIDC login)           |
| `AZURE_CODE_SIGNING_ENDPOINT` | `https://eus.codesigning.azure.net` (match your region) |
| `AZURE_CODE_SIGNING_NAME`     | Artifact Signing Account name (e.g. `ah-code-signing`)  |
| `AZURE_CERT_PROFILE_NAME`     | Certificate Profile name (e.g. `agent-harbor-release`)  |

## Step 8 — GitHub Actions Release Workflow

```yaml
# .github/workflows/release.yml (Windows job excerpt)
build-windows:
  runs-on: windows-latest
  permissions:
    id-token: write # Required for OIDC
    contents: read
  steps:
    - uses: actions/checkout@v4

    - name: Bootstrap Windows DIY environment
      shell: pwsh
      run: |
        & powershell -NoProfile -ExecutionPolicy Bypass `
          uses: metacraft-labs/metacraft-github-actions/setup-dev-env@dev

    - name: Install JS dependencies
      shell: pwsh
      run: |
        dev-exec bash -euo pipefail -c 'yarn install --immutable'

    - name: Build Rust CLI binaries
      shell: pwsh
      run: |
        dev-exec bash -euo pipefail -c 'just build-cli-windows-x64'

    - name: Sign Rust CLI binaries
      uses: azure/artifact-signing-action@v1
      with:
        azure-tenant-id: ${{ secrets.AZURE_TENANT_ID }}
        azure-client-id: ${{ secrets.AZURE_CLIENT_ID }}
        azure-client-secret: ${{ secrets.AZURE_CLIENT_SECRET }}
        endpoint: ${{ secrets.AZURE_CODE_SIGNING_ENDPOINT }}
        signing-account-name: ${{ secrets.AZURE_CODE_SIGNING_NAME }}
        certificate-profile-name: ${{ secrets.AZURE_CERT_PROFILE_NAME }}
        files-folder: target\x86_64-pc-windows-msvc\release
        files-folder-filter: exe
        file-digest: SHA256
        timestamp-rfc3161: http://timestamp.acs.microsoft.com
        timestamp-digest: SHA256

    - name: Build Electron app (NSIS + MSI)
      shell: pwsh
      run: |
        dev-exec bash -euo pipefail -c 'just electron-build-webui'
        dev-exec bash -euo pipefail -c 'cd electron-app && yarn build:dev'
        dev-exec bash -euo pipefail -c 'cd electron-app && yarn electron-builder --win --x64'

    - name: Sign Electron installers
      uses: azure/artifact-signing-action@v1
      with:
        azure-tenant-id: ${{ secrets.AZURE_TENANT_ID }}
        azure-client-id: ${{ secrets.AZURE_CLIENT_ID }}
        azure-client-secret: ${{ secrets.AZURE_CLIENT_SECRET }}
        endpoint: ${{ secrets.AZURE_CODE_SIGNING_ENDPOINT }}
        signing-account-name: ${{ secrets.AZURE_CODE_SIGNING_NAME }}
        certificate-profile-name: ${{ secrets.AZURE_CERT_PROFILE_NAME }}
        files-folder: electron-app\release
        files-folder-filter: exe,msi
        files-folder-recurse: true
        file-digest: SHA256
        timestamp-rfc3161: http://timestamp.acs.microsoft.com
        timestamp-digest: SHA256

    - name: Verify signatures
      shell: pwsh
      run: |
        Get-ChildItem -Path electron-app\release -Recurse -Include *.exe,*.msi |
          ForEach-Object {
            $sig = Get-AuthenticodeSignature $_.FullName
            Write-Host "$($sig.Status): $($_.Name)"
            if ($sig.Status -ne 'Valid') { exit 1 }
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

> **Note:** We sign CLI binaries _before_ the electron-builder step so they
> are already signed when bundled as extra resources. The second signing step
> covers the Electron-generated installers and executables.

## Step 9 — Local Production Signing (Optional)

To test the production signing pipeline locally (without self-signed certs),
set these environment variables in `~/.config/agent-harbor-dev/env` or `.env`:

```bash
AZURE_TENANT_ID='<your-tenant-id>'
AZURE_CLIENT_ID='<your-client-id>'
AZURE_CLIENT_SECRET='<your-client-secret>'
AZURE_CODE_SIGNING_ENDPOINT='https://eus.codesigning.azure.net'
AZURE_CODE_SIGNING_NAME='ah-code-signing'
AZURE_CERT_PROFILE_NAME='agent-harbor-release'
```

Then run:

```bash
just sign-windows-local --nsis-only
```

The signing script detects `AZURE_CODE_SIGNING_ENDPOINT` and uses
`signtool.exe` with the Azure.CodeSigning.Dlib to sign artifacts via the
Artifact Signing service.

## Timestamping

**Always timestamp every signature.** Artifact Signing certificates rotate
daily (3-day validity). Without a timestamp, the signature becomes invalid
when the certificate expires.

The `azure/artifact-signing-action` timestamps by default. For manual
signing, use Microsoft's timestamp server:

```
http://timestamp.acs.microsoft.com
```

## SmartScreen Reputation

Azure Artifact Signing provides **immediate base reputation** on Windows
SmartScreen. Unlike traditional OV/EV certificates that require weeks of
download history to build trust:

- Signed binaries are trusted immediately (no SmartScreen warning)
- Reputation is tied to publisher identity, not certificate thumbprint
- Daily certificate rotation does not reset reputation
- All signatures chain to the **Microsoft Identity Verification Root
  Certificate Authority 2020**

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

### "New identity" button is grayed out

The user needs the **Artifact Signing Identity Verifier** role on the
Artifact Signing Account. Assign it via Access Control (IAM).

### Signing fails with 403 Forbidden

The signing endpoint in your metadata/config must match the region of
your Artifact Signing Account. East US = `eus.codesigning.azure.net`.

### "No certificates found" with signtool

Make sure the architecture of signtool.exe and Azure.CodeSigning.Dlib.dll
match (both x64 or both x86). This is the most common signtool integration
issue.

### electron-builder signs some files but not others

electron-builder calls the sign function for each file individually. If
some files are skipped, check the console output for errors. Common causes:

- Missing dlib or metadata.json
- Network timeout reaching the signing endpoint or timestamp server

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

- [Azure Artifact Signing — Product Page](https://azure.microsoft.com/en-us/products/artifact-signing)
- [Azure Artifact Signing — Documentation](https://learn.microsoft.com/en-us/azure/artifact-signing/)
- [Azure Artifact Signing — Quickstart](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart)
- [Azure Artifact Signing — Pricing](https://azure.microsoft.com/en-us/pricing/details/artifact-signing/)
- [Azure Artifact Signing — FAQ](https://learn.microsoft.com/en-us/azure/artifact-signing/faq)
- [azure/artifact-signing-action — GitHub Action](https://github.com/Azure/artifact-signing-action)
- [Microsoft — Authenticode Code Signing](https://learn.microsoft.com/en-us/windows/win32/seccrypto/cryptography-tools)
- [Microsoft — signtool.exe Reference](https://learn.microsoft.com/en-us/dotnet/framework/tools/signtool-exe)
- [electron-builder — Windows Signing Configuration](https://www.electron.build/win.html)
- [electron-builder — Code Signing Windows](https://www.electron.build/code-signing-win.html)
- [Melatonin Blog — Azure Trusted Signing](https://melatonin.dev/blog/code-signing-on-windows-with-azure-trusted-signing/)
