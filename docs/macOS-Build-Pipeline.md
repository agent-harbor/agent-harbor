# macOS App Bundle Build Pipeline

This document describes the complete build pipeline for creating the AgentHarbor
macOS app bundle with all components: the native SwiftUI host app, CLI binaries,
and the FSKit extension.

## Overview

The AgentHarbor macOS app bundle contains:

```
AgentHarbor.app/
  Contents/
    MacOS/
      AgentHarbor                   # SwiftUI host app executable
    Extensions/
      AgentHarborFSKitExtension.appex     # FSKit filesystem extension
    Resources/
      cli/
        ah                          # CLI binary (architecture-specific)
        ah-fs-snapshots-daemon      # Background service binary
    Info.plist
    embedded.provisionprofile       # Production only (with approved entitlements)
```

## Quick Start

### Prerequisites

- macOS 15.4 or later
- Xcode Command Line Tools (`xcode-select --install`)
- Rust toolchain (`rustup`)
- Node.js and Yarn
- A valid Apple Development certificate (run `just user-setup` to configure)

### Building

```bash
# Debug build (aarch64, default for development)
just build-macos-bundle

# Release build
just build-macos-bundle-release

# Universal binary (Intel + Apple Silicon)
just build-macos-bundle-universal

# Universal release (for distribution)
just build-macos-bundle-universal-release

# Custom options
ARCH=x86_64 RELEASE=true just build-macos-bundle
```

### Verifying

```bash
# Verify the built bundle
just verify-macos-bundle

# Verify a specific bundle path
just verify-macos-bundle /path/to/AgentHarbor.app
```

## Build Pipeline Details

The build is orchestrated by `scripts/build-macos-bundle.sh`, which executes
the following steps in order:

### Step 1: Build WebUI Static Files

```bash
cd webui/app
yarn install
yarn build
```

The webui is a SolidStart application built in CSR (Client-Side Rendering) mode.
The output goes to `webui/app/dist/client/` and gets embedded into the `ah` CLI
binary at compile time via `rust-embed`.

### Step 2: Build CLI Binaries

```bash
cargo build --target <arch>-apple-darwin --package ah-cli --package ah-fs-snapshots-daemon
```

For universal builds, both `aarch64-apple-darwin` and `x86_64-apple-darwin`
targets are built, then combined using `lipo`.

The WebUI is embedded into `ah` at compile time by `rust-embed`, which reads the
hardcoded path `webui/app/dist/client/` (see
`crates/ah-rest-server/src/webui_assets.rs`). The CSR build step populates that
path before the Rust build; there is no env-var override for the embed.

### Step 3: Build FSKit Extension

The FSKit extension (`AgentHarborFSKitExtension.appex`) is a separate build that
involves:

1. Building the Rust FFI libraries (`agentharborfs-ffi`, `agentharborfs-fskit-bridge`, etc.)
2. Building the Swift extension that links against these libraries

This step uses the existing `just build-agentharborfs-extension-debug` or
`just build-agentharborfs-extension-release` targets.

### Step 4: Build Host Application

```bash
cd apps/macos/AgentHarbor
swift build --configuration <debug|release>
```

The host application is a SwiftUI app that:

- Registers and manages the FSKit extension lifecycle
- Provides a native macOS UI
- Creates the `/usr/local/bin/ah` symlink on first launch (with user consent)

### Step 5: Assemble Bundle

The script creates the proper app bundle structure:

1. Creates directory structure (`MacOS/`, `Extensions/`, `Resources/cli/`)
2. Copies the SwiftUI host executable to `Contents/MacOS/`
3. Copies CLI binaries to `Contents/Resources/cli/`
4. Copies the FSKit extension to `Contents/Extensions/`
5. Processes `Info.plist` with variable substitution

### Step 6: Code Signing (Inside-Out)

Per [Apple Technical Note TN2206](https://developer.apple.com/library/archive/technotes/tn2206/_index.html),
code signing must happen from the inside out. Nested bundles and executables
must be signed before their containing bundle.

The signing order is:

1. **CLI binaries** (`Resources/cli/ah`, `Resources/cli/ah-fs-snapshots-daemon`)
2. **FSKit extension** (`Extensions/AgentHarborFSKitExtension.appex`)
3. **Host app bundle** (`AgentHarbor.app`)

Each component is signed with:

- `--timestamp` (for notarization compatibility)
- `--options runtime` (hardened runtime, required for notarization)
- Appropriate entitlements file

## Code Signing Setup

### Development (Local)

For local development, you need an Apple Development certificate:

1. Run `just user-setup` to auto-detect your certificate
2. The script stores `CODESIGN_IDENTITY` in `~/.config/agent-harbor-dev/env`
3. Reload your shell or run `direnv reload`

See [how-to-set-up-code-signing-for-fskit-development.md](contributors/how-to-set-up-code-signing-for-fskit-development.md)
for detailed instructions.

### Production (CI)

Production builds use a Developer ID Application certificate:

1. Certificate is stored in GitHub Secrets as `PROD_MACOS_CERTIFICATE` (base64-encoded .p12)
2. CI workflow imports the certificate into a temporary keychain
3. Notarization uses an App Store Connect API key
4. The keychain is deleted after the build

See [how-to-set-up-production-code-signing.md](contributors/how-to-set-up-production-code-signing.md)
for the complete guide.

## Entitlements

### Host App Entitlements

`apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements`:

| Entitlement                                    | Purpose                               |
| ---------------------------------------------- | ------------------------------------- |
| `com.apple.security.app-sandbox`               | Required for system extensions        |
| `com.apple.developer.fskit.fsmodule`           | FSKit filesystem module capability    |
| `com.apple.developer.system-extension.install` | Permission to install FSKit extension |
| `com.apple.security.application-groups`        | IPC with extension                    |

### FSKit Extension Entitlements

`adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements`:

| Entitlement                             | Purpose                             |
| --------------------------------------- | ----------------------------------- |
| `com.apple.security.app-sandbox`        | Required for FSKit modules          |
| `com.apple.developer.fskit.fsmodule`    | FSKit filesystem module entitlement |
| `com.apple.security.application-groups` | IPC with host app                   |

## Environment Variables

| Variable                 | Description                              | Default                 |
| ------------------------ | ---------------------------------------- | ----------------------- |
| `CODESIGN_IDENTITY`      | SHA-1 fingerprint of signing certificate | None (required)         |
| `APPLE_DEVELOPMENT_TEAM` | Apple Developer Team ID                  | `22N368X833`            |
| _(webui embed)_          | Compile-time rust-embed; no env override | `webui/app/dist/client` |

## Script Options

```bash
./scripts/build-macos-bundle.sh [OPTIONS]

Options:
  --arch ARCH         Target architecture: aarch64 (default), x86_64, or universal
  --sign IDENTITY     Code signing identity (SHA-1 or name)
  --release           Build in release mode (default: debug)
  --skip-webui        Skip webui build (use existing dist/)
  --skip-cli          Skip CLI binary build (use existing binaries)
  --output-dir DIR    Custom output directory
  --help              Show help message
```

## Output Locations

| Build Type        | Output Path                                                                 |
| ----------------- | --------------------------------------------------------------------------- |
| Debug (aarch64)   | `apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app`    |
| Release (aarch64) | `apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarbor.app`  |
| Debug (x86_64)    | `apps/macos/AgentHarbor/.build/x86_64-apple-macosx/debug/AgentHarbor.app`   |
| Release (x86_64)  | `apps/macos/AgentHarbor/.build/x86_64-apple-macosx/release/AgentHarbor.app` |
| Universal         | `apps/macos/AgentHarbor/.build/apple-macosx/<config>/AgentHarbor.app`       |

## Verification

After building, use the verification script to check the bundle:

```bash
./scripts/verify-macos-bundle.sh <path-to-bundle>
```

The script verifies:

- App bundle structure is correct
- All expected files are present
- CLI binaries are executable and run correctly
- FSKit extension is in the correct location
- Code signatures are valid
- Entitlements are correctly embedded

## Troubleshooting

### "No code signing identity found"

Run `just user-setup` to detect and configure your signing certificate.
You need an Apple Development certificate from a team member of Team ID 22N368X833.

### "FSKit extension not found"

The extension build failed. Check:

1. Rust FFI libraries built successfully
2. The extension exists at `adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex`

### "Code signature invalid"

Signing order matters. The script signs inside-out (extension before host app).
If you manually modified the bundle after signing, re-run the build.

### FSKit extension won't activate

For development:

1. App must be in `/Applications/`
2. SIP may need to be disabled for unsigned/dev-signed extensions
3. Run `just verify-macos-fskit-prereqs` to check prerequisites

For production:

1. App must be notarized
2. Entitlements must be approved by Apple (see M9 in Packaging.status.org)

## Related Documentation

- [Packaging.status.org](../specs/Public/Packaging.status.org) - M6 milestone details
- [FSKit-Integration-Points.md](FSKit-Integration-Points.md) - FSKit architecture
- [FSKit-Mounting-Guide.md](FSKit-Mounting-Guide.md) - FSKit usage guide
- [how-to-set-up-code-signing-for-fskit-development.md](contributors/how-to-set-up-code-signing-for-fskit-development.md)
- [how-to-set-up-production-code-signing.md](contributors/how-to-set-up-production-code-signing.md)

## References

- [Apple Technical Note TN2206 - Code Signing In Depth](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)
- [Apple System Extensions Documentation](https://developer.apple.com/documentation/systemextensions)
- [Installing System Extensions and Drivers](https://developer.apple.com/documentation/systemextensions/installing-system-extensions-and-drivers)
- [FSKit Documentation](https://developer.apple.com/documentation/fskit)
