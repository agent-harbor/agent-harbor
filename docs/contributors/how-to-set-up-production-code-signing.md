# How to Set Up Production Code Signing and Notarization

This guide covers the end-to-end process for signing and notarizing AgentHarbor
(including the AgentFSKitExtension) for distribution outside the Mac App Store.

Production signing uses a **Developer ID** certificate (as opposed to the
"Apple Development" certificate used during local development). From macOS
10.15 onward, all software distributed with Developer ID must also be
**notarized** — uploaded to Apple's automated malware scan — before Gatekeeper
will allow users to open it.

## Overview of the Production Signing Pipeline

```
 Build          Sign           Notarize        Staple          Distribute
┌──────────┐  ┌───────────┐  ┌────────────┐  ┌───────────┐  ┌───────────┐
│ cargo +  │→ │ codesign  │→ │ notarytool │→ │ stapler   │→ │ .dmg or   │
│ swift    │  │ (Dev ID)  │  │ submit     │  │ staple    │  │ .pkg      │
│ build    │  │           │  │            │  │           │  │           │
└──────────┘  └───────────┘  └────────────┘  └───────────┘  └───────────┘
```

## Prerequisites

| Requirement                                                | Notes                                                                                            |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| **Apple Developer Program**                                | Paid membership ($99/year) — the Account Holder or Admin role is needed for certificate creation |
| **Developer ID Application** certificate                   | For signing the `.app` bundle                                                                    |
| **Developer ID Installer** certificate (optional)          | For signing `.pkg` installers                                                                    |
| **Xcode 14+**                                              | For `notarytool` (replaces deprecated `altool`)                                                  |
| **App Store Connect API key** or **app-specific password** | For authenticating `notarytool`                                                                  |

## Step 1 — Obtain a Developer ID Certificate

### Via Xcode (recommended)

1. Open **Xcode > Settings > Accounts**.
2. Select the team account (`22N368X833`).
3. Click **Manage Certificates...**.
4. Click **+** and choose **Developer ID Application**.
5. Xcode creates and installs the certificate and private key in your login
   keychain.

### Via the Apple Developer Portal

1. Go to [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list).
2. Click **+** to create a new certificate.
3. Select **Developer ID Application** (under "Software").
4. Upload a Certificate Signing Request (CSR) generated from Keychain Access:
   - Open **Keychain Access > Certificate Assistant > Request a Certificate From
     a Certificate Authority...**
   - Enter your email, select "Saved to disk", and generate the CSR.
5. Download and double-click the `.cer` file to install it.

> **Security:** The private key associated with this certificate is extremely
> sensitive. It should be stored only in the login keychain of authorized
> build machines. Never share the private key via email, Slack, or
> unencrypted storage.

Reference: [Apple — Signing Mac Software with Developer ID](https://developer.apple.com/developer-id/)

## Step 2 — Sign the Application

### Signing Order

macOS code signing must proceed **inside-out** — sign nested bundles before
their parent:

1. Sign the FSKit extension (`.appex`)
2. Sign the host application (`.app`)

> **Do not use `--deep`.** While the project currently uses `--deep` in some
> build targets, Apple recommends against it for production builds because it
> can mask signing errors in nested bundles. Sign each component explicitly
> instead.
>
> Reference: [Apple — Signing a Mac Product for Distribution](https://developer.apple.com/forums/thread/128166)

### Signing Commands

```bash
DEVELOPER_ID="Developer ID Application: Your Company Name (TEAM_ID)"

# 1. Sign the FSKit extension
codesign --force \
    --sign "$DEVELOPER_ID" \
    --entitlements "adapters/macos/xcode/AgentFSKitExtension/AgentFSKitExtension/AgentFSKitExtension.entitlements" \
    --timestamp \
    --options runtime \
    "path/to/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex"

# 2. Sign the host application
codesign --force \
    --sign "$DEVELOPER_ID" \
    --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
    --timestamp \
    --options runtime \
    "path/to/AgentHarbor.app"
```

Key flags explained:

| Flag                | Purpose                                                                            |
| ------------------- | ---------------------------------------------------------------------------------- |
| `--sign`            | Specifies the signing identity (Developer ID certificate)                          |
| `--entitlements`    | Embeds the entitlements plist into the signature                                   |
| `--timestamp`       | Includes a secure timestamp from Apple's TSA server; **required for notarization** |
| `--options runtime` | Enables the Hardened Runtime; **required for notarization**                        |

### Verify the Signature

```bash
# Detailed signature info
codesign -dvvv "path/to/AgentHarbor.app"

# Verify signature validity
codesign --verify --strict "path/to/AgentHarbor.app"

# Check that entitlements are correct
codesign -d --entitlements - "path/to/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex"
```

### Entitlements to Review Before Production

The extension entitlements file currently includes a **temporary sandbox
exception** granting read-write access to the entire filesystem:

```xml
<!-- Remove or restrict for production -->
<key>com.apple.security.temporary-exception.files.absolute-path.read-write</key>
<array>
    <string>/</string>
</array>
```

This exception is appropriate for development but should be **removed or
narrowed** before production distribution. Apple's notarization may also flag
overly broad sandbox exceptions.

See: `adapters/macos/xcode/AgentFSKitExtension/AgentFSKitExtension/AgentFSKitExtension.entitlements`

## Step 3 — Package for Distribution

Notarization requires the binary to be wrapped in a `.dmg`, `.pkg`, or `.zip`.

### Option A: Create a DMG

```bash
# Create a DMG containing the signed app
hdiutil create -volname "AgentHarbor" \
    -srcfolder "path/to/AgentHarbor.app" \
    -ov -format UDZO \
    "AgentHarbor.dmg"

# Sign the DMG itself
codesign --sign "$DEVELOPER_ID" --timestamp "AgentHarbor.dmg"
```

### Option B: Create a PKG Installer

The existing `adapters/macos/xcode/package.sh` script provides a starting point
for creating installer packages:

```bash
# Create component package
pkgbuild --component "path/to/AgentHarbor.app" \
    --install-location /Applications \
    --sign "Developer ID Installer: Your Company Name (TEAM_ID)" \
    "AgentHarbor-component.pkg"

# Create distribution package (if Distribution.xml exists)
productbuild --distribution "adapters/macos/xcode/Distribution.xml" \
    --package-path "." \
    --sign "Developer ID Installer: Your Company Name (TEAM_ID)" \
    "AgentHarbor.pkg"
```

> The "Developer ID Installer" certificate is a **separate** certificate from
> "Developer ID Application". You need both if distributing via `.pkg`.

## Step 4 — Notarize

### Set Up Authentication

Apple's `notarytool` supports three authentication methods. **Keychain
profile** is recommended for interactive use; **API key** is recommended for
CI/CD.

#### Method 1: Keychain Profile (interactive)

```bash
# Store credentials in keychain (one-time setup)
xcrun notarytool store-credentials "AC_PASSWORD" \
    --apple-id "your@email.com" \
    --team-id "22N368X833" \
    --password "your-app-specific-password"
```

Generate an app-specific password at
[appleid.apple.com](https://appleid.apple.com/) under **Sign-In and Security >
App-Specific Passwords**.

#### Method 2: App Store Connect API Key (CI/CD)

1. Go to [App Store Connect > Users and Access > Integrations > Team Keys](https://appstoreconnect.apple.com/access/integrations/api).
2. Click **+** to generate a new API key with "Developer" access.
3. Download the `.p8` key file (can only be downloaded **once**).
4. Note the **Key ID** and **Issuer ID**.

```bash
xcrun notarytool store-credentials "AC_API_KEY" \
    --key "path/to/AuthKey_XXXXXXXX.p8" \
    --key-id "XXXXXXXX" \
    --issuer "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
```

### Submit for Notarization

```bash
# Submit and wait for result
xcrun notarytool submit "AgentHarbor.dmg" \
    --keychain-profile "AC_PASSWORD" \
    --wait

# Check the log if notarization fails
xcrun notarytool log <submission-id> \
    --keychain-profile "AC_PASSWORD"
```

Notarization typically completes within a few minutes. If it fails, the log
will contain details about what Apple's automated scan flagged.

### Common Notarization Failures

| Issue                               | Fix                                            |
| ----------------------------------- | ---------------------------------------------- |
| Missing `--timestamp` in `codesign` | Re-sign with `--timestamp`                     |
| Missing `--options runtime`         | Re-sign with hardened runtime enabled          |
| Unsigned nested binary              | Sign all binaries inside the bundle explicitly |
| Overly broad entitlements           | Narrow sandbox exceptions                      |
| Embedded dynamic library not signed | Sign all `.dylib` and `.framework` files       |

Reference: [Apple — Notarizing macOS Software Before Distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)

## Step 5 — Staple the Notarization Ticket

Stapling attaches the notarization ticket to the binary so Gatekeeper can
verify it even offline:

```bash
xcrun stapler staple "AgentHarbor.dmg"
# or
xcrun stapler staple "AgentHarbor.pkg"
```

> You can also staple the `.app` directly (before creating the DMG), but
> stapling the distribution archive is more common.

## Step 6 — Verify the Final Package

```bash
# Verify notarization status
spctl --assess --type execute --verbose "path/to/AgentHarbor.app"

# Verify stapling
xcrun stapler validate "AgentHarbor.dmg"

# Verify Gatekeeper assessment of the DMG
spctl --assess --type open --context context:primary-signature --verbose "AgentHarbor.dmg"
```

The output should say "accepted" with `source=Notarized Developer ID`.

## CI/CD Integration with GitHub Actions

For automated builds and releases, certificates and provisioning profiles need
to be available in the CI environment without being committed to the repository.

### Exporting Certificates for CI

1. In **Keychain Access**, select both the Developer ID certificate and its
   private key.
2. Right-click > **Export 2 Items...** > save as `.p12` with a strong password.
3. **Re-package with modern encryption** (the macOS default uses deprecated
   RC2 encryption that modern OpenSSL rejects):
   ```bash
   # Extract and re-encrypt with AES-256
   openssl pkcs12 -in original.p12 -out temp.pem -nodes -legacy
   openssl pkcs12 -in temp.pem -export -out modern.p12 -aes256
   rm temp.pem
   ```
4. Base64-encode the `.p12`:
   ```bash
   base64 -i modern.p12 | pbcopy
   ```
5. Add these GitHub repository secrets:
   - `PROD_MACOS_CERTIFICATE`: the base64-encoded `.p12`
   - `PROD_MACOS_CERTIFICATE_PWD`: the `.p12` export password
   - `APPLE_TEAM_ID`: `22N368X833`
   - `NOTARIZE_KEYCHAIN_PROFILE` or the API key credentials

### GitHub Actions Workflow Snippet

```yaml
- name: Import Code Signing Certificate
  env:
    MACOS_CERTIFICATE: ${{ secrets.PROD_MACOS_CERTIFICATE }}
    MACOS_CERTIFICATE_PWD: ${{ secrets.PROD_MACOS_CERTIFICATE_PWD }}
    KEYCHAIN_PASSWORD: ${{ github.run_id }}
  run: |
    # Decode certificate
    echo "$MACOS_CERTIFICATE" | base64 --decode > certificate.p12

    # Create temporary keychain
    security create-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
    security default-keychain -s build.keychain
    security unlock-keychain -p "$KEYCHAIN_PASSWORD" build.keychain

    # Import certificate
    security import certificate.p12 \
        -k build.keychain \
        -P "$MACOS_CERTIFICATE_PWD" \
        -T /usr/bin/codesign

    # Allow codesign to access keychain without prompt
    security set-key-partition-list \
        -S apple-tool:,apple:,codesign: \
        -s -k "$KEYCHAIN_PASSWORD" build.keychain

    # Clean up certificate file
    rm certificate.p12

- name: Clean Up Keychain
  if: ${{ always() }}
  run: security delete-keychain build.keychain
```

> **Security best practices:**
>
> - Never commit `.p12` files, `.p8` API keys, or passwords to the repository.
> - Add `*.p12`, `*.p8`, and `*.provisionprofile` to `.gitignore`.
> - Use short-lived CI keychains and delete them after the build.
> - Rotate the Developer ID certificate if you suspect compromise.
>
> Reference: [GitHub Docs — Installing Apple certificates on macOS runners](https://docs.github.com/en/actions/deployment/deploying-xcode-applications/installing-an-apple-certificate-on-macos-runners-for-xcode-development)

## FSKit-Specific Considerations

### Required Entitlements

The FSKit extension **must** have these entitlements for production:

```xml
<!-- App Sandbox (REQUIRED for FSKit modules) -->
<key>com.apple.security.app-sandbox</key>
<true/>

<!-- FSKit filesystem module entitlement (REQUIRED) -->
<key>com.apple.developer.fskit.fsmodule</key>
<true/>
```

The host app additionally needs:

```xml
<!-- System Extension installation permission -->
<key>com.apple.developer.system-extension.install</key>
<true/>
```

### Provisioning Profiles for Production

For Developer ID distribution with restricted entitlements (like
`com.apple.developer.fskit.fsmodule` and
`com.apple.developer.system-extension.install`), you may need a **Developer ID
provisioning profile** that authorizes these entitlements.

1. In [Certificates, Identifiers & Profiles > Profiles](https://developer.apple.com/account/resources/profiles/list),
   create a new **Developer ID** profile.
2. Select the App ID (`com.agentharbor.AgentHarbor` or
   `com.agentharbor.AgentHarbor.AgentHarborFS`).
3. Select your Developer ID Application certificate.
4. If prompted for entitlements, select the FSKit and System Extension
   entitlements.
5. Download the `.provisionprofile` and embed it in the bundle at
   `Contents/embedded.provisionprofile` **before** signing.

> **Note:** As of macOS 15.4, the FSKit Module capability is listed as a
> standard (non-managed) capability in Apple's developer portal. However, Apple
> may change this classification. If you cannot create a profile with the FSKit
> entitlement, check the [Capability Requests tab](https://developer.apple.com/help/account/capabilities/capability-requests/)
> in the developer portal or contact Apple Developer Support.

### Extension Bundle Placement

For production, the extension must be in `Contents/Extensions/` (not
`Contents/PlugIns/`). The current build system already handles this correctly
in the `build-agent-harbor` and `build-agent-harbor-release` Justfile targets.

## Quick Reference: Complete Production Build

```bash
# 1. Build everything in release mode
just build-agent-harbor-release

# 2. (Optional) Re-sign with Developer ID if the Justfile uses Apple Development
APP="apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarbor.app"
DEVELOPER_ID="Developer ID Application: Your Company Name (22N368X833)"

codesign --force --sign "$DEVELOPER_ID" \
    --entitlements "adapters/macos/xcode/AgentFSKitExtension/AgentFSKitExtension/AgentFSKitExtension.entitlements" \
    --timestamp --options runtime \
    "$APP/Contents/Extensions/AgentFSKitExtension.appex"

codesign --force --sign "$DEVELOPER_ID" \
    --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
    --timestamp --options runtime \
    "$APP"

# 3. Create DMG
hdiutil create -volname "AgentHarbor" -srcfolder "$APP" -ov -format UDZO "AgentHarbor.dmg"
codesign --sign "$DEVELOPER_ID" --timestamp "AgentHarbor.dmg"

# 4. Notarize
xcrun notarytool submit "AgentHarbor.dmg" --keychain-profile "AC_PASSWORD" --wait

# 5. Staple
xcrun stapler staple "AgentHarbor.dmg"
```

## References

- [Apple — Signing Mac Software with Developer ID](https://developer.apple.com/developer-id/)
- [Apple — Notarizing macOS Software Before Distribution](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)
- [Apple — TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)
- [Apple — TN3127: Inside Code Signing: Requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements)
- [Apple — Supported capabilities (macOS)](https://developer.apple.com/help/account/reference/supported-capabilities-macos/)
- [GitHub Docs — Installing Apple certificates on macOS runners](https://docs.github.com/en/actions/deployment/deploying-xcode-applications/installing-an-apple-certificate-on-macos-runners-for-xcode-development)
- [macOS distribution — code signing, notarization, quarantine](https://gist.github.com/rsms/929c9c2fec231f0cf843a1a746a416f5)
- [Automatic Code-Signing and Notarization with GitHub Actions](https://federicoterzi.com/blog/automatic-code-signing-and-notarization-for-macos-apps-using-github-actions/)
- [MSicc — Exporting Apple Distribution Certificates for CI/CD](https://msicc.net/exporting-apple-distribution-certificates-for-cicd-the-right-way/)
