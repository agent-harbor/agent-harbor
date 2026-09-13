# Migration Guide: Lightweight Linux Packages (M17/M18)

This guide covers the changes introduced in M17/M18 for Linux packaging and how to migrate from
the previous packaging approach.

## Summary of Changes

Starting with the M17/M18 release, Agent Harbor provides two types of Linux packages:

| Package Type              | Size     | System Dependencies | Use Case                        |
| ------------------------- | -------- | ------------------- | ------------------------------- |
| **Lightweight** (default) | ~15-20MB | Yes (fuse3)         | Standard installations          |
| **Nix bundler**           | ~77MB    | None                | Offline/air-gapped environments |

### Package Naming

The package names have been updated to distinguish between the two types:

| Component       | Lightweight (default) | Nix Bundler            |
| --------------- | --------------------- | ---------------------- |
| Full suite      | `agent-harbor`        | `agent-harbor-nix`     |
| CLI tools       | `agent-harbor-cli`    | `agent-harbor-cli-nix` |
| FUSE filesystem | `agent-harbor-fs`     | `agent-harbor-fs-nix`  |

## What Changed

### Before M17/M18

Previously, Agent Harbor only provided Nix bundler packages (~77MB) that:

- Bundled the entire Nix store closure
- Were fully self-contained with no external dependencies
- Were named `agent-harbor`, `agent-harbor-cli`, `agent-harbor-fs`

### After M17/M18

Now Agent Harbor provides two package variants:

1. **Lightweight packages** (new default):
   - Built with nfpm from portable binaries
   - Much smaller (~15-20MB vs ~77MB)
   - Use the system dynamic linker
   - Declare proper system dependencies (e.g., `fuse3`)
   - Named: `agent-harbor`, `agent-harbor-cli`, `agent-harbor-fs`

2. **Nix bundler packages** (renamed):
   - Same as before, but renamed with `-nix` suffix
   - Fully self-contained (~77MB)
   - No external dependencies
   - Named: `agent-harbor-nix`, `agent-harbor-cli-nix`, `agent-harbor-fs-nix`

## Migration Steps

### If You Used APT/YUM Repositories

The install script and APT/YUM repositories automatically install lightweight packages now.

**No action required** - your next package update will install the lightweight version.

To explicitly use Nix bundler packages:

```bash
# APT (Debian/Ubuntu)
sudo apt install agent-harbor-nix

# YUM/DNF (Fedora/RHEL)
sudo dnf install agent-harbor-nix
```

### If You Used the Install Script

The install script (`install.agent-harbor.com`) now installs lightweight packages by default.

**Standard installation (lightweight):**

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

**For Nix bundler packages:**

```bash
curl -fsSL https://install.agent-harbor.com | sh -s -- --nix
```

### If You Downloaded Packages Directly

Download the appropriate package variant from the GitHub releases:

- **Lightweight**: `agent-harbor_<version>_amd64.deb` or `agent-harbor-<version>.x86_64.rpm`
- **Nix bundler**: `agent-harbor-nix_<version>_amd64.deb` or `agent-harbor-nix-<version>.x86_64.rpm`

## Choosing Between Package Types

### Use Lightweight Packages When

- You have internet access during installation
- Your system has `fuse3` available (most modern Linux distributions)
- You prefer smaller package sizes
- You want standard system package management

### Use Nix Bundler Packages When

- You're in an offline or air-gapped environment
- Your system doesn't have `fuse3` available
- You need complete isolation from system libraries
- You're deploying to constrained environments

## Package Contents

Both package types include the same binaries:

### agent-harbor-fs / agent-harbor-fs-nix

- `agentharborfs-fuse` - FUSE filesystem host

### agent-harbor-cli / agent-harbor-cli-nix

- `ah` - Main CLI tool
- `ah-fs-snapshots-daemon` - Filesystem snapshot daemon
- `codex` - OpenAI Codex CLI
- `codex-acp` - Codex with ACP support
- `claude-code-acp` - Claude Code with ACP support

### agent-harbor / agent-harbor-nix

- All of the above (meta package)

## Technical Details

### Lightweight Package Dependencies

The lightweight packages declare the following dependencies:

**agent-harbor-fs:**

- `fuse3` - FUSE3 library for filesystem mounting

**agent-harbor-cli:**

- `agent-harbor-fs` - FUSE filesystem component

**agent-harbor:**

- `agent-harbor-cli` - CLI and all components

### Bundled Libraries

Lightweight packages bundle `libseccomp.so.2` in `/usr/lib/agent-harbor/` since this library
may not be available on older distributions.

### Build Commands

For developers building packages locally:

```bash
# Lightweight packages (default)
just bundle-deb              # Build agent-harbor .deb
just bundle-rpm              # Build agent-harbor .rpm
just bundle-deb-all          # Build all .deb packages
just bundle-rpm-all          # Build all .rpm packages

# Nix bundler packages
just bundle-deb-nix          # Build agent-harbor-nix .deb
just bundle-rpm-nix          # Build agent-harbor-nix .rpm
just bundle-deb-all-nix      # Build all -nix .deb packages
just bundle-rpm-all-nix      # Build all -nix .rpm packages
```

## Troubleshooting

### "fuse3 not found" Error

If you see an error about missing `fuse3` when installing lightweight packages:

**Debian/Ubuntu:**

```bash
sudo apt install fuse3
sudo apt install agent-harbor
```

**Fedora/RHEL:**

```bash
sudo dnf install fuse3
sudo dnf install agent-harbor
```

**Alternatively, use the Nix bundler package:**

```bash
sudo apt install agent-harbor-nix  # or
sudo dnf install agent-harbor-nix
```

### Mixed Package Installation

If you have both lightweight and Nix bundler packages installed, remove one:

```bash
# Remove Nix bundler packages
sudo apt remove agent-harbor-nix agent-harbor-cli-nix agent-harbor-fs-nix

# Or remove lightweight packages
sudo apt remove agent-harbor agent-harbor-cli agent-harbor-fs
```

### Verifying Installation

Check which package type you have installed:

```bash
# APT
dpkg -l | grep agent-harbor

# YUM/DNF
rpm -qa | grep agent-harbor
```

Packages with `-nix` suffix are Nix bundler packages; without the suffix are lightweight.

## Related Documentation

- [Linux Repository Setup](./Linux-Repository-Setup.md) - Setting up APT/YUM repositories
- [Linux Binary Portability](./Linux-Binary-Portability.md) - How portable binaries work
- [Release Checklist](./Release-Checklist.md) - Release process including packaging
