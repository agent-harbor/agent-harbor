# Linux Package Repository Setup

This document describes the APT, YUM, Alpine APK, and Arch Linux package
repository infrastructure for Agent Harbor on Linux. Users can install and
receive automatic updates through their distribution's package manager.

## One-Line Installation (Recommended)

The easiest way to install Agent Harbor is using our install script:

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

This script automatically:

- Detects your Linux distribution
- Adds the appropriate package repository (APT or YUM)
- Installs the GPG signing key
- Installs Agent Harbor

**Options:**

```bash
# Standard installation (interactive - will prompt before system changes)
curl -fsSL https://install.agent-harbor.com | sh

# Skip confirmation prompts (for automation/CI)
curl -fsSL https://install.agent-harbor.com | sh -s -- --yes
# Or: curl -fsSL https://install.agent-harbor.com | NO_CONFIRM=true sh

# Show help
curl -fsSL https://install.agent-harbor.com | sh -s -- --help
```

**Confirmation Dialogues:**

The install script shows a confirmation prompt before making system-level changes:

1. **Package manager setup**: Shows the exact commands for adding repositories and installing
2. **Upgrade**: When Agent Harbor is already installed, asks before upgrading it

Piped via curl from a terminal, the script still asks on the terminal. With no terminal at all,
the package-manager step proceeds and an upgrade does not. `--dry-run` prints the commands and
changes nothing.
Use `--yes` or `NO_CONFIRM=true` to explicitly skip all prompts.

**Supported distributions:**

- Ubuntu 22.04+, Debian 12+, Pop!\_OS, Linux Mint
- Fedora 39+, RHEL 8+, CentOS Stream, Rocky Linux, AlmaLinux
- Amazon Linux 2023
- Alpine Linux 3.19+
- Arch Linux, Manjaro, EndeavourOS

For macOS, the script uses Homebrew automatically if installed.

**Security note:** If you prefer not to pipe to shell, see the manual
installation instructions below.

---

## Manual Installation

### Debian / Ubuntu (APT)

```bash
# Download and install the GPG key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg

# Add the repository
echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" | \
    sudo tee /etc/apt/sources.list.d/agent-harbor.list

# Update and install
sudo apt update
sudo apt install agent-harbor
```

### Fedora / RHEL / CentOS (YUM/DNF)

```bash
# Download repository configuration
sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo

# Import the GPG key
sudo rpm --import https://yum.agent-harbor.com/gpg-key.asc

# Install
sudo dnf install agent-harbor
# Or on older systems: sudo yum install agent-harbor
```

### Alpine Linux (APK)

The repository's index and packages are signed with an RSA key that the
repository serves as `keys/<keyname>.rsa.pub`. The install script checks that
file against the SHA-256 it pins; by hand, check it against the key published
with the release notes before you trust it.

```bash
# Download the public key, check it, and install it
wget -P /etc/apk/keys/ https://apk.agent-harbor.com/keys/<keyname>.rsa.pub
sha256sum /etc/apk/keys/<keyname>.rsa.pub

# Add the repository
echo "https://apk.agent-harbor.com/v3.19/main" >> /etc/apk/repositories

# Update and install; agent-harbor-keys owns the key file from now on
apk update
apk add agent-harbor-keys agent-harbor
```

### Arch Linux (Pacman)

The database and every package are signed with the release key. pacman checks
signatures only against its own keyring, so the key is added there once, and
`agent-harbor-keyring` keeps it current afterwards.

```bash
# Download the keys and show their fingerprints
curl -fsSL https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc -o agent-harbor-keys.asc
gpg --show-keys agent-harbor-keys.asc

# After checking the fingerprints, add the keys to pacman's keyring
sudo pacman-key --init
sudo pacman-key --add agent-harbor-keys.asc
sudo pacman-key --lsign-key <FINGERPRINT>

# Add the repository to /etc/pacman.conf
cat << 'EOF' | sudo tee -a /etc/pacman.conf

[agent-harbor]
SigLevel = Required DatabaseRequired
Server = https://arch.agent-harbor.com/$arch
EOF

# Update and install
sudo pacman -Syu agent-harbor-keyring agent-harbor
```

## Repository URLs

| Repository | URL                             | Purpose                     |
| ---------- | ------------------------------- | --------------------------- |
| APT        | `https://apt.agent-harbor.com`  | Debian/Ubuntu packages      |
| YUM        | `https://yum.agent-harbor.com`  | Fedora/RHEL/CentOS packages |
| Alpine     | `https://apk.agent-harbor.com`  | Alpine Linux packages       |
| Arch       | `https://arch.agent-harbor.com` | Arch Linux packages         |

## Supported Distributions

### APT Repository

- Ubuntu 22.04 LTS (Jammy Jellyfish)
- Ubuntu 24.04 LTS (Noble Numbat)
- Debian 12 (Bookworm)

### YUM Repository

- Fedora 39, 40, 41
- RHEL 8, 9 (and derivatives: Rocky, AlmaLinux, CentOS Stream)
- Amazon Linux 2023

### Alpine Repository

- Alpine Linux 3.19
- Alpine Linux 3.20 (edge)

### Arch Repository

- Arch Linux (rolling release)
- Manjaro
- EndeavourOS
- Other Arch-based distributions

### Architectures

All repositories provide packages for:

- `amd64` / `x86_64` (Intel/AMD 64-bit)
- `arm64` / `aarch64` (ARM 64-bit)

## Manual GPG Key Verification

For users who want to verify the GPG key before trusting it. The fingerprint to
compare against is the one published on the
[installation page](https://docs.agent-harbor.com/getting-started/installation)
(its source is `apps/docs.agent-harbor.com/app/getting-started/installation/page.mdx`),
not on the repository host that serves the key:

### APT

```bash
# Download the key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc -o agent-harbor.asc

# Show the key fingerprint; it must match the installation page's
gpg --show-keys agent-harbor.asc

# After verification, import the key
sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg agent-harbor.asc
```

### YUM

```bash
# Download the key
curl -fsSL https://yum.agent-harbor.com/gpg-key.asc -o agent-harbor.asc

# Show the key fingerprint; it must match the installation page's
gpg --show-keys agent-harbor.asc

# After verification, import the key
sudo rpm --import agent-harbor.asc
```

### Alpine

```bash
# Download the key
wget https://apk.agent-harbor.com/keys/<keyname>.rsa.pub

# Check its SHA-256 against the published one
sha256sum <keyname>.rsa.pub

# After verification, install the key under the same name
sudo cp <keyname>.rsa.pub /etc/apk/keys/
```

### Arch

```bash
# Download the keys
curl -fsSL https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc -o agent-harbor-keys.asc

# Show the key fingerprints
gpg --show-keys agent-harbor-keys.asc

# After verification, import to pacman keyring and sign each key locally
sudo pacman-key --add agent-harbor-keys.asc
sudo pacman-key --lsign-key <FINGERPRINT>
```

## Filesystem Snapshots Daemon (systemd)

The Agent Harbor package includes a systemd service for the filesystem snapshots
daemon (`ah-fs-snapshots-daemon`). This daemon provides ZFS/Btrfs snapshot support
for agent workspaces and runs as a system service because it requires root privileges
to mount snapshots.

### Enabling the Service

After installation, you can enable and start the service:

```bash
# Enable the service to start on boot
sudo systemctl enable ah-fs-snapshots-daemon

# Start the service now
sudo systemctl start ah-fs-snapshots-daemon
```

### Checking Service Status

```bash
# Check if the service is running
systemctl status ah-fs-snapshots-daemon

# View service logs
journalctl -u ah-fs-snapshots-daemon
```

### Service Configuration

The service unit is installed at `/usr/lib/systemd/system/ah-fs-snapshots-daemon.service`.
It is configured with:

- `Restart=on-failure` - Automatically restarts if it crashes
- Security hardening via systemd sandboxing
- Logging to the systemd journal

**Note:** The service is not started automatically after installation. You must
explicitly enable and start it if you need filesystem snapshot functionality.

---

## Updating Agent Harbor

Once installed from the repository, Agent Harbor updates automatically with
your system's package manager:

```bash
# Debian/Ubuntu
sudo apt update && sudo apt upgrade

# Fedora/RHEL
sudo dnf upgrade

# Alpine
apk update && apk upgrade

# Arch
sudo pacman -Syu
```

## Uninstalling

```bash
# Debian/Ubuntu
sudo apt remove agent-harbor
sudo rm /etc/apt/sources.list.d/agent-harbor.list
sudo rm /etc/apt/keyrings/agent-harbor.gpg

# Fedora/RHEL
sudo dnf remove agent-harbor
sudo rm /etc/yum.repos.d/agent-harbor.repo

# Alpine
apk del agent-harbor agent-harbor-keys
# Remove the repository line from /etc/apk/repositories

# Arch
sudo pacman -R agent-harbor agent-harbor-keyring
# Remove the [agent-harbor] section from /etc/pacman.conf
# Optionally remove the signing key:
# sudo pacman-key --delete <KEY_ID>
```

---

# For Maintainers

For information on building and publishing repositories, see the contributor
guides:

- [How to Set Up Cloudflare R2 Repositories](contributors/how-to-set-up-cloudflare-repositories.md) — Setting up the hosting infrastructure
- [How to Set Up Linux Package Signing](contributors/how-to-set-up-linux-package-signing.md) — GPG key management
- [Release Checklist](Release-Checklist.md) — Complete release workflow
