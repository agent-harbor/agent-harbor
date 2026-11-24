# Migration Guide: Lightweight Linux Packages (M17/M18)

This guide covers the changes introduced in M17/M18 for Linux packaging and how to migrate from
the previous packaging approach.

## Summary of Changes

Starting with the M17/M18 release, Agent Harbor provides two types of Linux packages:

| Package Type              | Size     | System Dependencies | Use Case                                                                        |
| ------------------------- | -------- | ------------------- | ------------------------------------------------------------------------------- |
| **Lightweight** (default) | ~15-20MB | Yes (fuse3)         | Standard installations                                                          |
| **Nix bundler**           | ~23 MB   | None                | `agent-harbor-fs` only: `agent-harbor-fs-nix` (a release asset, not in APT/YUM) |

### Package Naming

The package names have been updated to distinguish between the two types:

| Component       | Lightweight (default) |
| --------------- | --------------------- |
| Full suite      | `agent-harbor`        |
| CLI tools       | `agent-harbor-cli`    |
| FUSE filesystem | `agent-harbor-fs`     |

Nix bundler: `agent-harbor-fs` only: `agent-harbor-fs-nix` (~23 MB, a release asset, not in
APT/YUM).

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

The Nix bundler packages were never in the APT/YUM repositories under their `-nix` names
(PKG-AREQ1), and the full-suite bundle is no longer built (2026-11-18). For an offline install,
download the lightweight packages, or `agent-harbor-fs-nix_*` from the release.

### If You Used the Install Script

The install script (`install.agent-harbor.com`) installs the lightweight packages from the APT, YUM,
Arch and Alpine repositories:

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

It has no Nix option. On NixOS it prints how to enable the Agent Harbor NixOS module from the
`agent-harbor/nixpkgs` fork, and installs nothing.

### If You Downloaded Packages Directly

Download the appropriate package variant from the GitHub releases:

- **Lightweight**: `agent-harbor_<version>_amd64.deb` or `agent-harbor-<version>.x86_64.rpm`
- **Nix bundler** (`agent-harbor-fs` only): `agent-harbor-fs-nix_1.0_amd64.deb` or `agent-harbor-fs-nix-1.0-1.x86_64.rpm`

## Choosing Between Package Types

### Use Lightweight Packages When

- You have internet access during installation
- Your system has `fuse3` available (most modern Linux distributions)
- You prefer smaller package sizes
- You want standard system package management

### Nix Bundler Packages

The Nix bundler packages were never in the APT/YUM repositories under their `-nix` names
(PKG-AREQ1), and the full-suite bundle is no longer built (2026-11-18). For an offline install,
download the lightweight packages, or `agent-harbor-fs-nix_*` from the release.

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

# Nix bundler packages (agent-harbor-fs only)
just bundle-deb-fs-nix       # Build agent-harbor-fs-nix .deb
just bundle-rpm-fs-nix       # Build agent-harbor-fs-nix .rpm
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

### Mixed Package Installation

If you have both lightweight and Nix bundler packages installed, remove one:

```bash
# Remove the Nix bundler package
sudo apt remove agent-harbor-fs-nix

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
