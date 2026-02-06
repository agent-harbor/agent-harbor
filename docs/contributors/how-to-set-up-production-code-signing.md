# How to Set Up Production Code Signing for GitHub CI

This guide explains how to configure macOS production code signing and
notarization in GitHub Actions so that release builds of AgentHarbor (including
the AgentFSKitExtension) are properly signed and pass Gatekeeper on end-user
machines.

**Audience:** Team admins and release engineers setting up the CI/CD pipeline.
Developers doing local development should see
[how-to-set-up-code-signing-for-fskit-development.md](how-to-set-up-code-signing-for-fskit-development.md)
instead.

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

## References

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
