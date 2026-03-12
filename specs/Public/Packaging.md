# Agent Harbor Packaging

## Overview

This document describes the design rationale and constraints that govern how Agent Harbor is
packaged for distribution. It captures _why_ packaging decisions were made, not _what_ has been
implemented — for implementation status and milestone tracking, see
[Packaging.status.org](Packaging.status.org).

Agent Harbor ships on three platforms:

| Platform | Architectures   | Primary Format                                            | Status  |
| -------- | --------------- | --------------------------------------------------------- | ------- |
| Linux    | x86_64, aarch64 | .deb, .rpm, AppImage, .pkg.tar.zst, .apk, tarball, Docker | Active  |
| macOS    | arm64, x86_64   | .dmg (app bundle), Homebrew                               | Active  |
| Windows  | x86_64          | .exe / .msi                                               | Planned |

## Package Components

Every distributable artifact is composed from these components:

| Component                   | Description                               | Platforms        | Notes                                                                     |
| --------------------------- | ----------------------------------------- | ---------------- | ------------------------------------------------------------------------- |
| `ah` CLI                    | Main CLI tool with embedded webui         | All              | Standalone binary; webui assets embedded via `rust-embed`                 |
| `agentfs-fuse`              | FUSE filesystem host                      | Linux            | Mounts agent workspaces via FUSE; requires `fuse3` at runtime             |
| `ah-fs-snapshots-daemon`    | Privileged sandbox daemon                 | All              | Required for chroot-based sandboxing; runs as root; LaunchDaemon on macOS |
| `sandbox-tools`             | Non-SIP GNU tools for interpose shims     | macOS only       | SIP workaround; see [Sandbox Tools Rationale](#sandbox-tools-rationale)   |
| Agent Harbor Electron app   | Desktop GUI (electron-builder)            | Linux, macOS     | On macOS, serves as the host app bundle for the FSKit extension           |
| `AgentFSKitExtension.appex` | FSKit filesystem extension                | macOS            | Requires macOS 15.4+; bundled in `Contents/Extensions/` of Electron app   |
| SwiftUI AgentHarbor.app     | Native SwiftUI application                | macOS (dev only) | Development playground; **not** shipped to end users                      |
| AI coding agents            | Bundled codex, codex-acp, claude-code-acp | Linux, macOS     | Linux: separate package; macOS: in app bundle Resources                   |
| Shell completions           | bash/zsh/fish completions                 | All              | Generated via `clap_complete` at build time                               |

---

## Linux Packaging

### Package Hierarchy

Linux packages are split into modular components so users install only what they need:

```
agent-harbor              (combined — fs + cli + ai-coding-agents)
├── agent-harbor-cli      (ah, ah-fs-snapshots-daemon)
│   └── agent-harbor-fs   (agentfs-fuse)
│       └── fuse3 (runtime dependency)
├── agent-harbor-ai-tools (codex, codex-acp, claude-code-acp)
└── agent-harbor-gui      (Electron desktop app, separate build)
```

| Package                 | Contents                                  | Use Case                              |
| ----------------------- | ----------------------------------------- | ------------------------------------- |
| `agent-harbor-fs`       | `agentfs-fuse`                            | Users who only need filesystem mounts |
| `agent-harbor-cli`      | `ah`, `ah-fs-snapshots-daemon`            | CLI users, developers                 |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp`   | AI coding agent integrations          |
| `agent-harbor`          | Everything from `fs` + `cli` + `ai-tools` | Full installation                     |
| `agent-harbor-gui`      | Electron app (.deb/.rpm/AppImage)         | Desktop users on Linux                |

### System Dependencies

The `agent-harbor-cli` package declares both hard and soft dependencies on system packages:

| Dependency | Type                         | Purpose                                                     |
| ---------- | ---------------------------- | ----------------------------------------------------------- |
| `fuse3`    | Hard (via `agent-harbor-fs`) | FUSE filesystem support                                     |
| `tmux`     | Hard                         | Terminal multiplexer — required for `ah` session management |
| `zellij`   | Soft (Recommends)            | Alternative multiplexer — used when available               |

**Soft dependency support across package formats:**

| Format                  | Mechanism         | Behavior                                                       |
| ----------------------- | ----------------- | -------------------------------------------------------------- |
| `.deb` (APT)            | `Recommends`      | Installed by default; skippable with `--no-install-recommends` |
| `.rpm` (DNF)            | `Recommends`      | Installed by default (since RPM 4.12 / Fedora 24+)             |
| `.pkg.tar.zst` (pacman) | `optdepends`      | Shown to user during install; **not** auto-installed           |
| `.apk` (Alpine)         | _(not supported)_ | No recommends concept — only hard `depends`                    |

For nfpm configs, this maps to `recommends:` (deb/rpm) and `suggests:` or manual
`optdepends` entries (Arch). Alpine users must install `zellij` manually.

**`ah-fs-snapshots-daemon`:** This daemon is **required on all platforms** for sandbox
functionality. It runs as a privileged service (root) and handles chroot-based isolation,
privilege dropping, Seatbelt policy application (macOS), and PTY forwarding.

- **Linux**: Part of `agent-harbor-cli` package; installed as systemd unit; also handles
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
- Config files: `packaging/nfpm/agent-harbor.yaml`, `agent-harbor-cli.yaml`, `agent-harbor-fs.yaml`

#### 3. Portable Tarballs

Patchelf'd binaries with bundled `libseccomp.so.2`. The ELF interpreter is patched to
use the system dynamic linker. Distributed as `.tar.gz` — extract anywhere and run.

```
agent-harbor-portable-<version>-x86_64-linux.tar.gz
  agent-harbor-portable-x86_64-linux/
    bin/ah
    bin/agentfs-fuse
    bin/ah-fs-snapshots-daemon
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
Agent Harbor.app/                    # Electron app bundle (arch-specific)
  Contents/
    MacOS/
      Agent Harbor                   # Electron main process
    Extensions/
      AgentFSKitExtension.appex/     # FSKit filesystem extension (macOS 15.4+)
    Resources/
      cli/
        ah-arm64                     # CLI binary (with embedded webui) — in arm64 bundle
        ah-fs-snapshots-daemon-arm64 # Privileged sandbox daemon (required) — in arm64 bundle
        codex-arm64                  # AI coding agent — in arm64 bundle
        codex-acp-arm64              # AI coding agent (ACP variant) — in arm64 bundle
        claude-code-acp-arm64        # AI coding agent (ACP variant) — in arm64 bundle
        activate-system-extension-arm64 # FSKit extension activator utility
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

**Arch-specific bundles:** We build separate DMGs for Apple Silicon (arm64) and Intel
(x86_64) rather than universal binaries. Each bundle contains only the binaries for its
target architecture, named with an arch suffix (e.g. `ah-arm64`). The runtime binary
resolver in `ah-webui-subprocess.ts` selects the correct variant based on `process.arch`.
The FSKit extension is the one exception — it is built as a universal binary via
`just build-agentfs-extension-universal` since it's loaded by the system.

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

| Distribution Channel    | Contents                                                                        | Target User                         |
| ----------------------- | ------------------------------------------------------------------------------- | ----------------------------------- |
| **DMG** (primary)       | `AgentHarbor.app` (Electron) containing GUI + CLI + daemon + FSKit extension    | Typical macOS users                 |
| **Homebrew** (CLI-only) | `ah` binary + `ah-fs-snapshots-daemon` + shell completions + LaunchDaemon plist | Developers who don't need GUI/FSKit |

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
2. Detect current architecture (arm64 or x86_64) and create symlink:
   ```bash
   ln -sf ah-fs-snapshots-daemon-{arch} ah-fs-snapshots-daemon
   ```
3. Copy plist from app bundle to system location:
   ```bash
   cp "/Applications/Agent Harbor.app/Contents/Resources/daemons/com.agentharbor.daemon.plist" \
      /Library/LaunchDaemons/
   chmod 644 /Library/LaunchDaemons/com.agentharbor.daemon.plist
   chown root:wheel /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
4. Create log directory:
   ```bash
   mkdir -p /Library/Logs/AgentHarbor
   chmod 755 /Library/Logs/AgentHarbor
   ```
5. Bootstrap the LaunchDaemon (modern approach):
   ```bash
   launchctl bootstrap system /Library/LaunchDaemons/com.agentharbor.daemon.plist
   ```
   Falls back to legacy `launchctl load` on older macOS versions.
6. Wait for daemon socket to appear (verify successful start)
7. Exit with code 0 on success, non-zero on failure with descriptive stderr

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
  const daemonPath = resolveDaemonBinaryPath(); // arch-specific resolution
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

### Overview

Agent Harbor provides comprehensive onboarding experiences to guide users through initial setup:

1. **CLI Onboarding** (`ah onboard`): Terminal-based wizard for terminal multiplexer and agent selection
2. **Electron GUI Wizard**: Multi-step graphical wizard for macOS app users
3. **Install Script Integration**: Automated daemon installation for scripted installs

The goal is to provide a consistent onboarding experience regardless of installation method, while respecting platform conventions and avoiding redundant prompts.

### Architecture: Shared Onboarding Logic

To maintain consistency across CLI and GUI experiences, onboarding logic should be centralized in `ah-core` and exposed via the REST API.

**Current state (as of M26):**

- `ah onboard` is implemented in `crates/ah-cli/src/onboard/` with direct access to detection and config logic
- Electron GUI implements separate detection and installation logic
- No shared API for onboarding operations

**Target architecture:**

- Move onboarding orchestration to `ah-core`
- Expose onboarding operations via REST API endpoints
- CLI and Electron GUI become thin clients that call the same backend operations
- Shared detection logic for multiplexers, agents, daemon status, FSKit extension status

**Benefits:**

- Consistent onboarding experience across platforms
- Single source of truth for tool detection
- Easier testing (test the backend once instead of multiple frontends)
- Electron GUI can leverage existing CLI detection without reimplementing

### CLI Onboarding (`ah onboard`)

**Current implementation** (M26):

Located in `crates/ah-cli/src/onboard/`:

- `detection.rs`: Detects available terminal multiplexers and AI coding agents
- `wizard.rs`: Ratatui-based interactive wizard UI
- `config_writer.rs`: Persists selections to user config file

**Workflow:**

1. Print ASCII banner and version
2. Detect installed multiplexers (tmux, zellij, screen)
3. Detect installed and authenticated agents (claude-code, codex, copilot, gemini, opencode)
4. Validate preconditions (at least one multiplexer, at least one authenticated agent)
5. Launch interactive wizard with current selections pre-populated
6. User selects multiplexer and one or more agents
7. Persist selections to config file (`~/.config/agent-harbor/config.toml`)
8. Print confirmation and next steps

**Validation:**

- Fails gracefully if no multiplexer is installed (prints installation guides)
- Fails gracefully if no authenticated agent is found (lists unauthenticated agents)
- Allows cancellation (Esc key)
- Supports re-running to change selections

### Electron GUI Onboarding Wizard

**Scope:**

The Electron GUI wizard provides a multi-step graphical onboarding experience for users who install via DMG download and drag-to-Applications. It covers:

1. **Welcome screen**: Introduces Agent Harbor and explains what the wizard will do
2. **LaunchDaemon installation** (macOS only): Prompts to install `ah-fs-snapshots-daemon`
   - Checks if already installed (plist + socket verification)
   - Explains why admin privileges are required
   - Uses osascript to run `daemon install` with sudo
   - Shows progress while waiting for socket
   - Handles errors and cancellation gracefully
3. **FSKit extension activation** (macOS only): Guides user through system extension approval
   - Checks if extension is already activated
   - Explains that activation requires System Settings interaction
   - Spawns `activate-system-extension` utility
   - Shows instructions for approving in System Settings → Privacy & Security
   - Polls for extension activation status
4. **Multiplexer and agent selection**: Same as `ah onboard` CLI experience
   - Detects available multiplexers and agents
   - Shows selection UI with checkboxes/radio buttons
   - Persists selections to config file
5. **Completion screen**: Shows "You're all set!" with next steps

**Design principles:**

- **Skip already-completed steps**: If daemon is installed, skip step 2. If FSKit is activated, skip step 3.
- **Optional steps marked clearly**: User can skip non-critical steps ("Skip for Now" button)
- **Progress indicator**: Show which step the user is on (e.g., "Step 2 of 5")
- **Restart recovery**: Store wizard state in electron-store so user can resume if app closes
- **Manual trigger**: Wizard can be re-launched from Settings → Help → "Run Setup Wizard Again"

**Implementation plan:**

1. **Backend API endpoints** (add to `ah-core` REST server):
   - `GET /api/onboard/status` - Returns wizard completion status and available tools
   - `GET /api/onboard/multiplexers` - Returns detected multiplexers (same as CLI)
   - `GET /api/onboard/agents` - Returns detected agents with authentication status
   - `POST /api/onboard/select` - Persists user selections to config file
   - `GET /api/onboard/daemon-status` - Returns daemon installation status (macOS)
   - `GET /api/onboard/fskit-status` - Returns FSKit extension activation status (macOS)

2. **Electron wizard module** (`electron-app/src/main/onboarding-wizard/`):
   - `wizard-state.ts` - Wizard step management and state persistence
   - `wizard-window.ts` - Creates and manages wizard window (separate from main window)
   - `welcome-screen.tsx` - Welcome/introduction step (renderer)
   - `daemon-install-screen.tsx` - LaunchDaemon installation step (renderer)
   - `fskit-activation-screen.tsx` - FSKit extension activation step (renderer)
   - `tool-selection-screen.tsx` - Multiplexer and agent selection (renderer)
   - `completion-screen.tsx` - Final "you're all set" screen (renderer)

3. **Integration with daemon installer**:
   - Reuse `daemon-installer.ts` functions: `isDaemonInstalled()`, `installDaemon()`
   - Wizard calls these functions but displays progress differently (in wizard window)
   - Store installation result in wizard state

4. **Integration with FSKit extension**:
   - Add `isFskitExtensionActivated()` detection function
   - Add `waitForFskitExtensionActivation()` polling function
   - Show user-friendly instructions for System Settings approval flow

5. **Trigger conditions**:
   - First launch from `/Applications/` when no config exists
   - Manual trigger from Settings → Help → "Run Setup Wizard"
   - After major version upgrade (if breaking config changes)

### Install Script Integration

**Rationale:**

Users who install via `curl -fsSL https://install.agent-harbor.com/install.sh | bash` already provide `sudo` access during installation. The install script should leverage this to perform daemon installation automatically, avoiding redundant privilege prompts later.

**Current state:**

- Linux: Install script calls `setup_snapshot_daemon_systemd_unit_for_nix_profile()` which creates systemd service
- macOS: Install script does not install LaunchDaemon (left to Electron GUI or manual user action)

**Proposed change (M27):**

Add macOS LaunchDaemon installation to `install/install-nix.sh`:

```bash
# After installing ah CLI binary to /nix/store or ~/.local/bin

if [[ "$(uname -s)" == "Darwin" ]]; then
  # macOS: Install ah-fs-snapshots-daemon as LaunchDaemon
  local daemon_bin
  if [[ -n "$store_path" ]] && [[ -x "$store_path/bin/ah-fs-snapshots-daemon" ]]; then
    daemon_bin="$store_path/bin/ah-fs-snapshots-daemon"
  elif has_cmd ah-fs-snapshots-daemon; then
    daemon_bin="$(command -v ah-fs-snapshots-daemon)"
  else
    warn "Skipping daemon installation: ah-fs-snapshots-daemon not found"
    return 0
  fi

  echo "Installing Agent Harbor daemon as LaunchDaemon (requires sudo)..."

  # Use the daemon's built-in install subcommand
  # This handles plist creation, launchctl bootstrap, socket verification
  if sudo "$daemon_bin" install; then
    info "✓ Daemon installed successfully"
  else
    warn "Failed to install daemon. You can install manually later with:"
    warn "  sudo ah-fs-snapshots-daemon install"
  fi
fi
```

**Benefits:**

- Single privilege prompt during installation
- Daemon is installed and running immediately after install script completes
- Electron GUI can skip daemon installation step (already done)
- Consistent with Linux systemd setup pattern

**Electron GUI behavior after install script:**

- Check if daemon is already installed on first launch
- If installed: Skip daemon step in wizard, show "✓ Already configured"
- If not installed: Offer installation (manual DMG install case)

### Testing Strategy

**CLI onboarding:**

- Unit tests for detection logic (`detection.rs`)
- Integration test that wizard completes without crashing
- Manual testing: Fresh install on Linux/macOS, run `ah onboard`, verify config written

**Electron wizard:**

- E2E tests with Playwright: Launch wizard, navigate through steps, verify state
- Mock backend API responses to test UI rendering
- Manual testing: Fresh install, complete wizard, verify daemon + FSKit + config

**Install script:**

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

See Packaging.status.org:

- **M27**: Install Script macOS Daemon Integration
- **M28**: Centralize Onboarding Logic in ah-core
- **M29**: REST API Endpoints for Onboarding Operations
- **M30**: Electron Multi-Step Onboarding Wizard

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
macOS 15.4). See M9 in [Packaging.status.org](Packaging.status.org) for the approval
process.

electron-builder uses `entitlementsInherit` (set to the same `entitlements.mac.plist`)
for child processes and helper binaries within the app bundle.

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
| `electron-app/build-resources/entitlements.mac.plist`       | macOS host app entitlements (Electron + FSKit + system-extension)            |
| `electron-app/src/main/ah-webui-subprocess.ts`              | Runtime `ah` binary resolution (arch-specific)                               |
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
