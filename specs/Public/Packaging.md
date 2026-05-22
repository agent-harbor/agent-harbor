# Agent Harbor Packaging

## Overview

This document describes the design rationale and constraints that govern how Agent Harbor is
packaged for distribution. It captures _why_ packaging decisions were made, not _what_ has been
implemented — for implementation status and milestone tracking, see
[Packaging.milestones.org](Packaging.milestones.org).

Agent Harbor ships on three platforms:

| Platform | Architectures   | Primary Format                                            | Status  |
| -------- | --------------- | --------------------------------------------------------- | ------- |
| Linux    | x86_64, aarch64 | .deb, .rpm, AppImage, .pkg.tar.zst, .apk, tarball, Docker | Active  |
| macOS    | arm64, x86_64   | .dmg (app bundle), Homebrew                               | Active  |
| Windows  | x86_64          | .exe (NSIS) / .msi                                        | Active  |

## Package Components

Every distributable artifact is composed from these components:

| Component                   | Description                               | Platforms        | Notes                                                                     |
| --------------------------- | ----------------------------------------- | ---------------- | ------------------------------------------------------------------------- |
| `ah` CLI                    | Main CLI tool with embedded webui         | All              | Standalone binary; webui assets embedded via `rust-embed`                 |
| `llm-api-proxy`             | LLM API proxy with routing and metrics    | All              | Request routing, API translation, scenario playback; bundled with CLI     |
| `agentfs-fuse`              | FUSE filesystem host                      | Linux            | Mounts agent workspaces via FUSE; requires `fuse3` at runtime             |
| `ah-fs-snapshots-daemon`    | Privileged sandbox daemon                 | All              | Required for chroot-based sandboxing; runs as root; LaunchDaemon on macOS |
| `sandbox-tools`             | Non-SIP GNU tools for interpose shims     | macOS only       | SIP workaround; see [Sandbox Tools Rationale](#sandbox-tools-rationale)   |
| Agent Harbor Electron app   | Desktop GUI (electron-builder)            | Linux, macOS     | On macOS, serves as the host app bundle for the FSKit extension           |
| `AgentFSKitExtension.appex` | FSKit filesystem extension                | macOS            | Requires macOS 15.4+; bundled in `Contents/Extensions/` of Electron app   |
| SwiftUI AgentHarbor.app     | Native SwiftUI application                | macOS (dev only) | Development playground; **not** shipped to end users                      |
| AI coding agents            | Bundled codex, codex-acp, claude-code-acp | Linux, macOS     | Linux: separate package; macOS: in app bundle Resources                   |
| ah-lib                      | Standard library of prompts and skills    | All              | Review agents, skills, workflow commands, agent system prompts            |
| Voice runtime               | Whisper GGML model + Piper TTS runtime    | Windows          | Offline STT model + Piper exe/DLLs/voice; see [Voice](#voice-windows)     |
| Shell completions           | bash/zsh/fish completions                 | All              | Generated via `clap_complete` at build time                               |

---

## Dependency Model

Agent Harbor distinguishes between **hard dependencies** and **soft dependencies**. This
model governs what gets bundled, what gets declared as a package dependency, and what
features degrade gracefully when absent.

### Hard Dependencies

A component is a **hard dependency** when Agent Harbor cannot start or cannot provide its
core value proposition without it. Hard dependencies are resolved in one of two ways:

1. **Bundled directly**: When no upstream package exists for the targeted distribution
   (e.g., `agentfs-fuse`, `ah-fs-snapshots-daemon`, `llm-api-proxy`), the component is
   compiled and included in the Agent Harbor package itself.

2. **Declared as a package dependency**: When the component is available from the
   distribution's package manager (e.g., `fuse3`, `tmux`), it is listed as a hard
   dependency in the package metadata (`Depends:` in deb, `Requires:` in rpm).

Hard dependencies include all components listed in the [Package Components](#package-components)
table above, plus runtime libraries and system services needed for core features
(sandboxing, filesystem snapshots, desktop automation, browser automation).

### Soft Dependencies

A component is a **soft dependency** when its absence disables a specific feature but does
not prevent Agent Harbor from functioning. Soft dependencies are:

- Listed as `Recommends:` (deb/rpm) or `optdepends:` (Arch) in package metadata
- Installed automatically in Nix (where all dependencies are managed declaratively)
- Detected at runtime; missing components trigger a clear warning with install instructions

**Current soft dependencies:**

| Component      | Feature Enabled                       | Detection Method                  |
| -------------- | ------------------------------------- | --------------------------------- |
| `zellij`       | Alternative terminal multiplexer      | `which zellij`                    |
| `screen`       | Alternative terminal multiplexer      | `which screen`                    |
| GUI test tools | Xvfb, mesa, wf-recorder, wl-screenrec | `which Xvfb`, `which wf-recorder` |

### Nix Exception

In the Nix package (`agent-harbor` flake output), **all dependencies—hard and soft—are
automatically installed** as part of the Nix closure. There is no distinction at install
time; the Nix derivation pulls in everything. This is by design: Nix users expect
reproducible, complete environments.

### Soft Dependency Support Across Package Formats

| Format                  | Mechanism         | Behavior                                                       |
| ----------------------- | ----------------- | -------------------------------------------------------------- |
| `.deb` (APT)            | `Recommends`      | Installed by default; skippable with `--no-install-recommends` |
| `.rpm` (DNF)            | `Recommends`      | Installed by default (since RPM 4.12 / Fedora 24+)             |
| `.pkg.tar.zst` (pacman) | `optdepends`      | Shown to user during install; **not** auto-installed           |
| `.apk` (Alpine)         | _(not supported)_ | No recommends concept — only hard `depends`                    |
| Nix flake               | Nix closure       | All dependencies installed automatically                       |

---

## ah-lib Standard Library

Agent Harbor ships a **standard library** (`ah-lib`) of runtime assets consumed by agents
and the orchestration system. These include review agent prompts, skill definitions,
workflow commands, and agent system prompts.

### Directory Structure

```
ah-lib/
├── review-agents/
│   ├── Shared-Review-Harness.md           # Template for all reviewers
│   ├── Security-Reviewer.md
│   ├── Test-Integrity-Reviewer.md
│   ├── Goal-Adherence-Reviewer.md
│   ├── ... (12 reviewer prompts total)
│   └── Accessibility-Reviewer.md
├── skills/
│   └── Desktop-Automation.md              # Agent capability guidelines
├── agents/
│   ├── Implementation-Agent.md            # Coding agent system prompt
│   └── Manager-Agent.md                   # Orchestration agent system prompt
├── workflows/
│   └── (standard workflow commands)
└── README.md
```

### Distribution

ah-lib is included in **every** distribution format:

| Format                 | Location                                  |
| ---------------------- | ----------------------------------------- |
| Nix package            | `$out/share/agent-harbor/ah-lib/`         |
| .deb / .rpm / .apk     | `/usr/share/agent-harbor/ah-lib/`         |
| Portable tarball       | `agent-harbor-portable-*/share/ah-lib/`   |
| macOS app bundle       | `Contents/Resources/ah-lib/`              |
| Docker image           | `/usr/share/agent-harbor/ah-lib/`         |
| Rust binary (fallback) | Embedded via `rust-embed` at compile time |

### Customization

Users can override the standard library for project-specific needs:

- `--ah-lib <PATH>`: **Fully replace** the standard library with a custom directory.
  Only files in `<PATH>` are available; the built-in library is ignored entirely.

- `--ah-lib-overlay <PATH>`: **Selectively patch** specific files. When a file is
  requested, the loader checks `<PATH>` first; if absent, it falls back to the built-in
  library. This allows overriding e.g. a single reviewer prompt without replacing
  everything.

Both flags are also available as configuration keys (`ah-lib.path`, `ah-lib.overlay-path`).

### Public Distribution

The ah-lib directory is published to the `agent-harbor/agent-harbor` public repository,
enabling users to fork and customize it. A forked ah-lib can be pointed to via `--ah-lib`
for full customization of review agents, skills, and agent prompts.

---

## Linux Packaging

### Package Hierarchy

Linux packages are organized into a unified package with optional sub-packages:

```
agent-harbor              (unified — CLI + Electron + fs + daemon + ah-lib)
├── agent-harbor-fs       (agentfs-fuse only, lightweight)
│   └── fuse3 (runtime dependency)
└── agent-harbor-ai-tools (codex, codex-acp, claude-code-acp)
```

The CLI and GUI are no longer separate packages. Features like browser automation
(`ah ask`, `ah research`, `ah chat`) and desktop automation (`ah agent start --with-desktop`)
depend on Electron and Playwright, which were previously only in the GUI package.
Maintaining two packages created a confusing situation where the "CLI" package could not
perform core workflows.

| Package                 | Contents                                                                                                    | Use Case                              |
| ----------------------- | ----------------------------------------------------------------------------------------------------------- | ------------------------------------- |
| `agent-harbor-fs`       | `agentfs-fuse`                                                                                              | Users who only need filesystem mounts |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp`                                                                     | AI coding agent integrations          |
| `agent-harbor`          | `ah`, `ah-fs-snapshots-daemon`, `llm-api-proxy`, `agentfs-fuse`, Electron app, ah-lib, desktop/browser deps | Full installation                     |

### System Dependencies

The `agent-harbor` package declares both hard and soft dependencies on system packages:

| Dependency     | Type | Purpose                                                             |
| -------------- | ---- | ------------------------------------------------------------------- |
| `fuse3`        | Hard | FUSE filesystem support                                             |
| `tmux`         | Hard | Terminal multiplexer — required for `ah` session management         |
| `sway`         | Hard | Headless Wayland compositor for desktop automation sessions (Linux) |
| `appium`       | Hard | Desktop/mobile automation server for computer-use (bundled via npx) |
| `at-spi2-core` | Hard | Accessibility bus for desktop automation (Linux)                    |
| `ffmpeg`       | Hard | Video recording for desktop sessions                                |
| `nodejs`       | Hard | Runtime for Electron, claude-code-acp, and MCP servers              |
| `electron`     | Hard | Browser automation host and desktop GUI                             |
| `zellij`       | Soft | Alternative multiplexer — used when available                       |
| `screen`       | Soft | Alternative multiplexer — used when available                       |
| GUI test tools | Soft | Xvfb, mesa, wf-recorder, wl-screenrec — for test recording          |

See the [Dependency Model](#dependency-model) section above for how hard and soft
dependencies map to package metadata across formats.

**`ah-fs-snapshots-daemon`:** This daemon is **required on all platforms** for sandbox
functionality. It runs as a privileged service (root) and handles chroot-based isolation,
privilege dropping, Seatbelt policy application (macOS), and PTY forwarding.

- **Linux**: Part of `agent-harbor` package; installed as systemd unit; also handles
  ZFS/Btrfs snapshot management for filesystem-based isolation.
- **macOS**: Bundled in app Resources; installed as LaunchDaemon; essential for chroot
  operations which require root privileges. See Local-Sandboxing-on-macOS.md §10.0.

**`sandbox-tools` on Linux:** Not needed. The `sandbox-tools` package exists solely to work
around macOS SIP restrictions on `DYLD_INSERT_LIBRARIES`. On Linux, `LD_PRELOAD` works on
all binaries without restriction, so interpose shims function with the standard system tools.

### Distribution Formats

Linux binaries are distributed through two parallel approaches, each optimized for
different trade-offs:

#### 1. Nix Bundler Packages (~77 MB, self-contained)

Generated via [NixOS/bundlers](https://github.com/NixOS/bundlers) and
[nix-appimage](https://github.com/ralismark/nix-appimage). Each package includes
the entire Nix closure — all dependencies are bundled from `/nix/store`.

- Formats: `.deb`, `.rpm`, AppImage
- Pro: zero external dependencies — works on any Linux regardless of system packages
- Con: large (~77 MB) because the full Nix closure is embedded
- AppImage variant uses squashfs for faster startup vs extraction

#### 2. Lightweight Packages via nfpm (~15–20 MB)

Generated via [nfpm](https://nfpm.goreleaser.com/) using portable binaries (patchelf'd
with bundled libs) or musl static binaries. These declare system dependencies like `fuse3`.

- Formats: `.deb`, `.rpm`, `.pkg.tar.zst` (Arch), `.apk` (Alpine)
- Pro: small, fast, uses standard system package conventions
- Con: portable variants require glibc 2.39+ (Ubuntu 24.04+); musl static works everywhere
- Config files: `packaging/nfpm/agent-harbor.yaml`, `agent-harbor-fs.yaml`, `agent-harbor-ai-tools.yaml`

#### 3. Portable Tarballs

Patchelf'd binaries with bundled `libseccomp.so.2`. The ELF interpreter is patched to
use the system dynamic linker. Distributed as `.tar.gz` — extract anywhere and run.

```
agent-harbor-portable-<version>-x86_64-linux.tar.gz
  agent-harbor-portable-x86_64-linux/
    bin/ah
    bin/agentfs-fuse
    bin/ah-fs-snapshots-daemon
    bin/llm-api-proxy
    lib/libseccomp.so.2
```

#### 4. Musl Static Binaries

Fully static binaries linked against [musl libc](https://musl.libc.org/). Zero external
dependencies — works on _any_ Linux including Alpine (musl-based) and older distributions
(Ubuntu 20.04, Debian 11, CentOS 7) where glibc is too old for the portable approach.

Built via `pkgsStatic` in Nix with `CARGO_BUILD_TARGET = "x86_64-unknown-linux-musl"`.

### Why Self-Contained Packages

Nix-built binaries cannot run on standard Linux systems as-is because:

1. **Hardcoded ELF interpreter paths** — Nix binaries reference
   `/nix/store/<hash>-glibc-2.42/lib/ld-linux-x86-64.so.2`, which doesn't exist
   on non-NixOS systems.

2. **glibc version mismatches** — NixOS unstable uses glibc 2.42, while Ubuntu 20.04
   ships glibc 2.31. Symbols from newer glibc versions (`GLIBC_2.39` etc.) cause
   runtime `GLIBC_xxx not found` failures.

3. **RPATH references** — Shared library paths point into `/nix/store`.

The three portable approaches solve this differently:

- **Patchelf**: rewrites the interpreter and RPATH to use system paths + bundled libs
- **Musl static**: eliminates dynamic linking entirely
- **Nix bundler**: embeds the entire Nix store closure into the package

### Linux Package Repositories

| Repository          | Format         | URL                             | Status      |
| ------------------- | -------------- | ------------------------------- | ----------- |
| APT (Debian/Ubuntu) | `.deb`         | `https://apt.agent-harbor.com`  | Implemented |
| YUM (Fedora/RHEL)   | `.rpm`         | `https://yum.agent-harbor.com`  | Implemented |
| Arch (pacman)       | `.pkg.tar.zst` | `https://arch.agent-harbor.com` | Implemented |
| Alpine (apk)        | `.apk`         | `https://apk.agent-harbor.com`  | Implemented |

All repositories are static files hosted on Cloudflare R2 (zero egress fees, global CDN).
Packages are GPG-signed. Alpine uses RSA keys (not GPG) per apk conventions.

---

## macOS Packaging

### Design Constraints

Apple's platform imposes constraints that fundamentally shape the macOS packaging approach:

1. **FSKit extensions require an app bundle** — The `AgentFSKitExtension.appex` must live
   in `Contents/Extensions/` of a host application. There is no way to distribute a FSKit
   extension as a standalone binary.
   ([Apple docs: Installing System Extensions and Drivers](https://developer.apple.com/documentation/systemextensions/installing-system-extensions-and-drivers))

2. **App must be in `/Applications`** — System extension activation only works when the
   host app is installed in `/Applications` (or a subdirectory of it). Running from
   `~/Downloads` or a build directory will fail to register the extension.

3. **Code signing with Developer ID** — Required for distribution outside the App Store.
   Unsigned or ad-hoc-signed apps are blocked by Gatekeeper on other users' machines.

4. **Notarization** — Apple scans the binary for malware and issues a ticket that
   Gatekeeper verifies. Without notarization, users see a scary "unidentified developer"
   dialog that most won't bypass.

5. **SIP (System Integrity Protection)** — Blocks `DYLD_INSERT_LIBRARIES` on system
   binaries in `/usr/bin/`. This drives the need for sandbox-tools (see below).

6. **Single self-contained bundle** — Unlike Linux where components are split into
   separate packages, macOS users expect a single `.app` that contains everything.

### macOS App Bundle Structure

The end-user macOS app bundle is an Electron application. The Electron app serves as the
host bundle that contains the FSKit system extension and the `ah` CLI binary as additional
resources. A separate native SwiftUI application (`AgentHarbor.app`) exists in the
repository as a development playground but is **not** shipped to end users.

```
Agent Harbor.app/                    # Electron app bundle (one per architecture)
  Contents/
    MacOS/
      Agent Harbor                   # Electron main process
    Extensions/
      AgentFSKitExtension.appex/     # FSKit filesystem extension (macOS 15.4+)
    Resources/
      cli/
        ah                           # CLI binary (with embedded webui)
        ah-fs-snapshots-daemon       # Privileged sandbox daemon (required)
        llm-api-proxy                # LLM API proxy (routing, metrics, translation)
        codex                        # AI coding agent
        codex-acp                    # AI coding agent (ACP variant)
        claude-code-acp              # AI coding agent (ACP variant)
        activate-system-extension    # FSKit extension activator utility
      sandbox-tools/                 # Non-SIP GNU tools (see Sandbox Tools Rationale)
        bin/
          bash, grep, sed, ...       # GNU alternatives not protected by SIP
        lib/
          libgmp.10.dylib, ...       # Bundled dylibs (portable, no /nix/store refs)
      daemons/
        com.agentharbor.daemon.plist # LaunchDaemon plist for ah-fs-snapshots-daemon
    Info.plist
    embedded.provisionprofile        # Production only (Developer ID builds)
```

**Per-architecture bundles:** We build separate DMGs for Apple Silicon (arm64) and Intel
(x86_64). Each DMG contains a single-architecture app bundle with binaries named using
their original names (e.g. `ah`, not `ah-arm64`). This avoids unnecessary complexity in
runtime binary resolution and keeps the bundle lean — users download only the DMG for
their architecture. There is no universal/fat DMG; Apple Silicon is the primary target
and Intel support is maintained for the small number of remaining x86_64 Macs.

**Why Electron as the host bundle:** The FSKit extension must live inside a `.app` bundle
in `/Applications`. Rather than shipping two separate apps (a SwiftUI host just for FSKit +
an Electron GUI), the Electron app serves both roles: it provides the desktop GUI _and_
acts as the host for the system extension. This gives users a single app to install.

**Known gap:** `sandbox-tools` (non-SIP GNU binaries) are **not** currently included in the
app bundle. The `ah` binary inside the DMG therefore cannot use `DYLD_INSERT_LIBRARIES`
interpose shims for command tracing on system binaries. This gap needs resolution — see
[Sandbox Tools Rationale](#sandbox-tools-rationale) for details.

### Sandbox Tools Rationale

Agent Harbor's command tracing uses `DYLD_INSERT_LIBRARIES` interpose shims to intercept
filesystem operations made by AI coding agents. On macOS, SIP (System Integrity Protection)
blocks library injection into any binary under `/usr/bin/`, `/usr/sbin/`, or `/bin/`.

**The problem:** When an AI agent runs `/usr/bin/bash` or `/usr/bin/grep`, the interpose
shim is silently stripped by the kernel. Command tracing sees nothing.

**The solution:** Ship GNU alternatives from Nix that are _not_ SIP-protected. The `ah`
binary is wrapped with `AH_SANDBOX_TOOLS_DIR` pointing to a directory containing:

- `bashInteractive`, `coreutils`, `findutils`, `gnugrep`, `gawk`, `gnused`
- `gnutar`, `gzip`, `xz`, `which`, `gitMinimal`

When sandbox-tools are available, `ah` uses these instead of the system binaries, allowing
interpose shims to work.

**When sandbox-tools are needed:**

- Pre-macOS 15.4, when using the FUSE transport with interpose-based tracing
- On macOS 15.4+ with FSKit, the filesystem extension intercepts operations at the VFS
  layer, eliminating the need for interpose shims in many (but not all) scenarios

**Current state:**

- In the Nix flake: `sandbox-tools` is a `symlinkJoin` of the GNU packages above, and
  `ah-binary` is wrapped with `AH_SANDBOX_TOOLS_DIR` pointing to it
- In the DMG: sandbox-tools are **not** included — this is a known gap
  - The build script copies `ah` to `Resources/cli/` but does not copy sandbox-tools
  - Resolving this requires deciding on the bundle location (e.g., `Resources/sandbox-tools/`)
    and updating the build script and `ah` binary to discover them relative to the bundle

### What Goes in the DMG vs. What's Separate

| Distribution Channel    | Contents                                                                     | Target User                         |
| ----------------------- | ---------------------------------------------------------------------------- | ----------------------------------- |
| **DMG** (primary)       | `AgentHarbor.app` (Electron) containing GUI + CLI + daemon + FSKit extension | Typical macOS users                 |
| **Homebrew** (CLI-only) | `ah` + `ah-fs-snapshots-daemon` + `llm-api-proxy` + shell completions        | Developers who don't need GUI/FSKit |

### DMG Distribution

The DMG uses a drag-to-Applications layout (not `.pkg` installer). Rationale:

- FSKit extensions are managed at runtime by the app — no installer actions needed
- The app registers the extension via the SystemExtensions framework on first launch
- This is the same approach used by
  [Tailscale's standalone macOS variant](https://tailscale.com/kb/1065/macos-variants)

**Two DMG pipelines exist:**

1. **electron-builder DMG** (primary, for end users): Configured in `electron-builder.yml`
   under the `dmg:` section. Produces the Electron-based `AgentHarbor.app` with all bundled
   resources. Built via `just build-electron-macos-dmg`. The DMG window positions the app
   icon and an `/Applications` symlink for drag-and-drop installation.

2. **`scripts/build-dmg.sh`** (for the SwiftUI dev bundle): Uses `hdiutil` directly. This
   is only used for the SwiftUI development app, not for end-user distribution.

### CLI Symlink

On first launch, the host app offers to create `/usr/local/bin/ah` symlinked to
`/Applications/AgentHarbor.app/Contents/Resources/cli/ah`. This requires:

- User consent (dialog with admin privilege escalation via `osascript`)
- App must be running from `/Applications/` (not Downloads or a build directory)
- Preference stored in UserDefaults to avoid repeated prompts

Implementation: `apps/macos/AgentHarbor/AgentHarbor/CLISymlinkHelper.swift`

### LaunchDaemon Installation

The `ah-fs-snapshots-daemon` is **required** for sandbox functionality on macOS (chroot
operations require root privileges). The daemon installation follows a pattern similar to
Docker Desktop and Tailscale: install a privileged helper on first use with user consent.

#### Architecture Decision

**Chosen Approach:** Self-installing daemon with osascript privilege escalation

- **Alternative 1 (SMAppService)**: Modern macOS 13+ framework, but requires Swift/Objective-C
  code and significant complexity for Electron apps.
- **Alternative 2 (electron-sudo package)**: Third-party npm dependency with maintenance risk.
- **Chosen approach**: Daemon binary includes `install` subcommand; Electron app uses
  `osascript` to request privileges (same pattern as CLI symlink helper).

**Rationale:**

- Minimal dependencies (no third-party packages)
- Consistent with existing CLI symlink implementation
- User sees standard macOS authentication dialog
- Works across all macOS versions (not limited to 13+)
- Self-contained: all installation logic in the daemon binary

#### Installation Flow

**1. Daemon Binary Capabilities**

The `ah-fs-snapshots-daemon` binary provides these subcommands:

```bash
# Install the LaunchDaemon (requires root via sudo)
ah-fs-snapshots-daemon install

# Uninstall the LaunchDaemon (requires root via sudo)
ah-fs-snapshots-daemon uninstall

# Check installation status (no root required)
ah-fs-snapshots-daemon status

# Run as daemon (invoked by launchd)
ah-fs-snapshots-daemon start
```

**The `install` subcommand performs these steps:**

1. Verify it's running from `/Applications/Agent Harbor.app/Contents/Resources/cli/`
2. Copy plist from app bundle to system location:
   ```bash
   cp "/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist" \
      /Library/LaunchDaemons/
   chmod 644 /Library/LaunchDaemons/com.agentharbor.daemon.plist
   chown root:wheel /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
3. Create log directory:
   ```bash
   mkdir -p /Library/Logs/AgentHarbor
   chmod 755 /Library/Logs/AgentHarbor
   ```
4. Bootstrap the LaunchDaemon (modern approach):
   ```bash
   launchctl bootstrap system /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
   Falls back to legacy `launchctl load` on older macOS versions.
5. Wait for daemon socket to appear (verify successful start)
6. Exit with code 0 on success, non-zero on failure with descriptive stderr

**2. Electron App Detection and Installation**

**Trigger points:**

- On first launch (check during app initialization)
- When sandbox features are accessed but daemon is not running
- Manual trigger via Settings → Advanced → "Install Sandbox Daemon"

**Detection logic:**

```typescript
async function isDaemonInstalled(): Promise<boolean> {
  // Check if plist exists
  const plistExists = existsSync('/Library/LaunchDaemons/com.agentharbor.daemon.plist');

  // Check if daemon is running (socket exists)
  const socketPath = join(
    os.homedir(),
    'Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock',
  );
  const socketExists = existsSync(socketPath);

  return plistExists && socketExists;
}
```

**Installation prompt:**

When daemon is not installed, the Electron app shows a dialog:

```
Title: "Agent Harbor Requires Sandbox Daemon"

Message:
Agent Harbor uses a privileged daemon to provide secure sandboxed
workspaces. This is a one-time setup that requires your password.

The daemon:
• Runs in the background (started automatically by macOS)
• Provides isolated filesystem environments for AI agents
• Requires administrator privileges (similar to Docker Desktop)

[Learn More]  [Not Now]  [Install Daemon]
```

**Installation execution:**

```typescript
async function installDaemon(): Promise<void> {
  const daemonPath = resolveDaemonBinaryPath();
  const shellCmd = `"${daemonPath}" install`;

  // Use osascript to request admin privileges (same as CLI symlink helper)
  const escapedCmd = shellCmd.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const osaArgs = ['-e', `do shell script "${escapedCmd}" with administrator privileges`];

  try {
    execSync(`osascript ${osaArgs.map(a => `'${a}'`).join(' ')}`, {
      stdio: 'pipe',
      timeout: 120_000, // 2 minutes for user to authenticate
    });

    // Verify installation succeeded
    await waitForDaemonSocket(30_000); // 30s timeout

    showSuccessDialog();
  } catch (error) {
    handleInstallationError(error);
  }
}
```

**Error handling:**

- **User cancelled**: Log and return silently (don't nag)
- **Installation failed**: Show error dialog with troubleshooting steps
- **Daemon won't start**: Show logs location and suggest manual verification

**3. User Preference Storage**

Store installation state in `electron-store`:

```typescript
interface DaemonConfig {
  installationAttempted: boolean; // User saw the prompt
  installationSucceeded: boolean; // Daemon was successfully installed
  userDeclined: boolean; // User clicked "Don't Ask Again"
  lastCheckTime: string; // ISO timestamp of last status check
}
```

**4. Uninstallation**

When user uninstalls Agent Harbor (drags to Trash), the daemon remains installed.
This is intentional for safety (avoid breaking active sessions).

**Manual uninstallation:**

```bash
# Via daemon binary
sudo /Applications/Agent\ Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon uninstall

# Or manually
sudo launchctl bootout system /Library/LaunchDaemons/com.agentharbor.daemon.plist
sudo rm /Library/LaunchDaemons/com.agentharbor.daemon.plist
```

**Settings UI option:** "Uninstall Sandbox Daemon" button in Settings → Advanced
(uses same osascript privilege escalation to call `daemon uninstall`)

#### Security Considerations

**Privilege escalation safety:**

- Installation only works when app is in `/Applications/` (prevent malicious copies)
- Daemon binary verifies its own path before installing
- LaunchDaemon plist has hardcoded path to app bundle (can't be hijacked)
- osascript shows standard macOS authentication dialog (user sees what's being run)

**Daemon safety:**

- Runs as root but immediately drops privileges after chroot
- Communicates via Unix socket with user-specific permissions
- No network access (loopback only if needed for sandbox networking features)
- Logs all privileged operations to system logs

#### Implementation Files

| File                                                                | Purpose                              |
| ------------------------------------------------------------------- | ------------------------------------ |
| `crates/ah-fs-snapshots-daemon/src/install.rs`                      | Install/uninstall/status subcommands |
| `electron-app/src/main/daemon-installer.ts`                         | Electron app installation logic      |
| `electron-app/build-resources/daemons/com.agentharbor.daemon.plist` | LaunchDaemon configuration           |
| `docs/macOS-Daemon-Installation.md`                                 | User-facing documentation            |

#### Testing Strategy

**Unit tests:**

- Daemon `install` subcommand logic (mock filesystem/launchctl)
- Electron detection logic

**Integration tests:**

- Full installation flow on clean macOS VM
- Verify daemon socket appears after installation
- Test uninstallation cleanup

**Manual testing:**

- Test on macOS 12, 13, 14, 15 (launchctl compatibility)
- Test with SIP enabled/disabled
- Test installation failure scenarios (disk full, permissions denied)

---

## First-Run Onboarding and Setup Wizard

**Complete Specification:** See [User-Onboarding.md](User-Onboarding.md).

Agent Harbor provides onboarding wizards for initial configuration (selecting terminal multiplexer, configuring AI agents, importing credentials). Most onboarding steps are performed automatically during installation (e.g., daemon installation, FSKit extension activation on macOS), while others require user interaction (e.g., agent credential setup).

### Packaging-Specific Requirements

**macOS DMG:**

- Bundle Electron onboarding wizard module (`electron-app/src/main/onboarding-wizard/`)
- Include daemon installer for GUI access
- Bundle FSKit extension activation utility

**Linux Packages:**

- Include systemd unit file in `.deb`/`.rpm` packages
- Install `ah-core` crate (contains shared onboarding logic)
- Ensure `ah onboard` CLI command available post-install

**Install Scripts:**

- Automated daemon installation during scripted installs
- macOS: Prompts to launch GUI app after installation
- See §Install Script Specification for complete behavior

**Homebrew:**

- Formula includes daemon installation step
- CLI-only (no GUI wizard)

- Add `test_macos_daemon_installation` to `scripts/test-install.sh`
- Verify daemon binary is invoked with `install` subcommand
- Verify launchctl shows daemon as running after script completes

### Implementation Files

| File                                                | Purpose                                     |
| --------------------------------------------------- | ------------------------------------------- |
| `crates/ah-cli/src/onboard/mod.rs`                  | CLI onboarding command entry point          |
| `crates/ah-cli/src/onboard/detection.rs`            | Tool detection logic (multiplexers, agents) |
| `crates/ah-cli/src/onboard/wizard.rs`               | Ratatui wizard UI                           |
| `crates/ah-cli/src/onboard/config_writer.rs`        | Config file persistence                     |
| `crates/ah-core/src/onboard.rs` (future)            | Shared onboarding orchestration             |
| `crates/ah-rest-server/src/onboard.rs` (future)     | REST API endpoints for onboarding           |
| `electron-app/src/main/onboarding-wizard/` (future) | Electron wizard implementation              |
| `install/install-nix.sh`                            | Install script with macOS daemon setup      |

### Milestones

See Packaging.milestones.org:

- **M27**: Install Script macOS Daemon Integration
- **M28**: Centralize Onboarding Logic in ah-core
- **M29**: REST API Endpoints for Onboarding Operations
- **M30**: Electron Multi-Step Onboarding Wizard

---

## Install Script Specification

**Canonical Script:** `install/install.sh` (available at `https://install.agent-harbor.com/install.sh`)

The install script provides automated setup via `curl | bash`. Users choose between **Nix** (binary cache, all agents included) or **native** (system package manager, minimal footprint) installation methods.

The script is an implementation of this specification—when this spec changes, the script implementation changes in response.

### Design Principles

- **User choice**: Prompt for installation method (Nix vs native) if not specified via flag
- **Leverage existing sudo**: Use `sudo` for system-level tasks to minimize redundant privilege prompts
- **Platform-aware**: Adapt behavior based on OS (Linux vs macOS) and chosen method
- **Idempotent**: Safe to run multiple times; detect and skip existing installations
- **Graceful degradation**: If optional components fail, continue installation with warnings
- **Clear next steps**: Guide user to appropriate onboarding flow after installation

### Installation Method Selection

**Platform-specific behavior:**

- **Linux**: User chooses between Nix (binary cache, all agents) or native (system package manager)
- **macOS**: Always uses DMG/app bundle (no Nix required, binaries bundled in app)

**Command-line flags (Linux only):**

```bash
curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix     # Nix installation
curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --native  # Native packages
curl -fsSL https://install.agent-harbor.com/install.sh | bash                 # Interactive prompt
```

**Interactive prompt (Linux, no flag provided):**

```
Choose installation method:

  1) Nix Installation (recommended)
     • Fast: Pre-built binaries from cache (seconds, not minutes)
     • Complete: Includes ALL AI coding agents (Claude Code, Goose, Gemini, OpenCode, etc.)
     • Isolated: Installed in /nix, doesn't interfere with system packages
     • Requires: Installing Nix package manager (~1GB storage)

  2) Native Installation
     • Familiar: Uses your system's package manager (APT, YUM, DNF, etc.)
     • Minimal: Agent Harbor only, install agents separately
     • No extra package manager required

Enter choice [1-2]:
```

Default: Option 1 (Nix)

---

### Nix Installation Flow (Linux Only)

1. **Check for existing installation**
   - If `ah` is already in PATH and working: Prompt "Already installed. Reinstall? [y/N]"
   - Default: Skip installation

2. **Install Nix package manager** (if not present)
   - Run Nix installer: `sh <(curl -L https://nixos.org/nix/install) --daemon`
   - Requires `sudo` for multi-user installation
   - Update PATH to include Nix

3. **Install Agent Harbor from binary cache**
   - Download pre-built binaries from Cachix binary cache
   - Install `ah` CLI binary
   - Install `ah-fs-snapshots-daemon` binary
   - Install all AI coding agents (Claude Code, Goose, Gemini, OpenCode, etc.)
   - Set up shell completions (bash, zsh, fish)
   - Add to PATH

4. **Install daemon as systemd service**
   - Function: `setup_snapshot_daemon_systemd_unit_for_nix_profile()`
   - Generate systemd unit file
   - Copy to `/etc/systemd/system/ah-fs-snapshots-daemon.service` with `sudo`
   - Run `sudo systemctl daemon-reload`

5. **Install tmux** (if needed)
   - Check if tmux is installed: `which tmux`
   - If not found: Detect package manager and install via `sudo <pkg-mgr> install tmux` (with user confirmation)
   - If installation fails: Print warning, continue

6. **Print completion message**

   ```
   ╭─────────────────────────────────────────╮
   │  Agent Harbor installation complete! ✅  │
   ╰─────────────────────────────────────────╯

   Next steps:
     1. Enable and start the daemon:
        sudo systemctl enable --now ah-fs-snapshots-daemon

     2. Run onboarding wizard:
        ah onboard

     3. Launch TUI dashboard:
        ah tui

   For help: ah --help
   ```

**Exit status:**

- `0` - Installation succeeded
- `1` - Installation failed

---

### Native Installation Flow (Option 2)

When user selects native installation, behavior depends on platform and detected package manager.

#### Linux (APT/DNF/YUM/APK/Pacman)

1. **Detect package manager**
   - Debian/Ubuntu: `apt`
   - Fedora: `dnf`
   - RHEL/CentOS/Rocky/AlmaLinux: `yum`
   - Alpine: `apk`
   - Arch/Manjaro: `pacman`
   - openSUSE: `zypper`

2. **Add repository and GPG key**
   - Download GPG public key from repository URL
   - Add to system keyring
   - Add Agent Harbor repository to package manager sources:
     - APT: `/etc/apt/sources.list.d/agent-harbor.list`
     - YUM/DNF: `/etc/yum.repos.d/agent-harbor.repo`
     - APK: `/etc/apk/repositories`
     - Pacman: `/etc/pacman.conf`

3. **Update package lists**
   - APT: `sudo apt-get update`
   - DNF: `sudo dnf makecache`
   - YUM: `sudo yum makecache`
   - APK: `sudo apk update`
   - Pacman: `sudo pacman -Sy`

4. **Install Agent Harbor package**
   - Install package: `sudo <pkg-mgr> install agent-harbor tmux`
   - Package includes:
     - `ah` CLI binary
     - `ah-fs-snapshots-daemon` binary
     - Systemd unit file (auto-installed by package manager)
     - Shell completions

5. **Start daemon**
   - Systemd unit is installed by package
   - Daemon can be enabled and started: `sudo systemctl enable --now ah-fs-snapshots-daemon`

6. **Print completion message**

   ```
   ╭─────────────────────────────────────────╮
   │  Agent Harbor installation complete! ✅  │
   ╰─────────────────────────────────────────╯

   Next steps:
     1. Enable and start the daemon:
        sudo systemctl enable --now ah-fs-snapshots-daemon

     2. Run onboarding wizard:
        ah onboard

     3. Launch TUI dashboard:
        ah tui

   For help: ah --help
   ```

#### macOS (DMG/App Bundle)

**Note:** macOS installation uses the app bundle approach. CLI binaries (`ah`, `ah-fs-snapshots-daemon`) are bundled inside the app at `/Applications/Agent Harbor.app/Contents/Resources/cli/`. No Nix installation required.

1. **Check prerequisites**
   - Verify Homebrew is installed (required for tmux)
   - If not: Print install instructions and exit

2. **Detect architecture**
   - `arm64` (Apple Silicon) or `x86_64` (Intel)

3. **Download Agent Harbor DMG**
   - URL: `https://downloads.agent-harbor.com/macos/latest/AgentHarbor-latest-{arch}.dmg`
   - Or version-specific: `https://downloads.agent-harbor.com/macos/v{version}/AgentHarbor-{version}-{arch}.dmg`
   - Save to temp directory

4. **Mount DMG**
   - Execute: `hdiutil attach /tmp/AgentHarbor.dmg -nobrowse -readonly`
   - Find mount point

5. **Install app bundle to /Applications**
   - Copy `Agent Harbor.app` from mounted DMG to `/Applications/`
   - App bundle contains:
     - Electron GUI app
     - CLI binaries in `Contents/Resources/cli/`:
       - `ah`
       - `ah-fs-snapshots-daemon`
     - FSKit extension in `Contents/Extensions/`
   - Use `sudo` if `/Applications` not writable
   - Remove existing installation if present

6. **Install daemon as LaunchDaemon** (using existing sudo)
   - Locate daemon binary from app bundle:
     - `/Applications/Agent Harbor.app/Contents/Resources/cli/ah-fs-snapshots-daemon`
   - Execute: `sudo "$daemon_bin" install`
     - Daemon handles plist creation
     - Runs `launchctl bootstrap`
     - Waits for socket verification (30s timeout)
   - On success: Daemon installed and running
   - On failure: Print warning with manual install instructions

7. **Enable FSKit extension**
   - The FSKit extension lives in `Contents/Extensions/` and must be activated
     via the SystemExtensions framework before it can mount filesystems.
   - Execute: `/Applications/Agent Harbor.app/Contents/Resources/cli/ah system enable-extensions`
   - Does not require `sudo` — SystemExtensions activation is user-scoped.
   - On success: Extension registered and active
   - On failure: Print warning with manual activation instructions
     (System Settings → General → Login Items & Extensions)

8. **Create CLI symlink**
   - Symlink `ah` binary from app bundle to `/usr/local/bin/ah`:
     ```bash
     sudo ln -sf '/Applications/Agent Harbor.app/Contents/Resources/cli/ah' /usr/local/bin/ah
     ```
   - Allows running `ah` from terminal without full path

9. **Install tmux** (if needed)
   - Check if tmux is installed: `which tmux`
   - If not and Homebrew is available: `brew install tmux`
   - If Homebrew not available: Print install instructions

10. **Unmount DMG**
    - Execute: `hdiutil detach {mount_point} -quiet`

11. **Prompt to launch GUI app**

    ```
    ╭──────────────────────────────────────────╮
    │  Agent Harbor installation complete! ✅   │
    ╰──────────────────────────────────────────╯

    Agent Harbor has been installed to:
      /Applications/Agent Harbor.app

    The daemon has been installed and is running.
    CLI is available at: /usr/local/bin/ah

    Launch Agent Harbor now? [Y/n]:
    ```

    **User input handling:**
    - Default choice: **Yes** (pressing Enter launches app)
    - Accepted inputs for "Yes": `Y`, `y`, `yes`, `YES`, `<Enter>`
    - Accepted inputs for "No": `N`, `n`, `no`, `NO`
    - Invalid input: Re-prompt

12a. **If user chooses Yes:** - Execute: `open -a "Agent Harbor"` - Print: "Opening Agent Harbor..." - GUI app launches - GUI wizard runs remaining onboarding steps: - Daemon installation step is skipped (already installed) - FSKit extension activation step is skipped (already enabled by install script) - Agent setup (credential import, selection) - Completion

12b. **If user chooses No:** - Print next steps:

````
You can launch Agent Harbor anytime from:
• Applications folder (Finder)
• Spotlight (⌘+Space, type "Agent Harbor")
• Command line: open -a "Agent Harbor"

      Or run CLI onboarding wizard:
        ah onboard

      Then launch TUI dashboard:
        ah tui

      For help: ah --help
      ```

**Exit status:**

- `0` - Installation succeeded
- `1` - Installation failed

---

1. **Check for existing installation**
   - If `ah` is already in PATH and working: Prompt "Already installed. Reinstall? [y/N]"
   - Default: Skip installation

2. **Install Nix package manager** (if not present)
   - Run Nix installer: `sh <(curl -L https://nixos.org/nix/install) --daemon`
   - Requires `sudo` for multi-user installation
   - Update PATH to include Nix

3. **Install Agent Harbor CLI from binary cache**
   - Download pre-built binaries from Cachix binary cache
   - Install `ah` CLI binary
   - Install `ah-fs-snapshots-daemon` binary
   - Set up shell completions (bash, zsh, fish)
   - Add to PATH

4. **Install daemon as systemd service**
   - Function: `setup_snapshot_daemon_systemd_unit_for_nix_profile()`
   - Locate `ah-fs-snapshots-daemon` binary
   - Generate systemd unit file with paths and permissions:

     ```ini
     [Unit]
     Description=Agent Harbor Filesystem Snapshots Daemon
     After=network.target local-fs.target
     Wants=zfs.target

     [Service]
     Type=simple
     ExecStart=/path/to/ah-fs-snapshots-daemon
     Restart=on-failure
     RestartSec=5

     [Install]
     WantedBy=multi-user.target
     ```

   - Use `sudo` to copy to `/etc/systemd/system/ah-fs-snapshots-daemon.service`
   - Run `sudo systemctl daemon-reload`

5. **Install tmux** (if needed)
   - Check if tmux is installed: `which tmux`
   - If not found:
     - Detect package manager (apt, yum, dnf, pacman, apk)
     - Run: `sudo <pkg-mgr> install tmux` (with user confirmation)
   - If installation fails: Print warning, continue

6. **Print completion message**

   ```
   ╭─────────────────────────────────────────╮
   │  Agent Harbor installation complete! ✅  │
   ╰─────────────────────────────────────────╯

   Next steps:
     1. Enable and start the daemon:
        sudo systemctl enable --now ah-fs-snapshots-daemon

     2. Run onboarding wizard:
        ah onboard

     3. Launch TUI dashboard:
        ah tui

   For help: ah --help
   ```

**Exit status:**

- `0` - Installation succeeded
- `1` - Installation failed (missing dependencies, download failed, etc.)

### macOS Installation Flow

When the install script runs on macOS:

1. **Check for existing installation**
- If `ah` is already in PATH and working: Prompt "Already installed. Reinstall? [y/N]"
- Default: Skip installation

2. **Install Nix package manager** (if not present)
- Run Nix installer for macOS
- Update PATH

3. **Download and install Agent Harbor.app**
- Download `Agent Harbor.app` from release artifacts
- Verify code signature (if available)
- Use `sudo` to copy to `/Applications/Agent Harbor.app`
- Set ownership and permissions

4. **Install CLI tools from binary cache**
- Install `ah` CLI binary
- Install `ah-fs-snapshots-daemon` binary
- Set up shell completions
- Add to PATH

5. **Install daemon as LaunchDaemon** (using existing sudo)
- Function: `setup_snapshot_daemon_launchd_for_macos()`
- Locate `ah-fs-snapshots-daemon` binary
- Execute: `sudo "$daemon_bin" install`
  - Delegates to daemon's built-in install subcommand
  - Creates `/Library/LaunchDaemons/com.agentharbor.daemon.plist`
  - Runs `launchctl bootstrap system /Library/LaunchDaemons/com.agentharbor.daemon.plist`
  - Waits for daemon socket to appear (30-second timeout)
- On success: Print "✓ Daemon installed and running"
- On failure: Print warning with manual install instructions:
  ```
  Warning: Daemon installation failed
  You can install it manually later:
    sudo ah-fs-snapshots-daemon install
  ```

6. **Enable FSKit extension**
- Execute: `ah system enable-extensions`
- Activates the FSKit extension bundled in the app via the SystemExtensions framework
- Does not require `sudo`
- On failure: Print warning with manual activation instructions

7. **Install tmux** (if needed)
- Check if tmux is installed
- If not found and Homebrew is available:
  - Prompt: "Install tmux via Homebrew? [Y/n]"
  - Run: `brew install tmux`
- If Homebrew not available: Print install instructions for tmux

8. **Prompt to launch GUI app**

````

╭──────────────────────────────────────────╮
│ Agent Harbor installation complete! ✅ │
╰──────────────────────────────────────────╯

Agent Harbor has been installed to:
/Applications/Agent Harbor.app

The daemon has been installed and is running.
FSKit extension is enabled.

Launch Agent Harbor now? [Y/n]:

```

**User input handling:**
- Default choice: **Yes** (pressing Enter launches app)
- Accepted inputs for "Yes": `Y`, `y`, `yes`, `YES`, `<Enter>`
- Accepted inputs for "No": `N`, `n`, `no`, `NO`
- Invalid input: Re-prompt

9a. **If user chooses Yes:**

- Execute: `open -a "Agent Harbor"`
- Print: "Opening Agent Harbor..."
- GUI app launches
- GUI wizard runs remaining onboarding steps:
- Daemon installation step is skipped (already installed)
- FSKit extension activation step is skipped (already enabled by install script)
- Agent setup (credential import, selection)
- Completion

9b. **If user chooses No:**

- Print next steps:

```

You can launch Agent Harbor anytime from:
• Applications folder (Finder)
• Spotlight (⌘+Space, type "Agent Harbor")
• Command line: open -a "Agent Harbor"

Or run CLI onboarding wizard:
ah onboard

Then launch TUI dashboard:
ah tui

For help: ah --help

```

**Exit status:**

- `0` - Installation succeeded
- `1` - Installation failed

### GUI Integration After Install Script

When the GUI app is launched (either by install script or manually):

1. **Detect install script completion:**
 - Check if daemon is running: `GET /api/onboard/daemon-status`
 - If `installed && running`: Daemon was installed by install script

2. **Adapt wizard flow:**
 - **Skip daemon installation step**
 - Show notification: "✓ Daemon configured during installation"
 - **Skip FSKit extension activation step** (macOS only)
 - Show notification: "✓ FSKit extension enabled during installation"
 - Proceed to agent setup

This prevents redundant daemon installation and FSKit activation prompts for install script users.

### Error Handling

**Critical errors** (stop installation):

- Nix installation fails
- Cannot download binaries from cache
- Cannot create /Applications directory (macOS)

**Non-critical errors** (warn and continue):

- Daemon installation fails → User can install manually later
- tmux installation fails → User can install manually
- GUI launch fails → Print manual launch instructions

**Idempotency:**

- Detect existing installations before overwriting
- Skip steps that are already complete
- Safe to re-run after partial installation

### Testing

**Automated tests:**

- `scripts/test-install-nix.sh` - Test install script on Linux/macOS containers
- Verify all binaries installed
- Verify daemon running
- Verify PATH updated
- Verify shell completions installed

**Manual tests:**

- Fresh macOS VM: Run install script → Verify GUI launches → Complete wizard
- Fresh Linux VM: Run install script → Run `ah onboard` → Launch `ah tui`
- Re-run install script: Verify idempotency, no duplicate installations

---

## Windows Packaging

### Design Constraints

Windows packaging is governed by a few platform realities:

1. **End users expect a single installer (.exe or .msi)** — not a tarball or a
   pile of files. Both NSIS (`.exe`) and MSI are shipped so users and IT
   admins can pick the appropriate format.
2. **WinFsp is a hard runtime dependency** for the AgentFS Windows adapter
   and for the sandbox's hidden fallback mounts. See
   [Local-Sandboxing-on-Windows §3](Sandboxing/Local-Sandboxing-on-Windows.md)
   and [AgentFS-WinFsp-Adapter](AgentFS/AgentFS-WinFsp-Adapter.md).
3. **Authenticode signing is required** to avoid SmartScreen warnings.
   Two modes are supported: a self-signed certificate for local development
   and Azure Artifact Signing (managed HSM certs) for production CI.
4. **The Windows sandbox needs an interpose DLL** in addition to executables;
   `ah_sandbox_interpose_shim.dll` is bundled alongside the `.exe`s.
5. **No daemon binary on Windows.** `ah-fs-snapshots-daemon` is Unix-only.
   Sandbox privilege boundaries on Windows are provided by AppContainer + Job
   Objects (per Local-Sandboxing-on-Windows §15), with a small WFP/loopback
   helper added as a follow-up if required. The installer therefore does
   **not** ship a Windows analogue of `ah-fs-snapshots-daemon`.

### Installer Payload

Both the NSIS and MSI installers produce the same on-disk layout under the
chosen installation directory, with the Electron app's auxiliary files in
`resources/` next to the main `.exe`:

```
<install dir>/
  Agent Harbor.exe                    # Electron host
  resources/
    ah-lib/                           # Standard library (review agents, skills, …)
    cli/
      ah.exe                          # CLI with embedded webui + voice features
      llm-api-proxy.exe               # LLM API proxy
      agentfs-winfsp-host.exe         # AgentFS WinFsp adapter host
      ah_sandbox_interpose_shim.dll   # Sandbox interpose DLL (cdylib)
    voice-models/                     # Bundled voice runtime — see §Voice
      whisper/
        ggml-base.bin                 # Offline Whisper STT model (~141 MB)
      piper/
        runtime/windows-x86_64/       # piper.exe + onnxruntime.dll + espeak-ng
        voices/                       # en_US-lessac-medium.onnx + .onnx.json
    app.asar
    …
```

The set of files in `resources/cli/` and `resources/voice-models/` is locked
in by integration tests
(`crates/ah-sandbox-windows-e2e-tests/tests/windows_packaging_contract_tests.rs`)
which fail CI if any required entry is removed from the
`win.extraResources` block of `electron-builder.yml`, from the
`build-cli-windows-x64` Justfile recipe, or from the `windows-package`
provisioning profile.

### WinFsp Dependency Handling

WinFsp is **not** bundled in the installer (it is a kernel-mode driver with
its own signed installer maintained upstream at <https://winfsp.dev/>).

Both Windows installers detect WinFsp at install time:

- **NSIS** — `build-resources/installer.nsh` reads
  `HKLM\SOFTWARE\WinFsp\InstallDir` on both the 64-bit and 32-bit registry
  views. If missing, it shows a clear dialog with the official download URL
  and lets the user choose whether to continue (default Yes — so the GUI can
  still guide the user through manual WinFsp installation post-install).
- **MSI** — electron-builder's `msi` target compiles a fixed WiX template
  with no option for a custom `.wxs`, so the WinFsp check is injected into the
  generated `project.wxs` by the top-level `msiProjectCreated` hook
  `build-resources/msiWinFsp.cjs`. The hook adds a WiX `<RegistrySearch>` for
  `HKLM\SOFTWARE\WinFsp\InstallDir` (64-bit and 32-bit views) plus a
  non-fatal JScript custom action that warns the user — with the
  <https://winfsp.dev/> URL — when WinFsp is absent. The warning runs only
  under an attended install (`UILevel >= 4`) and uses `Return="ignore"` so it
  never aborts the install; silent MDM/Intune deployments (`/qn`) skip the
  dialog so the push never hangs. This matches the NSIS "warn, don't
  hard-block" behavior.

Both checks are locked in by the packaging contract test
(`windows_packaging_contract_tests.rs`).

### Voice (Windows)

The Windows package ships a working voice subsystem — both cloud and offline
speech-to-text and offline text-to-speech — with no extra setup for the end
user. See [Voice Backend System](Voice-Backend-System.md) and
[Voice Local Backends](Voice-Local-Backends.status.md) for the subsystem
design.

**`ah.exe` is built with voice features compiled in.** The
`build-cli-windows-x64` Justfile recipe builds `ah-cli` with `--features
ah-cli/voice`. The `voice` feature of `ah-cli` re-exposes three `ah-voice`
Cargo features:

| `ah-voice` feature | Capability                          | Native dependency                       |
| ------------------ | ----------------------------------- | --------------------------------------- |
| `local-whisper`    | Offline STT (whisper.cpp)           | whisper.cpp built from source (CMake + libclang) — statically linked into `ah.exe` |
| `cloud-whisper`    | Cloud STT via an HTTP transcription API | `reqwest` (no native lib)            |
| `neural-vad-onnx`  | ONNX neural voice-activity detection | `ort` (ONNX Runtime crate)              |

The Sherpa-ONNX backends (streaming ASR, Kokoro / Kitten TTS) are **not**
included: per [Voice Backend System](Voice-Backend-System.md) they are opt-in
"higher-quality local candidates", and `sherpa-onnx-sys`'s build script
downloads unpinned native archives, which is unacceptable for a reproducible
release build. The always-compiled `threshold-vad` backend provides VAD; the
`neural-vad-onnx` feature links `ort` for forward compatibility.

**The installer bundles the offline voice runtime** under
`resources/voice-models/`:

- **Whisper GGML model** — `ggml-base.bin` (~141 MB). The `base` tier is
  bundled rather than `tiny` (~74 MB) or `small` (~466 MB): it is the
  size/accuracy sweet spot for command dictation, and ~141 MB is modest next
  to the Electron runtime. Offline STT works with no model download.
- **Piper TTS runtime** — `piper.exe` plus its own ONNX Runtime
  (`onnxruntime.dll`), espeak-ng / phonemize DLLs, and `espeak-ng-data`. Piper
  is an external executable (not a Cargo feature). Because the Piper zip ships
  its own ONNX Runtime, **no separate ONNX Runtime DLL is bundled**.
- **Piper voice model** — `en_US-lessac-medium.onnx` plus its `.onnx.json`
  config.

These assets are downloaded and checksum-verified by
`scripts/provision-voice-local-models.py` (the `windows-package` profile) into
`resources/voice-models/` — a gitignored directory — before electron-builder
packages it. `build-electron-windows-x64` depends on the
`provision-voice-models-windows` recipe so the assets are always present at
package time.

**Runtime discovery.** `crates/ah-voice/src/bundled.rs` resolves the bundled
assets relative to the executable: `ah.exe` is installed at
`resources/cli/ah.exe`, so the voice runtime sits at `../voice-models` —
`resources/voice-models/`. `model_manager::model_cache_dir()` returns the
bundled `whisper/` directory when it exists (otherwise the per-user cache),
and the Piper backend falls back to the bundled `piper.exe` / voice model.
`default_local_model()` selects whichever Whisper model the package bundled.
The `AH_VOICE_MODELS_DIR` environment variable overrides the location. This
makes voice work for a fresh install, not just a developer checkout.

The bundled voice resources are locked in by the packaging contract test
(`windows_packaging_contract_tests.rs`).

### Code Signing

| Mode    | Trigger                         | Tool                              |
| ------- | ------------------------------- | --------------------------------- |
| Local   | `WIN_CSC_LINK` / `WIN_CSC_KEY_PASSWORD` set | electron-builder native (PFX) |
| Prod CI | `AZURE_CODE_SIGNING_ENDPOINT` + Azure creds | `build-resources/customSign.cjs` → signtool + Azure dlib |

`customSign.cjs` is **not** referenced from `electron-builder.yml`. Wiring a
custom hook into `win.signtoolOptions.sign` makes electron-builder use only
that hook and bypass the native `WIN_CSC_LINK` / `WIN_CSC_KEY_PASSWORD` path,
which would leave local dev builds unsigned. Instead the release CI workflow
applies the hook with a CLI override:

```
electron-builder --win nsis --x64 \
  --config.win.signtoolOptions.sign=build-resources/customSign.cjs
```

The hook is CommonJS, hence the `.cjs` extension — `electron-app/package.json`
declares `type: module`, so a `.js` file would be parsed as ESM and fail to
`require()`. The hook short-circuits to a no-op if `AZURE_CODE_SIGNING_ENDPOINT`
is unset.

`scripts/sign-windows-local.sh` orchestrates the full pipeline:

1. Build NSIS + MSI via `just build-electron-windows-x64`.
2. Sign the bundled CLI binaries (`resources/cli/*.exe`) — electron-builder
   only signs the host `.exe` and the installer itself, so the extras need a
   separate pass.
3. Verify Authenticode signatures with `Get-AuthenticodeSignature`.

### Distribution Formats

| Format | Use Case                                  | Built By                            |
| ------ | ----------------------------------------- | ----------------------------------- |
| NSIS   | Interactive install, change install dir   | `just build-electron-windows-nsis`  |
| MSI    | IT-managed deployments, MDM/Intune push   | `just build-electron-windows-msi`   |

Auto-updates use electron-builder's GitHub provider (configured in the
top-level `publish:` block). The same release asset stream serves macOS,
Linux AppImage, and Windows NSIS/MSI.

### Key Source Files

| File                                                       | Purpose                                                      |
| ---------------------------------------------------------- | ------------------------------------------------------------ |
| `electron-app/electron-builder.yml` (`win:`/`nsis:`/`msi:`) | Windows packaging config — NSIS + MSI targets, extraResources |
| `electron-app/build-resources/installer.nsh`               | NSIS include script — WinFsp prerequisite check              |
| `electron-app/build-resources/msiWinFsp.cjs`               | MSI `msiProjectCreated` hook — injects the WinFsp check into the WiX project |
| `electron-app/build-resources/customSign.cjs`              | Production code-signing hook (Azure Artifact Signing)        |
| `scripts/sign-windows-local.sh`                            | Local build + sign + verify pipeline                         |
| `crates/ah-sandbox-windows-e2e-tests/tests/windows_packaging_contract_tests.rs` | Locked-in spec contract — installer payload, NSIS include, sign hook, publish |
| `Justfile` `build-cli-windows-x64`                         | Builds `ah.exe` (with `--features ah-cli/voice`), `llm-api-proxy.exe`, `agentfs-winfsp-host.exe`, and `ah_sandbox_interpose_shim.dll` |
| `Justfile` `provision-voice-models-windows`                | Downloads + checksum-verifies the bundled voice runtime into `resources/voice-models/` |
| `scripts/provision-voice-local-models.py` (`windows-package` profile) | Pinned URLs/checksums for the bundled Whisper model + Piper runtime/voice |
| `crates/ah-voice/src/bundled.rs`                           | Resolves bundled voice assets relative to `ah.exe` at runtime |
| `docs/contributors/getting-started-on-windows.md`          | Dev environment bootstrap (incl. WinFsp install)             |
| `docs/contributors/how-to-set-up-production-code-signing.md` | Azure Artifact Signing setup                               |

---

## Code Signing and Notarization

### Signing Order

All macOS signing follows Apple's inside-out requirement
([TN2206](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)):
sign nested bundles and executables first, then the containing bundle. Do **not** use
`--deep`.

1. Sign CLI binaries in `Resources/cli/` (hardened runtime)
2. Sign `AgentFSKitExtension.appex` with FSKit entitlements
3. Sign `AgentHarbor.app` with host app entitlements
4. Sign the DMG itself

### Local Development

- **Certificate**: Apple Development (per-developer, in Keychain)
- **Setup**: `just user-setup` auto-detects the certificate and sets `CODESIGN_IDENTITY`
- **Signing tool**: `codesign` (Apple's native tool, requires GUI session context)
- **Notarization**: `just notarize-local` using `rcodesign` with App Store Connect API key
- Credentials: `NOTARY_API_KEY` (base64 .p8), `NOTARY_API_KEY_ID`, `NOTARY_API_ISSUER_ID`
- Pipeline: build → sign → DMG → `rcodesign notary-submit --staple` → verify

### CI (Production)

- **Certificate**: Developer ID Application (from GitHub Secrets, PEM format)
- **Signing tool**: `rcodesign` (Rust tool — avoids Keychain/GUI session issues on
headless nix-darwin CI runners where Apple's `codesign` fails with "no identity found")
- **Notarization**: `xcrun notarytool submit --wait` (Apple's tool, uses App Store
Connect API key from Secrets)
- **Stapling**: `xcrun stapler staple` embeds the notarization ticket for offline
Gatekeeper verification
- **`--for-notarization` flag**: Tells rcodesign to add hardened runtime + timestamp
(equivalent to `codesign --options runtime --timestamp`)

**Note:** There is a plan to unify local and CI pipelines so both use `rcodesign` for
signing and `rcodesign notary-submit --staple` for notarization. See
`docs/Release-Checklist.md` for the TODO.

### Entitlements

The Electron host app and the FSKit extension each have their own entitlements file.
The host app entitlements include Electron-specific exceptions for the V8 JavaScript engine.

**Host app** (`electron-app/build-resources/entitlements.mac.plist`):

| Entitlement                                              | Purpose                                                               |
| -------------------------------------------------------- | --------------------------------------------------------------------- |
| `com.apple.security.cs.allow-jit`                        | JIT compilation for Chromium's V8 engine (Electron requirement)       |
| `com.apple.security.cs.allow-unsigned-executable-memory` | V8 requires loading unsigned executable memory (Electron requirement) |
| `com.apple.developer.fskit.fsmodule`                     | Core FSKit filesystem module capability                               |
| `com.apple.developer.system-extension.install`           | Allows installing/activating the FSKit extension                      |
| `com.apple.security.application-groups`                  | IPC with extension via `group.com.agentharbor.AgentHarbor`            |

**FSKit extension** (`adapters/macos/xcode/AgentFSKitExtension/AgentFSKitExtension.entitlements`):

| Entitlement                                         | Purpose                                                   |
| --------------------------------------------------- | --------------------------------------------------------- |
| `com.apple.security.app-sandbox`                    | Required for FSKit modules                                |
| `com.apple.developer.fskit.fsmodule`                | Core FSKit filesystem module capability                   |
| `com.apple.security.files.user-selected.read-write` | User file access                                          |
| `com.apple.security.application-groups`             | IPC with host app via `group.com.agentharbor.AgentHarbor` |

The `system-extension.install` entitlement is **restricted** — it requires explicit
approval from Apple before it can be included in a Developer ID provisioning profile.
The `fskit.fsmodule` entitlement may also require approval (FSKit is new as of
macOS 15.4). See M9 in [Packaging.milestones.org](Packaging.milestones.org) for the approval
process.

**Electron build signing architecture (inside-out, per Apple TN2206):**

electron-builder uses `entitlementsInherit` (set to a separate
`entitlements.mac.inherit.plist` with only JIT + unsigned-executable-memory) for
Electron helper processes (Renderer, GPU, Plugin). The FSKit extension requires
different entitlements (`app-sandbox` + `fskit.fsmodule`) that are incompatible with
the helper entitlements — so it must be signed separately.

This is handled by:

1. **`afterPack.cjs`** hook — runs after the `.app` is assembled but _before_
   electron-builder invokes `@electron/osx-sign`. Signs the extension with its
   FSKit-specific entitlements and embeds provisioning profiles for both the host app
   and the extension.

2. **`signIgnore`** in `electron-builder.yml` — a regex that tells `@electron/osx-sign`
   to skip `AgentFSKitExtension.appex` entirely, preserving the correct signature
   applied by `afterPack.cjs`.

3. electron-builder then signs the host app and all helpers with the host entitlements
   and `entitlementsInherit` respectively, sealing the already-signed extension inside.

This satisfies Apple's inside-out signing requirement: the innermost bundle (extension)
is signed first, then the outer bundle (host app) is signed on top.

### Provisioning Profiles

Production (Developer ID) builds require provisioning profiles embedded at:

- Host app: `Contents/embedded.provisionprofile`
- Extension: `Contents/Extensions/AgentFSKitExtension.appex/Contents/embedded.provisionprofile`

These profiles link the code signing identity to the entitlements approved by Apple.
Development builds (with SIP disabled) do not require provisioning profiles.

Reference: [Apple TN3125: Inside Code Signing — Provisioning Profiles](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)

---

## Binary Portability Requirements

Every binary shipped to end users must be self-contained — it must not reference paths
that only exist in the build environment (e.g., `/nix/store`). This is a hard requirement
because users install Agent Harbor on standard Linux distributions and macOS machines that
do not have Nix.

### Linux

| Binary Type           | Requirement                                                               | Verification                          |
| --------------------- | ------------------------------------------------------------------------- | ------------------------------------- |
| Portable (patchelf'd) | No `/nix/store` in `ldd` output; system linker; bundled `libseccomp.so.2` | `scripts/verify-portable-*.sh`        |
| Musl static           | `ldd` reports "statically linked" or "not a dynamic executable"           | `scripts/verify-portable-*.sh`        |
| AI coding agents      | Same as above — no `/nix/store` references                                | `scripts/verify-portable-ai-tools.sh` |

### macOS

| Binary / Component          | Requirement                                                                         | Verification |
| --------------------------- | ----------------------------------------------------------------------------------- | ------------ |
| `ah` CLI                    | `otool -L` shows only system frameworks (`/usr/lib/`, `/System/`) — no `/nix/store` | Needed       |
| AI coding agents            | Same — no `/nix/store` dylib references                                             | Needed       |
| `sandbox-tools`             | All binaries self-contained — no `/nix/store` dylib references                      | Needed       |
| `AgentFSKitExtension.appex` | Only system frameworks                                                              | Needed       |

**Why this matters on macOS:** Nix-built macOS binaries link against dylibs in
`/nix/store/<hash>-*`. When the app bundle is copied to another machine (which is the
entire point of DMG distribution), those paths don't exist. The binary will crash at
launch with `dyld: Library not loaded`.

**Detection method:** For each Mach-O binary in the bundle, run `otool -L` and assert
that no output line contains `/nix/store`. For fat (universal) binaries, check each
architecture slice. The check must cover:

- All executables in `Contents/MacOS/`
- All executables in `Contents/Resources/cli/`
- All executables in `Contents/Resources/sandbox-tools/` (once bundled)
- All binaries inside `Contents/Extensions/AgentFSKitExtension.appex/`

---

## Installation Methods Summary

| Method                                | Platform    | Target User                              | Req ID   |
| ------------------------------------- | ----------- | ---------------------------------------- | -------- |
| Website install script (`curl \| sh`) | Linux       | Developers discovering via website       | REQ-IM1  |
| APT/YUM repositories                  | Linux       | Users wanting automatic updates          | REQ-IM2  |
| Direct .deb/.rpm/.pkg.tar.zst/.apk    | Linux       | Offline installation, air-gapped systems | REQ-IM3  |
| AppImage                              | Linux       | Users without root, portable installs    | REQ-IM4  |
| Docker image                          | Linux/macOS | Server deployments, CI/CD pipelines      | REQ-IM5  |
| macOS .dmg                            | macOS       | Typical macOS users (drag-and-drop)      | REQ-IM6  |
| Homebrew formula                      | macOS       | CLI-only users, developers               | REQ-IM7  |
| Nix flake                             | Linux/macOS | Nix users, development                   | REQ-IM9  |
| Arch Linux package                    | Linux       | Arch/Manjaro users                       | REQ-IM10 |
| Alpine APK package                    | Linux       | Alpine users, container base images      | REQ-IM11 |
| Windows installer                     | Windows     | Windows users (future)                   | REQ-IM8  |

The website install-script path now has two operational modes:

- Production distribution from the canonical install endpoint.
- PR preview distribution from temporary Cloudflare Pages deployments generated by CI.

The install script itself exposes two installation paths:

- **Nix path** (`--nix` / auto-fallback): available in both production and PR preview.
- **Non-Nix distro package-manager path** (`--native`): production-only.

The non-Nix path is production-only by design: distro package managers (APT/YUM/APK/pacman)
expect stable, signed, repository-style metadata and trust configuration that are tied to
production repository domains and release semantics. PR preview deployments therefore only
guarantee the Nix store-path flow.

Publishing is handled by `.github/workflows/nix-ci.yml`:

- On `main`, `build-install-script` redeploys the production installer on
`https://install.agent-harbor.com`.
- On pull requests, the same job deploys preview installers to
`https://agent-harbor-install.pages.dev` and branch-specific preview subdomains.

---

## Key Source Files

| File                                                        | Purpose                                                                      |
| ----------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `electron-app/electron-builder.yml`                         | Electron packaging config (macOS, Linux, Windows targets)                    |
| `electron-app/build-resources/afterPack.cjs`                | electron-builder hook: signs FSKit extension & embeds provisioning profiles  |
| `electron-app/build-resources/entitlements.mac.plist`       | macOS host app entitlements (Electron + FSKit + system-extension)            |
| `electron-app/build-resources/entitlements.mac.inherit.plist` | Electron helper entitlements (JIT + unsigned-memory only)                  |
| `electron-app/src/main/ah-webui-subprocess.ts`              | Runtime `ah` binary resolution                                               |
| `nix/packages.nix`                                          | Package derivations, composition, portable/musl builds, sandbox-tools        |
| `packaging/nfpm/`                                           | Lightweight Linux package configs (agent-harbor, -cli, -fs)                  |
| `packaging/homebrew/agent-harbor.rb`                        | Homebrew formula                                                             |
| `packaging/dmg/`                                            | DMG background image and branding                                            |
| `scripts/build-macos-bundle.sh`                             | SwiftUI app bundle assembly (dev-only, 6-step pipeline)                      |
| `scripts/build-dmg.sh`                                      | DMG creation with drag-to-Applications layout                                |
| `scripts/notarize-local.sh`                                 | Local notarization pipeline (rcodesign)                                      |
| `scripts/verify-macos-signing.sh`                           | Signing and notarization verification                                        |
| `.github/workflows/nix-ci.yml`                              | Nix install-script pipeline: publishes production + PR preview domains       |
| `scripts/nix-pkg-build.sh`                                  | Unified Nix build/eval/stats/metadata/comment helper used by CI              |
| `scripts/bundle-install-script.sh`                          | Bundles install components and injects store paths + build provenance        |
| `.github/workflows/release.yml`                             | CI release pipeline (all platforms)                                          |
| `apps/macos/AgentHarbor/AgentHarbor/CLISymlinkHelper.swift` | First-launch `/usr/local/bin/ah` symlink (SwiftUI, to be ported to Electron) |
| `adapters/macos/xcode/AgentFSKitExtension/`                 | FSKit extension source and entitlements                                      |
```
