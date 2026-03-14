# How to Set Up Code Signing for FSKit Development

This guide explains how to configure macOS code signing on your machine so you
can build, sign, and test the AgentFSKitExtension locally.

## Background

FSKit extensions are system extensions that macOS treats as privileged code.
They **must** be code-signed with a valid Apple Development certificate, and the
signature must carry the correct entitlements (most importantly
`com.apple.developer.fskit.fsmodule`). Without proper signing the extension will
not load, and `mount -F` will fail with "Operation not permitted".

The project currently hardcodes a specific certificate SHA-1 hash and
provisioning profile name in the `Justfile` build targets. This works for the
original developer but will fail for anyone else because:

1. Every developer has a **unique** Apple Development certificate with a
   different SHA-1 fingerprint.
2. Provisioning profiles are bound to the certificates they include.

The sections below walk you through creating your own signing identity and
making the build system use it.

## Prerequisites

| Requirement                        | Notes                                                             |
| ---------------------------------- | ----------------------------------------------------------------- |
| macOS 15.4+                        | FSKit framework is only available from this version onward        |
| Xcode 16+                          | Required for FSKit SDK headers and `codesign` tooling             |
| Apple Developer Program membership | Paid membership ($99/year) in the **same team** (ID `22N368X833`) |
| Rust toolchain                     | Installed via `rustup`; managed by the Nix flake                  |
| Nix + direnv                       | The project dev shell is managed through `flake.nix`              |

## Step 1 — Join the Apple Developer Team

1. Create an [Apple ID](https://appleid.apple.com/) if you don't have one.
2. Ask a team **Account Holder** or **Admin** to invite your Apple ID to the
   organization's Apple Developer team (ID `22N368X833`) at
   <https://developer.apple.com/account>.
3. Accept the invitation from the email Apple sends you.

> **Why the same team?** The provisioning profiles and App IDs
> (`com.agentharbor.AgentHarbor`, `com.agentharbor.AgentHarbor.AgentHarborFS`)
> belong to team `22N368X833`. Your certificate must be issued under this team
> for the profiles to include it.

Reference: [Apple — Invite team members](https://developer.apple.com/help/account/manage-your-team/invite-team-members)

## Step 2 — Add Your Apple Account to Xcode

1. Open **Xcode > Settings > Accounts** (⌘,).
2. Click the **+** button in the bottom-left corner.
3. Choose **Apple ID** from the account type list.
4. Sign in with the Apple ID you added to the team in Step 1.
5. After signing in, your account appears in the sidebar. Select it and verify
   that team `22N368X833` is listed under "Team".

## Step 3 — Create Your Apple Development Certificate

With your account added, let Xcode create the certificate automatically:

1. In **Xcode > Settings > Accounts**, select your account.
2. Select the team (`22N368X833`) in the team list.
3. Click **Manage Certificates...**.
4. Click **+** in the bottom-left and choose **Apple Development**.
5. Xcode creates a certificate signing request, sends it to Apple, downloads
   the signed certificate, and installs both the certificate and its private key
   in your login keychain.

After this step you should see an "Apple Development: Your Name (XXXXXXXXXX)"
certificate in **Keychain Access > login > My Certificates**.

> **Important:** Apple strongly recommends using a proper development
> certificate rather than ad-hoc "Sign to Run Locally" signing. Ad-hoc
> signatures lack a stable identity, which causes keychain authorization
> dialogs, extension activation failures, and other problems between builds.
>
> Reference: [TN3125 — Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)

## Step 4 — Configure Your Signing Identity

The simplest approach is to run the automated setup:

```bash
just user-setup
```

This will:

- Install the Apple WWDR G3 intermediate certificate if your certificate
  appears invalid (common on fresh machines)
- Detect your Apple Development certificate and write the SHA-1 fingerprint
  to `~/.config/agent-harbor-dev/env`
- Verify that provisioning profiles are installed

After running it, reload direnv:

```bash
direnv reload
```

### Manual Alternative

If you prefer manual setup, find your certificate's SHA-1 fingerprint:

```bash
security find-identity -v -p codesigning
```

Look for a line like:

```
1) AABBCCDD11223344... "Apple Development: Your Name (XXXXXXXXXX)"
```

Then create the config file:

```bash
mkdir -p ~/.config/agent-harbor-dev
echo "CODESIGN_IDENTITY=your-40-char-sha1-hash-here" > ~/.config/agent-harbor-dev/env
```

You can also set overrides in the project-local `.env` file (gitignored).
See `env.sample` at the project root for all available variables.

## Step 5 — Create or Update the Provisioning Profile

A provisioning profile ties together:

- An **App ID** (e.g. `com.agentharbor.AgentHarbor`)
- One or more **certificates** (yours must be included)
- A set of **entitlements** (including `com.apple.developer.fskit.fsmodule`)

### Option A: Automatic Signing via Xcode (recommended for getting started)

1. Open the AgentHarbor Xcode project:
   ```bash
   just setup-agent-harbor-xcode   # generates .xcodeproj from project.yml
   open apps/macos/AgentHarbor/AgentHarbor.xcodeproj
   ```
2. Select the **AgentHarbor** target > **Signing & Capabilities**.
3. Check **Automatically manage signing**.
4. Select team `22N368X833`.
5. Xcode will create/update a development provisioning profile that includes
   your certificate and the required entitlements.

The build system searches for profiles by their internal Name field across
the standard Xcode profile directories, so no manual file copying or
renaming is needed.

### Option B: Manual Signing (required for `just build-agent-harbor`)

If you use the `just build-agent-harbor` or `just build-agent-harbor-release`
targets, signing happens via explicit `codesign` calls. These targets read
the `CODESIGN_IDENTITY` environment variable (your certificate's SHA-1
fingerprint), which is set up by `just user-setup` in Step 4.

You may also need a provisioning profile:

1. Go to the [Apple Developer portal > Certificates, Identifiers & Profiles >
   Profiles](https://developer.apple.com/account/resources/profiles/list).
2. Find the existing **"Agent Harbor Development"** profile. If your certificate
   is not included, a team Admin needs to **edit** the profile and add your
   certificate to it, then click **Save** / **Generate**.
3. Download the updated profile. For macOS the file will have a
   `.provisionprofile` extension.
4. Double-click to install it. Xcode will place it in the correct directory
   automatically.

### How the Build System Finds Your Identity

The build system reads signing configuration from environment variables.
These are loaded automatically by direnv from two files (in order):

1. `~/.config/agent-harbor-dev/env` — global, per-machine (created by
   `just user-setup`)
2. `.env` in the project root — project-local overrides (gitignored)

The key variable is `CODESIGN_IDENTITY` (your certificate SHA-1). The other
signing variables (`APPLE_DEVELOPMENT_TEAM`, `APPLE_CODE_SIGN_IDENTITY`,
`APPLE_PROVISIONING_PROFILE`) have team-wide defaults and rarely need to be
changed. See `env.sample` at the project root for the full list.

## Step 6 — Build and Test

```bash
# Build the extension + host app (debug, with code signing)
just build-agent-harbor

# Install to /Applications (required for FSKit activation)
just install-agent-harbor

# Run the basic mount test
just test-fskit-basic-mount
```

## Verifying Your Signature

After building, verify the signed bundles:

```bash
# Check extension signature
codesign -dvvv apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex

# Check app bundle signature
codesign -dvvv apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app

# Verify entitlements are embedded
codesign -d --entitlements - apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex
```

You should see `com.apple.developer.fskit.fsmodule` in the entitlements output.

## Troubleshooting

### "CODESIGN_IDENTITY is not set"

```
❌ CODESIGN_IDENTITY is not set. Cannot sign the app bundle.
```

Run `just user-setup` to auto-detect your certificate, or manually set the
variable in `~/.config/agent-harbor-dev/env`. Then run `direnv reload`.

### "No identity found"

```
error: /path/to/AgentHarbor.app: No identity found
```

Your keychain does not contain a certificate matching the signing identity.
Run `security find-identity -v -p codesigning` and verify you have a valid
Apple Development certificate. If not, repeat Step 3.

### "0 valid identities found" but certificate exists

If `security find-identity -p codesigning` (without `-v`) shows your
certificate but `security find-identity -v -p codesigning` shows 0, the
Apple WWDR G3 intermediate certificate is missing from your keychain.
Run `just user-setup` — it will detect this and install the intermediate
certificate automatically.

### "Profile doesn't include signing certificate" / AMFI error -413

**Symptom:** The app fails to launch with:

```
Error Domain=NSPOSIXErrorDomain Code=163 "Unknown error: 163"
```

And `log show` reveals:

```
amfid: Restricted entitlements not validated, bailing out.
       Error: No matching profile found
```

**Cause:** The provisioning profile was generated with a different Apple
Development certificate than the one currently in your keychain. This commonly
happens when:

- A new developer joins the team and creates their own certificate
- A certificate was revoked and recreated
- The profile was generated before the current certificate existed

Each provisioning profile contains a list of specific certificates it trusts.
macOS (AMFI) checks at launch time that the signing certificate is in this list.
If not, it blocks the app with error code 163 (EPOLICY).

`just user-setup` detects this automatically and tells you which profiles need
updating.

**Fix — requires a team Admin:**

1. Go to <https://developer.apple.com/account/resources/profiles/list>
2. Click on **"Agent Harbor Development"** (host app profile)
3. Click **Edit**
4. In the Certificates section, check the box for the new developer's certificate
5. Click **Save** / **Generate**
6. Download the regenerated `.provisionprofile` and double-click to install
7. Repeat for **"AgentHarborFS Provisioning Profile"** (extension profile)
8. Run `just user-setup` again to verify

> **Note:** There is no API or CLI tool to add a certificate to an existing
> profile without admin access to the Apple Developer portal. The App Store
> Connect API can delete and recreate profiles programmatically (see
> [API docs](https://developer.apple.com/documentation/appstoreconnectapi/post-v1-profiles)),
> but this requires a team API key (`.p8` file) which must be set up by an admin.

### Extension Not Appearing in System Settings

- Make sure the app is in `/Applications` (not in the build directory).
- Relaunch the app.
- Check `pluginkit -m -p com.apple.fskit.fsmodule` for registration.
- Ensure `systemextensionsctl developer on` is active.

### "Operation not permitted" on mount

- Verify the extension is code-signed: `codesign -v /Applications/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex`
- Verify entitlements include `com.apple.developer.fskit.fsmodule`.
- Check that the provisioning profile is correctly installed and includes your
  certificate (run `just user-setup` to verify).

## References

- [Apple — TN3125: Inside Code Signing: Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)
- [Apple — TN3127: Inside Code Signing: Requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements)
- [Apple — Create a development provisioning profile](https://developer.apple.com/help/account/provisioning-profiles/create-a-development-provisioning-profile)
- [Apple — Supported capabilities (macOS)](https://developer.apple.com/help/account/reference/supported-capabilities-macos/)
- [Apple — FSKit Documentation](https://developer.apple.com/documentation/fskit)
- [Apple Developer Forums — FSKit](https://developer.apple.com/forums/tags/fskit)
- [FSKit Mounting Guide (internal)](../FSKit-Mounting-Guide.md)
- [Testing FSKit in CI (internal)](../../specs/Research/AgentFS/Testing-an-FSKit-System-Extension-in-CI.md)
